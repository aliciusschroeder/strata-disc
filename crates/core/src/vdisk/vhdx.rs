//! VHDX images (Hyper-V, WSL 2, Docker Desktop): fixed, dynamic and
//! differencing disks, after [MS-VHDX] version 1.
//!
//! The file starts with two copies of a header (the newer valid one counts)
//! and of a region table, which locates the metadata (sizes, parent) and the
//! block allocation table. The BAT says per block of the disk whether it is in
//! this file, all zeros, or (differencing disks) in the parent; a block partly
//! in the file comes with a bitmap of its sectors. Changes to that metadata go
//! through a log first: an image that was not closed cleanly has entries left
//! in it, which are applied here in memory, never to the file.

use super::{crc32c, invalid, join_path, le16, le32, le64, open_chained, unsupported, Disk, Error, Image, Source};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const SIGNATURE: &[u8; 8] = b"vhdxfile";
const MB: u64 = 1 << 20;
const HEADERS: [u64; 2] = [64 << 10, 128 << 10];
const REGION_TABLES: [u64; 2] = [192 << 10, 256 << 10];
const LOG_SECTOR: usize = 4096;
/// A sector bitmap block covers this many sectors.
const SECTORS_PER_BITMAP: u64 = 1 << 23;

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> [u8; 16] {
    let (a, b, c) = (d1.to_le_bytes(), d2.to_le_bytes(), d3.to_le_bytes());
    [a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d4[0], d4[1], d4[2], d4[3], d4[4], d4[5], d4[6], d4[7]]
}

const REGION_BAT: [u8; 16] = guid(0x2dc27766, 0xf623, 0x4200, [0x9d, 0x64, 0x11, 0x5e, 0x9b, 0xfd, 0x4a, 0x08]);
const REGION_METADATA: [u8; 16] = guid(0x8b7ca206, 0x4790, 0x4b9a, [0xb8, 0xfe, 0x57, 0x5f, 0x05, 0x0f, 0x88, 0x6e]);
const META_FILE_PARAMS: [u8; 16] = guid(0xcaa16737, 0xfa36, 0x4d43, [0xb3, 0xb6, 0x33, 0xf0, 0xaa, 0x44, 0xe7, 0x6b]);
const META_DISK_SIZE: [u8; 16] = guid(0x2fa54224, 0xcd1b, 0x4876, [0xb2, 0x11, 0x5d, 0xbe, 0xd8, 0x3b, 0xf4, 0xb8]);
const META_DISK_ID: [u8; 16] = guid(0xbeca12ab, 0xb2e6, 0x4523, [0x93, 0xef, 0xc3, 0x09, 0xe0, 0x00, 0xc7, 0x46]);
const META_LOGICAL_SECTOR: [u8; 16] = guid(0x8141bf1d, 0xa96f, 0x4709, [0xba, 0x47, 0xf2, 0x33, 0xa8, 0xfa, 0xab, 0x5f]);
const META_PHYSICAL_SECTOR: [u8; 16] = guid(0xcda348c7, 0x445d, 0x4471, [0x9c, 0xc9, 0xe9, 0x88, 0x52, 0x51, 0xc5, 0x56]);
const META_PARENT: [u8; 16] = guid(0xa8d35f2d, 0xb30b, 0x454d, [0xab, 0xf7, 0xd3, 0xd8, 0x48, 0x34, 0xab, 0x0c]);

// payload block states
const NOT_PRESENT: u64 = 0;
const FULLY_PRESENT: u64 = 6;
const PARTIALLY_PRESENT: u64 = 7;
/// Sector bitmap block state: the bitmap is in the file.
const BITMAP_PRESENT: u64 = 6;

/// Part of the file as the log says it is: `data`, or zeros.
struct Patch {
    off: u64,
    len: u64,
    data: Option<Box<[u8]>>,
}

/// The file with the log's pending changes applied on top.
struct Logged {
    src: Box<dyn Source>,
    patches: Vec<Patch>,
}

impl Logged {
    fn read(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        self.src.read_at(off, buf)?;
        let end = off.saturating_add(buf.len() as u64);
        // in the order they were logged: a later change covers an earlier one
        for p in &self.patches {
            let (from, to) = (p.off.max(off), p.off.saturating_add(p.len).min(end));
            if from >= to {
                continue;
            }
            let dst = &mut buf[(from - off) as usize..(to - off) as usize];
            match &p.data {
                Some(d) => dst.copy_from_slice(&d[(from - p.off) as usize..(to - p.off) as usize]),
                None => dst.fill(0),
            }
        }
        Ok(())
    }
}

pub struct Vhdx {
    file: Logged,
    size: u64,
    sector: u32,
    block: u64,
    /// Payload blocks per sector bitmap block.
    chunk_ratio: u64,
    bat: Vec<u64>,
    parent: Option<Box<dyn Disk>>,
    /// Sector bitmap blocks read so far, by chunk (None: not in the file).
    bitmaps: Mutex<FxHashMap<u64, Option<Arc<Vec<u8>>>>>,
}

/// What the metadata region says about the disk.
struct Meta {
    block: u64,
    fixed: bool,
    has_parent: bool,
    size: u64,
    sector: u32,
    /// Parent locator entries (key, value).
    parent: Vec<(String, String)>,
}

struct Header {
    sequence: u64,
    log_guid: [u8; 16],
    log_offset: u64,
    log_length: u64,
}

fn read_header(src: &dyn Source, off: u64) -> io::Result<Option<Header>> {
    let mut h = vec![0u8; 4096];
    src.read_at(off, &mut h)?;
    if &h[..4] != b"head" || crc32c(&[&h[..4], &[0; 4], &h[8..]]) != le32(&h, 4) {
        return Ok(None);
    }
    // log version 0, format version 1
    if le16(&h, 64) != 0 || le16(&h, 66) != 1 {
        return Ok(None);
    }
    Ok(Some(Header { sequence: le64(&h, 8), log_guid: h[48..64].try_into().unwrap(), log_offset: le64(&h, 72), log_length: le32(&h, 68) as u64 }))
}

/// One valid entry of the log: where it starts (in log sectors), how long it
/// is, and its bytes (the log is a ring, an entry may wrap).
struct LogEntry {
    start: usize,
    sectors: usize,
    sequence: u64,
    tail: u64,
    bytes: Vec<u8>,
}

fn desc_sectors(count: usize) -> usize {
    // 64 bytes of header take the room of two 32-byte descriptors
    (count + 2).div_ceil(128)
}

fn log_entry(log: &[u8], start: usize, guid: &[u8; 16]) -> Option<LogEntry> {
    let n = log.len() / LOG_SECTOR;
    let head = &log[start * LOG_SECTOR..(start + 1) * LOG_SECTOR];
    if &head[..4] != b"loge" || &head[32..48] != guid {
        return None;
    }
    let len = le32(head, 8) as usize;
    let sequence = le64(head, 16);
    let count = le32(head, 24) as usize;
    if len == 0 || !len.is_multiple_of(LOG_SECTOR) || len > log.len() || sequence == 0 {
        return None;
    }
    let sectors = len / LOG_SECTOR;
    if desc_sectors(count) > sectors {
        return None;
    }
    let mut bytes = Vec::with_capacity(len);
    for i in 0..sectors {
        let s = (start + i) % n;
        bytes.extend_from_slice(&log[s * LOG_SECTOR..(s + 1) * LOG_SECTOR]);
    }
    if crc32c(&[&bytes[..4], &[0; 4], &bytes[8..]]) != le32(&bytes, 4) {
        return None;
    }
    // every descriptor belongs to this entry, and each data descriptor has its sector
    let mut data = desc_sectors(count);
    for i in 0..count {
        let d = &bytes[64 + 32 * i..96 + 32 * i];
        if le64(d, 24) != sequence || !le64(d, 16).is_multiple_of(LOG_SECTOR as u64) {
            return None;
        }
        match &d[..4] {
            b"zero" if le64(d, 8).is_multiple_of(LOG_SECTOR as u64) => {}
            b"desc" => {
                let s = bytes.get(data * LOG_SECTOR..(data + 1) * LOG_SECTOR)?;
                if &s[..4] != b"data" || ((le32(s, 4) as u64) << 32 | le32(s, 4092) as u64) != sequence {
                    return None;
                }
                data += 1;
            }
            _ => return None,
        }
    }
    Some(LogEntry { start, sectors, sequence, tail: le32(head, 12) as u64, bytes })
}

/// The changes the log still holds: those of its active sequence, the run of
/// entries with consecutive numbers that ends in the highest one.
fn replay(src: &dyn Source, h: &Header) -> Result<Vec<Patch>, Error> {
    if h.log_guid == [0; 16] || h.log_length == 0 {
        return Ok(Vec::new());
    }
    if h.log_offset < MB || !h.log_offset.is_multiple_of(MB) || !h.log_length.is_multiple_of(MB) || h.log_length > 256 * MB {
        return Err(invalid("the VHDX image's log is not where a log can be"));
    }
    let mut log = vec![0u8; h.log_length as usize];
    src.read_at(h.log_offset, &mut log).map_err(|e| Error::Io(PathBuf::new(), e))?;
    let n = log.len() / LOG_SECTOR;
    let mut best: Vec<LogEntry> = Vec::new();
    let mut pos = 0;
    while pos < n {
        let Some(first) = log_entry(&log, pos, &h.log_guid) else {
            pos += 1;
            continue;
        };
        let mut used = first.sectors;
        let mut seq = vec![first];
        while used < n {
            let last = seq.last().unwrap();
            match log_entry(&log, (last.start + last.sectors) % n, &h.log_guid) {
                Some(e) if e.sequence == last.sequence + 1 && used + e.sectors <= n => {
                    used += e.sectors;
                    seq.push(e);
                }
                _ => break,
            }
        }
        let better = match (seq.last(), best.last()) {
            (Some(s), Some(b)) => (s.sequence, seq.len()) > (b.sequence, best.len()),
            _ => true,
        };
        if better {
            best = seq;
        }
        pos += used;
    }
    // the newest entry names the first one that is not in the file yet
    if let Some(tail) = best.last().map(|e| e.tail) {
        if let Some(i) = best.iter().position(|e| (e.start * LOG_SECTOR) as u64 == tail) {
            best.drain(..i);
        }
    }
    let mut patches = Vec::new();
    for e in &best {
        let count = le32(&e.bytes, 24) as usize;
        let mut data = desc_sectors(count);
        for i in 0..count {
            let d = &e.bytes[64 + 32 * i..96 + 32 * i];
            let off = le64(d, 16);
            if &d[..4] == b"zero" {
                patches.push(Patch { off, len: le64(d, 8), data: None });
            } else {
                // a data sector lends its first 8 and last 4 bytes to its signature and sequence number
                let s = &e.bytes[data * LOG_SECTOR..(data + 1) * LOG_SECTOR];
                let mut sector = vec![0u8; LOG_SECTOR];
                sector[..8].copy_from_slice(&d[8..16]);
                sector[8..4092].copy_from_slice(&s[8..4092]);
                sector[4092..].copy_from_slice(&d[4..8]);
                patches.push(Patch { off, len: LOG_SECTOR as u64, data: Some(sector.into_boxed_slice()) });
                data += 1;
            }
        }
    }
    Ok(patches)
}

/// The region table's (BAT, metadata) regions as (offset, length).
fn regions(file: &Logged) -> Result<((u64, u64), (u64, u64)), Error> {
    let mut t = vec![0u8; 64 << 10];
    for (i, off) in REGION_TABLES.iter().enumerate() {
        file.read(*off, &mut t).map_err(io_err)?;
        let ok = &t[..4] == b"regi" && crc32c(&[&t[..4], &[0; 4], &t[8..]]) == le32(&t, 4);
        if ok || i == 1 {
            break;
        }
    }
    if &t[..4] != b"regi" {
        return Err(invalid("the VHDX image has no region table"));
    }
    let (mut bat, mut meta) = (None, None);
    for i in 0..(le32(&t, 8) as usize).min(2047) {
        let e = &t[16 + 32 * i..48 + 32 * i];
        let place = (le64(e, 16), le32(e, 24) as u64);
        if e[..16] == REGION_BAT {
            bat = Some(place);
        } else if e[..16] == REGION_METADATA {
            meta = Some(place);
        } else if le32(e, 28) & 1 != 0 {
            return Err(unsupported("the VHDX image has a region Strata does not know and cannot skip"));
        }
    }
    match (bat, meta) {
        (Some(b), Some(m)) if b.0 >= MB && m.0 >= MB => Ok((b, m)),
        _ => Err(invalid("the VHDX image has no block table or no metadata")),
    }
}

fn metadata(file: &Logged, (off, len): (u64, u64)) -> Result<Meta, Error> {
    let mut t = vec![0u8; 64 << 10];
    file.read(off, &mut t).map_err(io_err)?;
    if &t[..8] != b"metadata" {
        return Err(invalid("the VHDX image's metadata is damaged"));
    }
    let mut m = Meta { block: 0, fixed: false, has_parent: false, size: 0, sector: 0, parent: Vec::new() };
    for i in 0..(le16(&t, 10) as usize).min(2047) {
        let e = &t[32 + 32 * i..64 + 32 * i];
        let (ioff, ilen, required) = (le32(e, 16) as u64, le32(e, 20) as usize, le32(e, 24) & 4 != 0);
        let known = [META_FILE_PARAMS, META_DISK_SIZE, META_DISK_ID, META_LOGICAL_SECTOR, META_PHYSICAL_SECTOR, META_PARENT].iter().any(|g| e[..16] == *g);
        if !known {
            if required {
                return Err(unsupported("the VHDX image uses a feature Strata does not know"));
            }
            continue;
        }
        if ioff < (64 << 10) || ioff + ilen as u64 > len.max(MB) || ilen > MB as usize || off.checked_add(ioff).is_none() {
            return Err(invalid("the VHDX image's metadata is damaged"));
        }
        let mut item = vec![0u8; ilen.max(8)];
        file.read(off + ioff, &mut item[..ilen]).map_err(io_err)?;
        if e[..16] == META_FILE_PARAMS {
            m.block = le32(&item, 0) as u64;
            m.fixed = le32(&item, 4) & 1 != 0;
            m.has_parent = le32(&item, 4) & 2 != 0;
        } else if e[..16] == META_DISK_SIZE {
            m.size = le64(&item, 0);
        } else if e[..16] == META_LOGICAL_SECTOR {
            m.sector = le32(&item, 0);
        } else if e[..16] == META_PARENT && ilen >= 20 {
            for k in 0..le16(&item, 18) as usize {
                let Some(ent) = item.get(20 + 12 * k..32 + 12 * k) else { break };
                let text = |o: usize, l: usize| {
                    let raw = item.get(o..o + l)?;
                    Some(String::from_utf16_lossy(&raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<u16>>()))
                };
                if let (Some(key), Some(val)) = (text(le32(ent, 0) as usize, le16(ent, 8) as usize), text(le32(ent, 4) as usize, le16(ent, 10) as usize)) {
                    m.parent.push((key, val));
                }
            }
        }
    }
    let sizes_ok = m.block.is_power_of_two() && (MB..=256 * MB).contains(&m.block) && matches!(m.sector, 512 | 4096);
    if !sizes_ok || m.size == 0 || m.size > (64 << 40) || !m.size.is_multiple_of(m.sector as u64) {
        return Err(invalid("the VHDX image's metadata is damaged: its sizes cannot be"));
    }
    Ok(m)
}

fn io_err(e: io::Error) -> Error {
    Error::Io(PathBuf::new(), e)
}

/// Where the parent of a differencing disk may be, most likely place first:
/// next to where it was relative to this file, where it was on its volume,
/// its full path then, and by its name next to this file (a folder moved as a whole).
fn parent_candidates(dir: &Path, locator: &[(String, String)]) -> Vec<PathBuf> {
    let get = |k: &str| locator.iter().find(|(key, _)| key.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str());
    let mut out: Vec<PathBuf> = Vec::new();
    let mut add = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };
    if let Some(rel) = get("relative_path") {
        add(join_path(dir, rel));
    }
    for k in ["volume_path", "absolute_win32_path"] {
        if let Some(p) = get(k) {
            add(PathBuf::from(p));
        }
    }
    for k in ["absolute_win32_path", "relative_path", "volume_path"] {
        if let Some(p) = get(k) {
            add(dir.join(super::base_name(p)));
        }
    }
    out
}

pub(crate) fn open(path: &Path, src: Box<dyn Source>, depth: usize) -> Result<Image, Error> {
    let at = |e: Error| match e {
        Error::Io(p, e) if p.as_os_str().is_empty() => Error::Io(path.to_path_buf(), e),
        e => e,
    };
    let (a, b) = (read_header(&*src, HEADERS[0]).map_err(io_err).map_err(at)?, read_header(&*src, HEADERS[1]).map_err(io_err).map_err(at)?);
    let header = match (a, b) {
        (Some(a), Some(b)) => {
            if b.sequence > a.sequence {
                b
            } else {
                a
            }
        }
        (Some(h), None) | (None, Some(h)) => h,
        (None, None) => return Err(invalid("the VHDX image has no valid header: it is damaged, or a newer version of the format")),
    };
    let patches = replay(&*src, &header).map_err(at)?;
    let file = Logged { src, patches };
    let (bat_at, meta_at) = regions(&file).map_err(at)?;
    let meta = metadata(&file, meta_at).map_err(at)?;

    let chunk_ratio = SECTORS_PER_BITMAP * meta.sector as u64 / meta.block;
    let blocks = meta.size.div_ceil(meta.block);
    let entries = if meta.has_parent { blocks.div_ceil(chunk_ratio) * (chunk_ratio + 1) } else { blocks + (blocks - 1) / chunk_ratio };
    // no more of them than the region and the file hold
    let have = entries.min(bat_at.1 / 8).min(file.src.len().saturating_sub(bat_at.0) / 8) as usize;
    let mut raw = vec![0u8; have * 8];
    file.read(bat_at.0, &mut raw).map_err(io_err).map_err(at)?;
    let bat: Vec<u64> = raw.as_chunks::<8>().0.iter().map(|c| u64::from_le_bytes(*c)).collect();

    let mut files = vec![path.to_path_buf()];
    let mut parent = None;
    if meta.has_parent {
        let dir = path.parent().unwrap_or(Path::new("."));
        let candidates = parent_candidates(dir, &meta.parent);
        let Some(found) = candidates.iter().find(|p| p.is_file()) else {
            return Err(match candidates.into_iter().next() {
                Some(p) => Error::Missing(p),
                None => invalid("the VHDX image is a snapshot that does not say what it is a snapshot of"),
            });
        };
        let p = open_chained(found, depth + 1)?;
        if p.disk.sector() != meta.sector {
            return Err(invalid("the VHDX image and its parent disagree about the sector size"));
        }
        files.extend(p.files);
        parent = Some(p.disk);
    }
    let kind = if meta.has_parent {
        "differencing"
    } else if meta.fixed {
        "fixed"
    } else {
        "dynamic"
    };
    let disk = Vhdx { file, size: meta.size, sector: meta.sector, block: meta.block, chunk_ratio, bat, parent, bitmaps: Mutex::new(FxHashMap::default()) };
    Ok(Image { disk: Box::new(disk), format: "VHDX", kind: kind.into(), files })
}

impl Vhdx {
    /// The sector bitmap of `chunk`, if the file has one.
    fn bitmap(&self, chunk: u64) -> io::Result<Option<Arc<Vec<u8>>>> {
        if let Some(b) = self.bitmaps.lock().get(&chunk) {
            return Ok(b.clone());
        }
        let entry = self.bat.get(((chunk + 1) * (self.chunk_ratio + 1) - 1) as usize).copied().unwrap_or(0);
        let at = entry & !(MB - 1);
        let b = if entry & 7 == BITMAP_PRESENT && at != 0 {
            let mut v = vec![0u8; MB as usize];
            self.file.read(at, &mut v)?;
            Some(Arc::new(v))
        } else {
            None
        };
        let mut cache = self.bitmaps.lock();
        // a bitmap covers 4 GiB of a disk with 512-byte sectors
        if cache.len() >= 64 {
            cache.clear();
        }
        cache.insert(chunk, b.clone());
        Ok(b)
    }

    fn read_parent(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        match &self.parent {
            Some(p) => p.read_at(offset, buf),
            None => {
                buf.fill(0);
                Ok(())
            }
        }
    }

    /// Reads inside one block that is partly in this file: sector by sector
    /// the bitmap says whether this file or the parent has it.
    fn read_partial(&self, at: u64, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let sector = self.sector as u64;
        let in_block = offset % self.block;
        let Some(bm) = self.bitmap(offset / sector / SECTORS_PER_BITMAP)? else {
            return self.read_parent(offset, buf);
        };
        let here = |s: u64| {
            let bit = s % SECTORS_PER_BITMAP;
            bm[(bit / 8) as usize] & (1 << (bit % 8)) != 0
        };
        let end = offset + buf.len() as u64;
        let mut pos = offset;
        while pos < end {
            // the run of sectors on the same side
            let mine = here(pos / sector);
            let mut stop = (pos / sector + 1) * sector;
            while stop < end && here(stop / sector) == mine {
                stop += sector;
            }
            let stop = stop.min(end);
            let dst = &mut buf[(pos - offset) as usize..(stop - offset) as usize];
            if mine {
                self.file.read(at.saturating_add(in_block + (pos - offset)), dst)?;
            } else {
                self.read_parent(pos, dst)?;
            }
            pos = stop;
        }
        Ok(())
    }
}

impl Disk for Vhdx {
    fn size(&self) -> u64 {
        self.size
    }

    fn sector(&self) -> u32 {
        self.sector
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let have = self.size.saturating_sub(offset).min(buf.len() as u64) as usize;
        let (buf, past) = buf.split_at_mut(have);
        past.fill(0);
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset + done as u64;
            let block = pos / self.block;
            let in_block = pos % self.block;
            let n = ((self.block - in_block) as usize).min(buf.len() - done);
            let dst = &mut buf[done..done + n];
            // a sector bitmap entry follows every `chunk_ratio` payload entries
            let entry = self.bat.get((block + block / self.chunk_ratio) as usize).copied().unwrap_or(0);
            let at = entry & !(MB - 1);
            match entry & 7 {
                FULLY_PRESENT if at != 0 => self.file.read(at.saturating_add(in_block), dst)?,
                PARTIALLY_PRESENT if at != 0 && self.parent.is_some() => self.read_partial(at, pos, dst)?,
                NOT_PRESENT => self.read_parent(pos, dst)?,
                // zero, unmapped, undefined: nothing of this block is kept
                _ => dst.fill(0),
            }
            done += n;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::vdisk::FileSource;

    /// What a test image is made of.
    pub struct Spec<'a> {
        pub size: u64,
        pub block: u64,
        pub sector: u32,
        pub fixed: bool,
        /// Parent locator entries: a differencing disk when not empty.
        pub parent: &'a [(&'a str, &'a str)],
        /// Blocks in the file: (block number, its bytes, sectors of it that are in this file when only part is).
        pub blocks: &'a [(u64, Vec<u8>, Option<Vec<bool>>)],
        /// Payload blocks marked as all zeros.
        pub zero: &'a [u64],
    }

    fn put_header(out: &mut [u8], off: usize, sequence: u64, log_guid: [u8; 16]) {
        let h = &mut out[off..off + 4096];
        h.fill(0);
        h[..4].copy_from_slice(b"head");
        h[8..16].copy_from_slice(&sequence.to_le_bytes());
        h[48..64].copy_from_slice(&log_guid);
        h[66..68].copy_from_slice(&1u16.to_le_bytes());
        h[68..72].copy_from_slice(&(MB as u32).to_le_bytes());
        h[72..80].copy_from_slice(&MB.to_le_bytes());
        let crc = crc32c(&[&*h]);
        h[4..8].copy_from_slice(&crc.to_le_bytes());
    }

    /// A VHDX file: headers, region table, 1 MiB of log at 1 MiB, metadata at
    /// 2 MiB, the BAT at 3 MiB, blocks and bitmaps from 4 MiB on.
    pub fn build(s: &Spec) -> Vec<u8> {
        let chunk_ratio = SECTORS_PER_BITMAP * s.sector as u64 / s.block;
        let blocks = s.size.div_ceil(s.block);
        let differencing = !s.parent.is_empty();
        let entries = if differencing { blocks.div_ceil(chunk_ratio) * (chunk_ratio + 1) } else { blocks + (blocks - 1) / chunk_ratio };
        let bat_len = (entries * 8).div_ceil(MB) * MB;
        let mut out = vec![0u8; (3 * MB + bat_len) as usize];
        out[..8].copy_from_slice(SIGNATURE);
        put_header(&mut out, HEADERS[0] as usize, 7, [0; 16]);
        put_header(&mut out, HEADERS[1] as usize, 8, [0; 16]);
        // region table, twice
        let mut rt = vec![0u8; 64 << 10];
        rt[..4].copy_from_slice(b"regi");
        rt[8..12].copy_from_slice(&2u32.to_le_bytes());
        for (i, (g, off, len)) in [(REGION_BAT, 3 * MB, bat_len), (REGION_METADATA, 2 * MB, MB)].iter().enumerate() {
            let e = &mut rt[16 + 32 * i..48 + 32 * i];
            e[..16].copy_from_slice(g);
            e[16..24].copy_from_slice(&off.to_le_bytes());
            e[24..28].copy_from_slice(&(*len as u32).to_le_bytes());
            e[28..32].copy_from_slice(&1u32.to_le_bytes());
        }
        let crc = crc32c(&[&rt]);
        rt[4..8].copy_from_slice(&crc.to_le_bytes());
        for off in REGION_TABLES {
            out[off as usize..off as usize + rt.len()].copy_from_slice(&rt);
        }
        // metadata: the table, then the items from 64 KiB on
        let mut locator = Vec::new();
        if differencing {
            locator.extend_from_slice(&guid(0xb04aefb7, 0xd19e, 0x4a81, [0xb7, 0x89, 0x25, 0xb8, 0xe9, 0x44, 0x59, 0x13]));
            locator.extend_from_slice(&[0, 0]);
            locator.extend_from_slice(&(s.parent.len() as u16).to_le_bytes());
            let mut strings = Vec::new();
            let base = 20 + 12 * s.parent.len();
            for (k, v) in s.parent {
                let (k, v): (Vec<u8>, Vec<u8>) = (k.encode_utf16().flat_map(u16::to_le_bytes).collect(), v.encode_utf16().flat_map(u16::to_le_bytes).collect());
                locator.extend_from_slice(&((base + strings.len()) as u32).to_le_bytes());
                locator.extend_from_slice(&((base + strings.len() + k.len()) as u32).to_le_bytes());
                locator.extend_from_slice(&(k.len() as u16).to_le_bytes());
                locator.extend_from_slice(&(v.len() as u16).to_le_bytes());
                strings.extend_from_slice(&k);
                strings.extend_from_slice(&v);
            }
            locator.extend_from_slice(&strings);
        }
        let flags = s.fixed as u32 | (differencing as u32) << 1;
        let mut items: Vec<([u8; 16], Vec<u8>)> = vec![
            (META_FILE_PARAMS, [(s.block as u32).to_le_bytes(), flags.to_le_bytes()].concat()),
            (META_DISK_SIZE, s.size.to_le_bytes().to_vec()),
            (META_LOGICAL_SECTOR, s.sector.to_le_bytes().to_vec()),
            (META_PHYSICAL_SECTOR, 4096u32.to_le_bytes().to_vec()),
            (META_DISK_ID, vec![0x11; 16]),
        ];
        if differencing {
            items.push((META_PARENT, locator));
        }
        let m = 2 * MB as usize;
        out[m..m + 8].copy_from_slice(b"metadata");
        out[m + 10..m + 12].copy_from_slice(&(items.len() as u16).to_le_bytes());
        let mut at = 64 << 10;
        for (i, (g, data)) in items.iter().enumerate() {
            let e = &mut out[m + 32 + 32 * i..m + 64 + 32 * i];
            e[..16].copy_from_slice(g);
            e[16..20].copy_from_slice(&(at as u32).to_le_bytes());
            e[20..24].copy_from_slice(&(data.len() as u32).to_le_bytes());
            e[24..28].copy_from_slice(&6u32.to_le_bytes());
            out[m + at..m + at + data.len()].copy_from_slice(data);
            at += data.len().div_ceil(8) * 8;
        }
        // blocks, and the sector bitmaps of those partly present
        let mut bat = vec![0u64; entries as usize];
        for &b in s.zero {
            bat[(b + b / chunk_ratio) as usize] = 2;
        }
        let mut bitmaps: FxHashMap<u64, Vec<u8>> = FxHashMap::default();
        for (b, data, partial) in s.blocks {
            assert_eq!(data.len() as u64, s.block);
            let state = if partial.is_some() { PARTIALLY_PRESENT } else { FULLY_PRESENT };
            bat[(b + b / chunk_ratio) as usize] = out.len() as u64 | state;
            out.extend_from_slice(data);
            if let Some(p) = partial {
                let bm = bitmaps.entry(b / chunk_ratio).or_insert_with(|| vec![0u8; MB as usize]);
                let first = b * s.block / s.sector as u64 % SECTORS_PER_BITMAP;
                for (i, _) in p.iter().enumerate().filter(|(_, here)| **here) {
                    let bit = first + i as u64;
                    bm[(bit / 8) as usize] |= 1 << (bit % 8);
                }
            }
        }
        for (chunk, bm) in bitmaps {
            bat[((chunk + 1) * (chunk_ratio + 1) - 1) as usize] = out.len() as u64 | BITMAP_PRESENT;
            out.extend_from_slice(&bm);
        }
        for (i, e) in bat.iter().enumerate() {
            out[3 * MB as usize + 8 * i..3 * MB as usize + 8 * i + 8].copy_from_slice(&e.to_le_bytes());
        }
        out
    }

    /// Takes sectors of `file` back to `old` and leaves the change in the log,
    /// as a host that stopped between writing the log and applying it does.
    pub fn leave_in_log(file: &mut [u8], changes: &[(u64, Option<Vec<u8>>)]) {
        let log_guid = [0x5a; 16];
        let sequence = 0x1_0000_0003u64;
        let data: Vec<&(u64, Option<Vec<u8>>)> = changes.iter().filter(|c| c.1.is_some()).collect();
        let sectors = desc_sectors(changes.len()) + data.len();
        let mut e = vec![0u8; sectors * LOG_SECTOR];
        e[..4].copy_from_slice(b"loge");
        e[8..12].copy_from_slice(&((sectors * LOG_SECTOR) as u32).to_le_bytes());
        // the entry starts at the last sector of the log and wraps to its start
        let start = MB as usize - LOG_SECTOR;
        e[12..16].copy_from_slice(&(start as u32).to_le_bytes());
        e[16..24].copy_from_slice(&sequence.to_le_bytes());
        e[24..28].copy_from_slice(&(changes.len() as u32).to_le_bytes());
        e[32..48].copy_from_slice(&log_guid);
        e[48..56].copy_from_slice(&(file.len() as u64).to_le_bytes());
        e[56..64].copy_from_slice(&(file.len() as u64).to_le_bytes());
        let mut next = desc_sectors(changes.len());
        for (i, (off, new)) in changes.iter().enumerate() {
            let d = 64 + 32 * i;
            e[d + 16..d + 24].copy_from_slice(&off.to_le_bytes());
            e[d + 24..d + 32].copy_from_slice(&sequence.to_le_bytes());
            match new {
                None => {
                    e[d..d + 4].copy_from_slice(b"zero");
                    e[d + 8..d + 16].copy_from_slice(&(LOG_SECTOR as u64).to_le_bytes());
                }
                Some(new) => {
                    e[d..d + 4].copy_from_slice(b"desc");
                    e[d + 4..d + 8].copy_from_slice(&new[4092..]);
                    e[d + 8..d + 16].copy_from_slice(&new[..8]);
                    let s = next * LOG_SECTOR;
                    e[s..s + 4].copy_from_slice(b"data");
                    e[s + 4..s + 8].copy_from_slice(&((sequence >> 32) as u32).to_le_bytes());
                    e[s + 8..s + 4092].copy_from_slice(&new[8..4092]);
                    e[s + 4092..s + 4096].copy_from_slice(&(sequence as u32).to_le_bytes());
                    next += 1;
                }
            }
        }
        let crc = crc32c(&[&e]);
        e[4..8].copy_from_slice(&crc.to_le_bytes());
        let log = MB as usize;
        file[log + start..log + MB as usize].copy_from_slice(&e[..LOG_SECTOR]);
        file[log..log + e.len() - LOG_SECTOR].copy_from_slice(&e[LOG_SECTOR..]);
        put_header(file, HEADERS[0] as usize, 9, log_guid);
        put_header(file, HEADERS[1] as usize, 10, log_guid);
    }

    pub fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("strata-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn pattern(block: u64, tag: u8) -> Vec<u8> {
        (0..block).map(|i| tag ^ (i / 512) as u8 ^ (i as u8).wrapping_mul(31)).collect()
    }

    fn read(d: &dyn Disk, off: u64, len: usize) -> Vec<u8> {
        let mut b = vec![0xEEu8; len];
        d.read_at(off, &mut b).unwrap();
        b
    }

    fn open_file(p: &Path) -> Image {
        open(p, Box::new(FileSource::open(p).unwrap()), 0).unwrap()
    }

    #[test]
    fn dynamic_disk_reads_blocks_and_zeros() {
        let dir = temp_dir("vhdx-dyn");
        let block = MB;
        let (b1, b5) = (pattern(block, 1), pattern(block, 5));
        let spec = Spec { size: 8 * MB - 512, block, sector: 512, fixed: false, parent: &[], blocks: &[(1, b1.clone(), None), (5, b5.clone(), None)], zero: &[2] };
        let p = dir.join("d.vhdx");
        std::fs::write(&p, build(&spec)).unwrap();
        let img = open_file(&p);
        assert_eq!((img.format, img.kind.as_str(), img.disk.size(), img.disk.sector()), ("VHDX", "dynamic", 8 * MB - 512, 512));
        assert_eq!(img.files, vec![p.clone()]);
        assert!(read(&*img.disk, 0, 4096).iter().all(|&b| b == 0));
        assert_eq!(read(&*img.disk, MB, block as usize), b1);
        // across blocks: the end of block 1, the zero block 2, and unaligned
        let got = read(&*img.disk, 2 * MB - 700, 1500);
        assert_eq!(&got[..700], &b1[block as usize - 700..]);
        assert!(got[700..].iter().all(|&b| b == 0));
        assert_eq!(read(&*img.disk, 5 * MB + 12345, 999), &b5[12345..12345 + 999]);
        // past the end of the disk
        let tail = read(&*img.disk, 8 * MB - 1024, 2048);
        assert!(tail.iter().all(|&b| b == 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_newer_valid_header_counts() {
        let dir = temp_dir("vhdx-head");
        let spec = Spec { size: 4 * MB, block: MB, sector: 4096, fixed: true, parent: &[], blocks: &[(0, pattern(MB, 3), None)], zero: &[] };
        let mut f = build(&spec);
        // the newer header is torn: the older one is used
        f[HEADERS[1] as usize + 100] ^= 0xFF;
        let p = dir.join("f.vhdx");
        std::fs::write(&p, &f).unwrap();
        let img = open_file(&p);
        assert_eq!((img.kind.as_str(), img.disk.sector()), ("fixed", 4096));
        // both torn: not an image that can be read
        f[HEADERS[0] as usize + 100] ^= 0xFF;
        std::fs::write(&p, &f).unwrap();
        assert!(matches!(open(&p, Box::new(FileSource::open(&p).unwrap()), 0), Err(Error::Invalid(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn differencing_disk_reads_through_to_its_parent() {
        let dir = temp_dir("vhdx-diff");
        std::fs::create_dir_all(dir.join("base")).unwrap();
        std::fs::create_dir_all(dir.join("snap")).unwrap();
        let block = 2 * MB;
        let (p0, p1, p2) = (pattern(block, 10), pattern(block, 11), pattern(block, 12));
        let parent =
            Spec { size: 8 * MB, block, sector: 512, fixed: false, parent: &[], blocks: &[(0, p0.clone(), None), (1, p1.clone(), None), (2, p2.clone(), None)], zero: &[] };
        std::fs::write(dir.join("base/disk.vhdx"), build(&parent)).unwrap();
        // the child rewrote block 0, sectors 8..16 and the last sector of block 1, zeroed block 2
        let (c0, c1) = (pattern(block, 20), pattern(block, 21));
        let mut here = vec![false; (block / 512) as usize];
        here[8..16].fill(true);
        *here.last_mut().unwrap() = true;
        let child = Spec {
            size: 8 * MB,
            block,
            sector: 512,
            fixed: false,
            parent: &[("parent_linkage", "{11111111-2222-3333-4444-555555555555}"), ("relative_path", "..\\base\\disk.vhdx"), ("absolute_win32_path", "X:\\gone\\disk.vhdx")],
            blocks: &[(0, c0.clone(), None), (1, c1.clone(), Some(here))],
            zero: &[2],
        };
        let cp = dir.join("snap/disk_1.avhdx");
        std::fs::write(&cp, build(&child)).unwrap();
        let img = open_file(&cp);
        assert_eq!(img.kind, "differencing");
        assert_eq!(img.files, vec![cp.clone(), dir.join("base/disk.vhdx")]);
        assert_eq!(read(&*img.disk, 0, block as usize), c0);
        let got = read(&*img.disk, block, block as usize);
        let mut want = p1.clone();
        want[8 * 512..16 * 512].copy_from_slice(&c1[8 * 512..16 * 512]);
        let last = block as usize - 512;
        want[last..].copy_from_slice(&c1[last..]);
        assert!(got == want);
        // a read that starts and ends inside sectors on different sides
        assert_eq!(read(&*img.disk, block + 8 * 512 - 100, 300), &want[8 * 512 - 100..8 * 512 + 200]);
        assert!(read(&*img.disk, 2 * block, block as usize).iter().all(|&b| b == 0));
        // a block neither has
        assert!(read(&*img.disk, 3 * block, 4096).iter().all(|&b| b == 0));

        // the parent moved with the folder: found by name next to the child
        std::fs::rename(dir.join("base/disk.vhdx"), dir.join("snap/disk.vhdx")).unwrap();
        assert_eq!(open_file(&cp).files[1], dir.join("snap/disk.vhdx"));
        // and gone: the place it was expected first is named
        std::fs::remove_file(dir.join("snap/disk.vhdx")).unwrap();
        match open(&cp, Box::new(FileSource::open(&cp).unwrap()), 0) {
            Err(Error::Missing(p)) => assert_eq!(p, dir.join("base/disk.vhdx")),
            other => panic!("{:?}", other.map(|i| i.kind)),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_snapshot_of_itself_does_not_loop() {
        let dir = temp_dir("vhdx-loop");
        let spec = Spec { size: 4 * MB, block: MB, sector: 512, fixed: false, parent: &[("relative_path", ".\\a.vhdx")], blocks: &[], zero: &[] };
        let p = dir.join("a.vhdx");
        std::fs::write(&p, build(&spec)).unwrap();
        assert!(matches!(crate::vdisk::open(&p), Err(Error::Invalid(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn changes_left_in_the_log_are_read() {
        let dir = temp_dir("vhdx-log");
        let block = MB;
        let b3 = pattern(block, 33);
        let spec = Spec { size: 8 * MB, block, sector: 512, fixed: false, parent: &[], blocks: &[(3, b3.clone(), None), (4, pattern(block, 44), None)], zero: &[] };
        let clean = build(&spec);
        let bat = 3 * MB as usize;
        // the host had just added blocks 3 and 4 to the table when it stopped:
        // the table in the file is the old one, the new one is in the log
        let mut dirty = clean.clone();
        let new_bat = clean[bat..bat + 4096].to_vec();
        dirty[bat..bat + 4096].fill(0);
        // and a sector of block 4 the log zeroes
        let b4_at = (u64::from_le_bytes(new_bat[32..40].try_into().unwrap()) & !(MB - 1)) + 8192;
        leave_in_log(&mut dirty, &[(bat as u64, Some(new_bat)), (b4_at, None)]);
        let p = dir.join("dirty.vhdx");
        std::fs::write(&p, &dirty).unwrap();
        let img = open_file(&p);
        assert_eq!(read(&*img.disk, 3 * MB, block as usize), b3);
        let b4 = read(&*img.disk, 4 * MB, block as usize);
        assert!(b4[8192..8192 + 4096].iter().all(|&b| b == 0));
        assert_eq!(&b4[..8192], &pattern(block, 44)[..8192]);
        // the file itself is as it was
        assert_eq!(std::fs::read(&p).unwrap(), dirty);

        // a log entry with a bad checksum is not applied: the old table stands
        let mut torn = dirty.clone();
        torn[MB as usize + 100] ^= 1;
        std::fs::write(&p, &torn).unwrap();
        assert!(read(&*open_file(&p).disk, 3 * MB, 4096).iter().all(|&b| b == 0));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
