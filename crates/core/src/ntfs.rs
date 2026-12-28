//! Raw NTFS master file table reader.
//!
//! Reads the boot sector, locates `$MFT` and its run list, then streams the
//! whole table with several concurrent readers while a pool of parsers decodes
//! FILE records (fixups, $STANDARD_INFORMATION, $FILE_NAME, $DATA, index
//! allocations, reparse points). Extension records and extra hard-link names
//! are merged afterwards, then the result is handed to `TreeBuilder`.

use crate::diag::{Cause, MftCounts, Step};
use crate::tree::{filetime_to_minutes, flags, Node, TreeBuilder, NONE};
use crate::walk::Progress;
use crossbeam_channel::{bounded, Receiver, Sender};
use parking_lot::Mutex;
use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::io;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

pub const ROOT_RECORD: u32 = 5;
const TASK_BYTES: usize = 2 << 20;

pub trait VolumeReader: Sync {
    /// Reads `buf.len()` bytes at `offset`. Offsets and lengths are multiples
    /// of the sector size; buffers are 4096-byte aligned.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    /// True for devices with a seek penalty (spinning disks).
    fn rotational(&self) -> bool {
        false
    }
}

/// File-backed reader (images in tests, or any positional file).
#[cfg(unix)]
impl VolumeReader for std::fs::File {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        use std::os::unix::fs::FileExt;
        let mut done = 0;
        while done < buf.len() {
            let n = FileExt::read_at(self, &mut buf[done..], offset + done as u64)?;
            if n == 0 {
                // past end of image: zero-fill
                buf[done..].fill(0);
                break;
            }
            done += n;
        }
        Ok(())
    }
}

pub struct AlignedBuf {
    ptr: *mut u8,
    len: usize,
}
unsafe impl Send for AlignedBuf {}
unsafe impl Sync for AlignedBuf {}

impl AlignedBuf {
    pub fn new(len: usize) -> Self {
        let len = len.max(4096).div_ceil(4096) * 4096;
        let layout = Layout::from_size_align(len, 4096).unwrap();
        let ptr = unsafe { alloc_zeroed(layout) };
        assert!(!ptr.is_null(), "allocation failed");
        AlignedBuf { ptr, len }
    }
    pub fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        unsafe { dealloc(self.ptr, Layout::from_size_align(self.len, 4096).unwrap()) };
    }
}

#[inline]
fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
#[inline]
fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
#[inline]
fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

#[derive(Clone, Debug)]
pub struct Boot {
    pub bytes_per_sector: u32,
    pub cluster_size: u32,
    pub total_sectors: u64,
    pub mft_lcn: u64,
    pub record_size: u32,
    pub serial: u64,
}

pub fn parse_boot(b: &[u8]) -> io::Result<Boot> {
    if b.len() < 512 || &b[3..11] != b"NTFS    " {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not an NTFS boot sector"));
    }
    let bps = u16le(b, 0x0B) as u32;
    let spc_raw = b[0x0D];
    let spc: u32 = if spc_raw > 0x80 { 1u32 << (256 - spc_raw as u32) } else { spc_raw as u32 };
    let cluster = bps * spc;
    let cpr = b[0x40] as i8;
    let record_size = if cpr < 0 { 1u32 << (-(cpr as i32)) } else { cpr as u32 * cluster };
    if !(512..=65536).contains(&bps) || cluster == 0 || !(256..=65536).contains(&record_size) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "implausible NTFS geometry"));
    }
    Ok(Boot { bytes_per_sector: bps, cluster_size: cluster, total_sectors: u64le(b, 0x28), mft_lcn: u64le(b, 0x30), record_size, serial: u64le(b, 0x48) })
}

/// Applies the update sequence array. Returns false for torn/corrupt records.
pub fn apply_fixup(rec: &mut [u8]) -> bool {
    if rec.len() < 48 {
        return false;
    }
    let usa_ofs = u16le(rec, 4) as usize;
    let usa_cnt = u16le(rec, 6) as usize;
    if usa_cnt == 0 {
        return true;
    }
    if usa_ofs + usa_cnt * 2 > rec.len() || (usa_cnt - 1) * 512 > rec.len() {
        return false;
    }
    let usn = [rec[usa_ofs], rec[usa_ofs + 1]];
    for i in 1..usa_cnt {
        let pos = i * 512 - 2;
        if rec[pos] != usn[0] || rec[pos + 1] != usn[1] {
            return false;
        }
        rec[pos] = rec[usa_ofs + i * 2];
        rec[pos + 1] = rec[usa_ofs + i * 2 + 1];
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub vcn: u64,
    pub len: u64,
    pub lcn: Option<u64>,
}

pub fn decode_runs(data: &[u8], start_vcn: u64) -> Vec<Run> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut lcn: i64 = 0;
    let mut vcn = start_vcn;
    while i < data.len() {
        let h = data[i];
        if h == 0 {
            break;
        }
        let ls = (h & 0x0F) as usize;
        let os = (h >> 4) as usize;
        i += 1;
        if ls == 0 || ls > 8 || os > 8 || i + ls + os > data.len() {
            break;
        }
        let mut len: u64 = 0;
        for k in 0..ls {
            len |= (data[i + k] as u64) << (8 * k);
        }
        i += ls;
        if os == 0 {
            out.push(Run { vcn, len, lcn: None });
        } else {
            let mut delta: i64 = 0;
            for k in 0..os {
                delta |= (data[i + k] as i64) << (8 * k);
            }
            let shift = 64 - 8 * os as u32;
            delta = (delta << shift) >> shift; // sign extend
            lcn += delta;
            out.push(Run { vcn, len, lcn: Some(lcn as u64) });
        }
        i += os;
        vcn += len;
    }
    out
}

/// Attribute view inside a record.
struct Attr<'a> {
    ty: u32,
    non_res: bool,
    name_len: u8,
    name_off: u16,
    aflags: u16,
    a: &'a [u8],
}

impl<'a> Attr<'a> {
    fn value(&self) -> Option<&'a [u8]> {
        if self.non_res || self.a.len() < 0x18 {
            return None;
        }
        let vlen = u32le(self.a, 0x10) as usize;
        let vofs = u16le(self.a, 0x14) as usize;
        self.a.get(vofs..vofs.checked_add(vlen)?)
    }
    fn name_is(&self, s: &str) -> bool {
        let n = self.name_len as usize;
        if n != s.len() {
            return false;
        }
        let o = self.name_off as usize;
        if o + 2 * n > self.a.len() {
            return false;
        }
        s.bytes().enumerate().all(|(i, c)| u16le(self.a, o + 2 * i) == c as u16)
    }
    fn lowest_vcn(&self) -> u64 {
        if self.non_res && self.a.len() >= 0x18 {
            u64le(self.a, 0x10)
        } else {
            0
        }
    }
    fn runs(&self) -> Vec<Run> {
        if !self.non_res || self.a.len() < 0x22 {
            return Vec::new();
        }
        let ro = u16le(self.a, 0x20) as usize;
        if ro >= self.a.len() {
            return Vec::new();
        }
        decode_runs(&self.a[ro..], self.lowest_vcn())
    }
    /// (allocated, real, initialized, on-disk) for the first extent.
    fn sizes(&self) -> Option<(u64, u64, u64, u64)> {
        if !self.non_res || self.a.len() < 0x40 || self.lowest_vcn() != 0 {
            return None;
        }
        let alloc = u64le(self.a, 0x28);
        let real = u64le(self.a, 0x30);
        let init = u64le(self.a, 0x38);
        let on_disk = if self.aflags & 0x8001 != 0 && self.a.len() >= 0x48 { u64le(self.a, 0x40) } else { alloc };
        Some((alloc, real, init, on_disk))
    }
}

struct AttrIter<'a> {
    rec: &'a [u8],
    off: usize,
    end: usize,
}

impl<'a> Iterator for AttrIter<'a> {
    type Item = Attr<'a>;
    fn next(&mut self) -> Option<Attr<'a>> {
        if self.off + 16 > self.end {
            return None;
        }
        let ty = u32le(self.rec, self.off);
        if ty == 0xFFFF_FFFF {
            return None;
        }
        let len = u32le(self.rec, self.off + 4) as usize;
        if len < 16 || self.off + len > self.end {
            return None;
        }
        let a = &self.rec[self.off..self.off + len];
        self.off += len;
        Some(Attr { ty, non_res: a[8] != 0, name_len: a[9], name_off: u16le(a, 10), aflags: u16le(a, 12), a })
    }
}

fn attrs(rec: &[u8]) -> AttrIter<'_> {
    let first = u16le(rec, 0x14) as usize;
    let used = (u32le(rec, 0x18) as usize).min(rec.len());
    AttrIter { rec, off: first, end: used }
}

// File attribute bits: the same values on disk in $STANDARD_INFORMATION and in directory enumeration.
pub const ATTR_READONLY: u32 = 0x1;
pub const ATTR_HIDDEN: u32 = 0x2;
pub const ATTR_SYSTEM: u32 = 0x4;
pub const ATTR_SPARSE: u32 = 0x200;
pub const ATTR_REPARSE: u32 = 0x400;
pub const ATTR_COMPRESSED: u32 = 0x800;
pub const ATTR_OFFLINE: u32 = 0x1000;
pub const ATTR_ENCRYPTED: u32 = 0x4000;
/// FILE_ATTRIBUTE_EA: on disk NTFS sets it on any file with extended attributes (code-integrity
/// caches on programs, WSL $LX* metadata, ...); enumeration reuses the value as RECALL_ON_OPEN.
/// Never a cloud sign.
pub const ATTR_EA: u32 = 0x4_0000;
/// FILE_ATTRIBUTE_RECALL_ON_OPEN, the same bit in directory enumeration only: the item is not
/// on this disk, and opening it fetches it (a cloud folder whose listing is not here yet).
pub const ATTR_RECALL_ON_OPEN: u32 = ATTR_EA;
pub const ATTR_PINNED: u32 = 0x8_0000;
/// Only kernel-mode callers (sync providers, HSM filters) can set it.
pub const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;

/// IO_REPARSE_TAG_CLOUD (0x9000001A) and CLOUD_1..F, which differ only in IO_REPARSE_TAG_CLOUD_MASK
/// (0xF000). The tag alone means "synced by a provider", not "online-only": a downloaded or pinned
/// file keeps it, so it is never CLOUD on its own.
pub fn is_cloud_tag(tag: u32) -> bool {
    tag & 0xFFFF_0FFF == 0x9000_001A
}

/// Junctions, symlinks, mount points: stand for another place.
pub fn is_name_surrogate(tag: u32) -> bool {
    tag & 0x2000_0000 != 0
}

/// Whether the directory walker lists a folder with these enumeration attributes and reparse
/// tag (0 = none): plain folders and cloud-synced ones, whose files are on this disk or
/// placeholders for it, as the MFT reader sees them. Links stand for another place. Other
/// filters' folders (ProjFS, WCI, DFS, unknown tags) list what their filter projects, which need
/// not be on this disk at all. A cloud folder whose listing the provider has not fetched yet
/// (providers that fill folders on demand mark it RECALL_ON_OPEN) holds nothing on this disk,
/// and opening it would fetch the listing and write placeholders.
pub fn descends(attr: u32, tag: u32) -> bool {
    attr & ATTR_REPARSE == 0 || (is_cloud_tag(tag) && attr & ATTR_RECALL_ON_OPEN == 0)
}

pub fn reparse_flags(tag: u32) -> u32 {
    match tag {
        0xA000_000C | 0xA000_0003 | 0xA000_001D => flags::SYMLINK,
        0x8000_0017 => flags::WOF | flags::COMPRESSED,
        t if is_cloud_tag(t) => flags::SYNCED,
        _ => 0,
    }
}

/// Node flags for a file's attribute bits and reparse tag (0 = none), shared by the MFT reader and
/// the directory walker. CLOUD means the data is not (all) on this disk: providers mark such files
/// RECALL_ON_DATA_ACCESS (kernel-only). OFFLINE alone is any app's say-so and counts only on a cloud
/// placeholder; a downloaded placeholder keeps its cloud tag but is a local file.
pub fn attr_flags(attr: u32, tag: u32) -> u32 {
    let mut f = 0;
    for (a, fl) in [
        (ATTR_HIDDEN, flags::HIDDEN),
        (ATTR_SYSTEM, flags::SYSTEM),
        (ATTR_READONLY, flags::READONLY),
        (ATTR_COMPRESSED, flags::COMPRESSED),
        (ATTR_SPARSE, flags::SPARSE),
        (ATTR_OFFLINE, flags::OFFLINE),
        (ATTR_ENCRYPTED, flags::ENCRYPTED),
        (ATTR_PINNED, flags::PINNED),
    ] {
        if attr & a != 0 {
            f |= fl;
        }
    }
    if attr & ATTR_REPARSE != 0 || tag != 0 {
        f |= flags::REPARSE | reparse_flags(tag);
    }
    if attr & ATTR_RECALL_ON_DATA_ACCESS != 0 || (attr & ATTR_OFFLINE != 0 && is_cloud_tag(tag)) {
        f |= flags::CLOUD;
    }
    f
}

pub struct MftLayout {
    pub boot: Boot,
    pub record_size: u32,
    pub runs: Vec<Run>,
    pub total_records: u64,
    pub bitmap: Option<Vec<u8>>,
    /// Why the bitmap, or the attribute list with the rest of the table's
    /// runs, could not be read, if so.
    pub bitmap_error: Option<Cause>,
    pub list_error: Option<Cause>,
}

impl MftLayout {
    /// Maps a byte range of the $MFT stream onto disk segments.
    fn segments(&self, mut off: u64, mut len: u64, out: &mut Vec<(Option<u64>, u64)>) {
        out.clear();
        let cs = self.boot.cluster_size as u64;
        for r in &self.runs {
            if len == 0 {
                break;
            }
            let rs = r.vcn * cs;
            let re = (r.vcn + r.len) * cs;
            if off >= re || off < rs {
                continue;
            }
            let take = (re - off).min(len);
            let disk = r.lcn.map(|l| l * cs + (off - rs));
            out.push((disk, take));
            off += take;
            len -= take;
        }
        if len > 0 {
            out.push((None, len));
        }
    }

    fn read_range(&self, rdr: &dyn VolumeReader, off: u64, len: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut segs = Vec::new();
        self.segments(off, len, &mut segs);
        let mut pos = 0usize;
        for (disk, l) in segs {
            let l = l as usize;
            match disk {
                Some(d) => read_unaligned(rdr, d, &mut buf[pos..pos + l], self.boot.bytes_per_sector)?,
                None => buf[pos..pos + l].fill(0),
            }
            pos += l;
        }
        Ok(())
    }

    pub fn mft_bytes(&self) -> u64 {
        self.total_records * self.record_size as u64
    }
}

/// Reads an arbitrary range through an aligned bounce buffer.
fn read_unaligned(rdr: &dyn VolumeReader, off: u64, out: &mut [u8], sector: u32) -> io::Result<()> {
    let sector = sector.max(512) as u64;
    let start = off / sector * sector;
    let end = (off + out.len() as u64).div_ceil(sector) * sector;
    if start == off && end == off + out.len() as u64 && (out.as_ptr() as usize).is_multiple_of(4096) {
        return rdr.read_at(off, out);
    }
    let mut bounce = AlignedBuf::new((end - start) as usize);
    let blen = (end - start) as usize;
    rdr.read_at(start, &mut bounce.as_mut_slice()[..blen])?;
    let s = (off - start) as usize;
    out.copy_from_slice(&bounce.as_slice()[s..s + out.len()]);
    Ok(())
}

fn read_attr_data(rdr: &dyn VolumeReader, boot: &Boot, attr: &Attr, max: u64) -> io::Result<Vec<u8>> {
    if let Some(v) = attr.value() {
        return Ok(v.to_vec());
    }
    let (_, real, init, _) = attr.sizes().unwrap_or((0, 0, 0, 0));
    let size = real.min(init.max(real)).min(max) as usize;
    let runs = attr.runs();
    let cs = boot.cluster_size as u64;
    let mut out = vec![0u8; size];
    let mut pos = 0usize;
    for r in runs {
        if pos >= size {
            break;
        }
        let bytes = (r.len * cs) as usize;
        let take = bytes.min(size - pos);
        if let Some(l) = r.lcn {
            read_unaligned(rdr, l * cs, &mut out[pos..pos + take], boot.bytes_per_sector)?;
        }
        pos += take;
    }
    Ok(out)
}

pub fn read_layout(rdr: &dyn VolumeReader) -> io::Result<MftLayout> {
    let mut b = AlignedBuf::new(4096);
    rdr.read_at(0, b.as_mut_slice())?;
    let boot = parse_boot(b.as_slice())?;
    let rs = boot.record_size as usize;
    let cs = boot.cluster_size as u64;
    let mut rec0 = vec![0u8; rs];
    read_unaligned(rdr, boot.mft_lcn * cs, &mut rec0, boot.bytes_per_sector)?;
    if &rec0[0..4] != b"FILE" || !apply_fixup(&mut rec0) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "$MFT record 0 unreadable"));
    }
    let mut runs: Vec<Run> = Vec::new();
    let mut data_size = 0u64;
    let mut init_size = 0u64;
    let mut bitmap: Option<Vec<u8>> = None;
    let mut attr_list: Option<Vec<u8>> = None;
    let (mut bitmap_error, mut list_error) = (None, None);
    for a in attrs(&rec0) {
        match a.ty {
            0x80 if a.name_len == 0 => {
                if let Some((_, real, init, _)) = a.sizes() {
                    data_size = real;
                    init_size = init;
                }
                runs.extend(a.runs());
            }
            0xB0 if a.name_len == 0 => {
                bitmap = read_attr_data(rdr, &boot, &a, 1 << 30).map_err(|e| bitmap_error = Some(Cause::from(&e))).ok();
            }
            0x20 => {
                attr_list = read_attr_data(rdr, &boot, &a, 1 << 24).map_err(|e| list_error = Some(Cause::from(&e))).ok();
            }
            _ => {}
        }
    }
    // $MFT itself may be described across extension records.
    if let Some(list) = attr_list {
        let mut ext_records: Vec<(u64, u64)> = Vec::new();
        let mut o = 0usize;
        while o + 0x1A <= list.len() {
            let ty = u32le(&list, o);
            let len = u16le(&list, o + 4) as usize;
            if len == 0 {
                break;
            }
            let lowest = u64le(&list, o + 8);
            let mref = u64le(&list, o + 0x10) & 0x0000_FFFF_FFFF_FFFF;
            if ty == 0x80 && mref != 0 && lowest != 0 {
                ext_records.push((lowest, mref));
            }
            o += len;
        }
        ext_records.sort();
        for (_, mref) in ext_records {
            let tmp = MftLayout { boot: boot.clone(), record_size: rs as u32, runs: runs.clone(), total_records: 0, bitmap: None, bitmap_error: None, list_error: None };
            let mut rec = vec![0u8; rs];
            tmp.read_range(rdr, mref * rs as u64, rs as u64, &mut rec)?;
            if &rec[0..4] != b"FILE" || !apply_fixup(&mut rec) {
                list_error = Some(Cause { code: None, message: format!("$MFT extension record {mref} is damaged") });
                continue;
            }
            for a in attrs(&rec) {
                if a.ty == 0x80 && a.name_len == 0 {
                    runs.extend(a.runs());
                }
            }
        }
        runs.sort_by_key(|r| r.vcn);
    }
    if runs.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "$MFT has no data runs"));
    }
    let valid = if init_size > 0 { init_size.min(data_size.max(init_size)) } else { data_size };
    let total_records = valid / rs as u64;
    Ok(MftLayout { boot, record_size: rs as u32, runs, total_records, bitmap, bitmap_error, list_error })
}

/// What a volume says about itself besides its files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VolumeFacts {
    pub label: String,
    /// Bytes in clusters no file uses; None when the cluster bitmap could not be read whole.
    pub free_bytes: Option<u64>,
}

/// The volume's name (`$Volume`) and free space (`$Bitmap`), for volumes the
/// operating system is not asked about (a partition inside a disk image).
pub fn volume_facts(rdr: &dyn VolumeReader) -> io::Result<VolumeFacts> {
    let layout = read_layout(rdr)?;
    let rs = layout.record_size as u64;
    let record = |n: u64| -> io::Result<Option<Vec<u8>>> {
        let mut rec = vec![0u8; rs as usize];
        layout.read_range(rdr, n * rs, rs, &mut rec)?;
        Ok((&rec[0..4] == b"FILE" && apply_fixup(&mut rec)).then_some(rec))
    };
    let mut facts = VolumeFacts::default();
    if let Some(rec) = record(3)? {
        if let Some(v) = attrs(&rec).find(|a| a.ty == 0x60).and_then(|a| a.value()) {
            let w: Vec<u16> = v.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            facts.label = String::from_utf16_lossy(&w);
        }
    }
    if let Some(rec) = record(6)? {
        if let Some(a) = attrs(&rec).find(|a| a.ty == 0x80 && a.name_len == 0) {
            let boot = &layout.boot;
            let clusters = boot.total_sectors * boot.bytes_per_sector as u64 / boot.cluster_size as u64;
            let need = clusters.div_ceil(8);
            // a bitmap spread over extension records is not followed: then the free space is not known
            let held = if a.non_res { a.runs().iter().map(|r| r.len).sum::<u64>() * boot.cluster_size as u64 } else { u64::MAX };
            if held >= need && need <= 1 << 32 {
                let bits = read_attr_data(rdr, boot, &a, need)?;
                if bits.len() as u64 >= need {
                    let used: u64 = (0..clusters)
                        .step_by(64)
                        .map(|c| {
                            let i = (c / 8) as usize;
                            let mut w = [0u8; 8];
                            let n = (bits.len() - i).min(8);
                            w[..n].copy_from_slice(&bits[i..i + n]);
                            let w = u64::from_le_bytes(w);
                            let left = clusters - c;
                            (if left < 64 { w & ((1u64 << left) - 1) } else { w }).count_ones() as u64
                        })
                        .sum();
                    facts.free_bytes = Some((clusters - used) * boot.cluster_size as u64);
                }
            }
        }
    }
    Ok(facts)
}

#[derive(Default)]
struct ExtRec {
    base: u32,
    size: Option<u64>,
    alloc_add: u64,
    flags_add: u32,
    names: Vec<(u64, u32, u16)>,
}

struct ExtraLink {
    base: u32,
    parent_ref: u64,
    name_off: u32,
    name_len: u16,
}

#[derive(Default)]
struct ChunkOut {
    names: Vec<u8>,
    ext: Vec<ExtRec>,
    links: Vec<ExtraLink>,
    first_record: u32,
    count: u32,
    /// See `MftCounts`.
    bad_fixups: u64,
    dropped_names: u64,
}

#[inline]
fn push_name_utf16(out: &mut Vec<u8>, raw: &[u8]) -> (u32, u16) {
    let off = out.len();
    let n = raw.len() / 2;
    let mut ascii = true;
    for i in 0..n {
        if raw[2 * i + 1] != 0 || raw[2 * i] >= 0x80 {
            ascii = false;
            break;
        }
    }
    if ascii {
        out.extend((0..n).map(|i| raw[2 * i]));
    } else {
        let it = (0..n).map(|i| u16::from_le_bytes([raw[2 * i], raw[2 * i + 1]]));
        for ch in char::decode_utf16(it) {
            let ch = ch.unwrap_or('\u{FFFD}');
            let mut b = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut b).as_bytes());
        }
    }
    (off as u32, (out.len() - off).min(u16::MAX as usize) as u16)
}

/// Parses one FILE record into `node` (base records) or `out.ext`.
fn parse_record(rec: &mut [u8], rno: u32, node: &mut Node, seq: &mut u16, pseq: &mut u16, out: &mut ChunkOut) {
    if rec.len() < 48 {
        return;
    }
    // before the first sector's end, so readable whatever the fixups say
    let rflags = u16le(rec, 0x16);
    // "BAAD": NTFS itself found the fixups wrong and marked the record
    if &rec[0..4] == b"BAAD" || (&rec[0..4] == b"FILE" && !apply_fixup(rec)) {
        // a free record holds nothing to lose
        out.bad_fixups += (rflags & 1) as u64;
        return;
    }
    if &rec[0..4] != b"FILE" || rflags & 1 == 0 {
        return;
    }
    let base = u64le(rec, 0x20) & 0x0000_FFFF_FFFF_FFFF;
    let is_dir = rflags & 2 != 0;
    let mut mtime = 0u64;
    let mut fattr = 0u32;
    let mut size: Option<u64> = None;
    let mut alloc = 0u64;
    let mut extra = 0u32;
    let mut reparse_tag = 0u32;
    let mut fn_tag = 0u32;
    // up to a handful of names inline
    let mut names: [(u64, usize, usize); 8] = [(0, 0, 0); 8];
    let mut nnames = 0usize;
    let rec_ro: &[u8] = rec;
    for a in attrs(rec_ro) {
        match a.ty {
            0x10 => {
                if let Some(v) = a.value() {
                    if v.len() >= 0x24 {
                        mtime = u64le(v, 0x08);
                        fattr = u32le(v, 0x20);
                    }
                }
            }
            0x30 => {
                if let Some(v) = a.value() {
                    if v.len() >= 0x42 {
                        if fn_tag == 0 && u32le(v, 0x38) & ATTR_REPARSE != 0 {
                            fn_tag = u32le(v, 0x3C);
                        }
                        let nlen = v[0x40] as usize;
                        let ns = v[0x41];
                        if ns != 2 && 0x42 + nlen * 2 <= v.len() {
                            if nnames == names.len() {
                                out.dropped_names += 1;
                                continue;
                            }
                            // offset of the name inside the record
                            let vstart = v.as_ptr() as usize - rec_ro.as_ptr() as usize;
                            names[nnames] = (u64le(v, 0), vstart + 0x42, nlen * 2);
                            nnames += 1;
                        }
                    }
                }
            }
            0x80 => {
                let unnamed = a.name_len == 0;
                if rno == 8 && !unnamed {
                    continue; // $BadClus:$Bad spans the whole volume (sparse)
                }
                if a.non_res {
                    if let Some((_, real, _, on_disk)) = a.sizes() {
                        if unnamed {
                            size = Some(real);
                        }
                        alloc += on_disk;
                        if a.aflags & 0x0001 != 0 {
                            extra |= flags::COMPRESSED;
                        }
                        if a.aflags & 0x8000 != 0 {
                            extra |= flags::SPARSE;
                        }
                        if !unnamed && a.name_is("WofCompressedData") {
                            extra |= flags::WOF | flags::COMPRESSED;
                        }
                    }
                } else if unnamed {
                    size = Some(a.value().map(|v| v.len() as u64).unwrap_or(0));
                }
            }
            0xA0 | 0xB0 => {
                if let Some((_, _, _, on_disk)) = a.sizes() {
                    alloc += on_disk;
                }
            }
            0xC0 => {
                if let Some(v) = a.value() {
                    if v.len() >= 4 {
                        reparse_tag = u32le(v, 0);
                    }
                }
            }
            _ => {}
        }
    }
    // A non-resident $REPARSE_POINT (or one in an extension record) leaves no tag here; the
    // $FILE_NAME dup info has one at 0x3C. Best effort: that copy is updated lazily and may miss a
    // tag set after the name was written, but it never invents one, as both SI and FN must say
    // reparse point. With EAs the field is the EA size, which maps to no flag.
    if reparse_tag == 0 && fattr & ATTR_REPARSE != 0 {
        reparse_tag = fn_tag;
    }

    if base != 0 {
        // Extension record: route everything to the base record.
        let tag_flags = if reparse_tag != 0 { flags::REPARSE | reparse_flags(reparse_tag) } else { 0 };
        let mut e = ExtRec { base: base as u32, size, alloc_add: alloc, flags_add: extra | tag_flags, names: Vec::new() };
        for &(pref, off, len) in &names[..nnames] {
            let (o, l) = push_name_utf16(&mut out.names, &rec_ro[off..off + len]);
            e.names.push((pref, o, l));
        }
        if e.size.is_some() || e.alloc_add > 0 || !e.names.is_empty() || e.flags_add != 0 {
            out.ext.push(e);
        }
        return;
    }

    let mut fl = flags::IN_USE | attr_flags(fattr, reparse_tag) | extra;
    if is_dir {
        fl |= flags::DIR;
    }
    *seq = u16le(rec_ro, 0x10);
    node.flags = fl;
    node.size = if is_dir { 0 } else { size.unwrap_or(0) };
    node.alloc = alloc;
    node.mtime = filetime_to_minutes(mtime);
    node.parent = NONE;
    if nnames > 0 {
        let (pref, off, len) = names[0];
        let (o, l) = push_name_utf16(&mut out.names, &rec_ro[off..off + len]);
        node.name_off = o;
        node.name_len = l;
        node.parent = (pref & 0x0000_FFFF_FFFF_FFFF).min(u32::MAX as u64 - 1) as u32;
        *pseq = (pref >> 48) as u16;
        if !is_dir {
            for &(pref2, off2, len2) in &names[1..nnames] {
                let (o2, l2) = push_name_utf16(&mut out.names, &rec_ro[off2..off2 + len2]);
                out.links.push(ExtraLink { base: rno, parent_ref: pref2, name_off: o2, name_len: l2 });
            }
        }
    }
}

pub struct NtfsScan {
    pub builder: TreeBuilder,
    pub records: u64,
    pub bytes_read: u64,
    pub serial: u64,
    pub cluster_size: u32,
    pub total_bytes: u64,
    pub counts: MftCounts,
    /// How long each reading and each parsing thread was busy, on average.
    pub read_ms: u64,
    pub parse_ms: u64,
    pub assemble_ms: u64,
}

/// A scan that could not be done: the step that failed and why.
#[derive(Debug)]
pub struct ScanError {
    pub step: Step,
    pub error: io::Error,
}

impl ScanError {
    pub fn cancelled(&self) -> bool {
        self.error.kind() == io::ErrorKind::Interrupted
    }
}

struct Task {
    first: u32,
    count: u32,
}

/// Scans a whole NTFS volume through `rdr`. `io_threads` concurrent readers
/// feed `parse_threads` parsers.
pub fn scan(rdr: &dyn VolumeReader, label: &str, progress: &Progress, io_threads: usize, parse_threads: usize) -> Result<NtfsScan, ScanError> {
    let at = |step: Step| move |error: io::Error| ScanError { step, error };
    let layout = read_layout(rdr).map_err(at(Step::ReadLayout))?;
    let rs = layout.record_size as usize;
    let n = layout.total_records as usize;
    if n <= ROOT_RECORD as usize {
        return Err(at(Step::ReadLayout)(io::Error::new(io::ErrorKind::InvalidData, "MFT too small")));
    }
    let per_task = (TASK_BYTES / rs).max(1);
    let mut tasks = Vec::new();
    let mut f = 0usize;
    let mut skipped = 0u64;
    while f < n {
        let c = per_task.min(n - f);
        let used = match &layout.bitmap {
            Some(bm) => (f..f + c).any(|r| bm.get(r / 8).map(|b| b & (1 << (r % 8)) != 0).unwrap_or(true)),
            None => true,
        };
        if used {
            tasks.push(Task { first: f as u32, count: c as u32 });
        } else {
            skipped += c as u64;
        }
        f += c;
    }
    let total_bytes_to_read = (n as u64 - skipped) * rs as u64;
    progress.total.store(total_bytes_to_read, Ordering::Relaxed);

    let mut nodes = vec![Node { parent: NONE, ..Default::default() }; n];
    let mut seq = vec![0u16; n];
    let mut pseq = vec![0u16; n];
    let nodes_p = crate::tree::SyncPtr(nodes.as_mut_ptr());
    let seq_p = crate::tree::SyncPtr(seq.as_mut_ptr());
    let pseq_p = crate::tree::SyncPtr(pseq.as_mut_ptr());

    let io_threads = io_threads.clamp(1, 32);
    let parse_threads = parse_threads.clamp(1, 64);
    let pool_size = io_threads * 2 + parse_threads.min(8);
    let (free_tx, free_rx): (Sender<AlignedBuf>, Receiver<AlignedBuf>) = bounded(pool_size);
    for _ in 0..pool_size {
        free_tx.send(AlignedBuf::new(per_task * rs)).unwrap();
    }
    let (work_tx, work_rx) = bounded::<(usize, AlignedBuf)>(pool_size);
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<ChunkOut>> = Mutex::new(Vec::with_capacity(tasks.len()));
    let err: Mutex<Option<io::Error>> = Mutex::new(None);
    let (read_ns, parse_ns) = (AtomicU64::new(0), AtomicU64::new(0));
    let busy = |sum: &AtomicU64, t0: Instant| sum.fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);

    std::thread::scope(|s| {
        for _ in 0..io_threads {
            let work_tx = work_tx.clone();
            let free_rx = free_rx.clone();
            let tasks = &tasks;
            let layout = &layout;
            let next = &next;
            let err = &err;
            let (read_ns, busy) = (&read_ns, &busy);
            s.spawn(move || loop {
                if progress.cancelled() {
                    break;
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= tasks.len() {
                    break;
                }
                let t = &tasks[i];
                let mut buf = match free_rx.recv() {
                    Ok(b) => b,
                    Err(_) => break,
                };
                let len = t.count as usize * rs;
                let off = t.first as u64 * rs as u64;
                let t0 = Instant::now();
                let read = layout.read_range(rdr, off, len as u64, &mut buf.as_mut_slice()[..len]);
                busy(read_ns, t0);
                if let Err(e) = read {
                    // the first one: the others may only follow from it
                    err.lock().get_or_insert(e);
                    progress.cancel.store(true, Ordering::Relaxed);
                    break;
                }
                progress.done.fetch_add(len as u64, Ordering::Relaxed);
                if work_tx.send((i, buf)).is_err() {
                    break;
                }
            });
        }
        drop(work_tx);
        for _ in 0..parse_threads {
            let work_rx = work_rx.clone();
            let free_tx = free_tx.clone();
            let tasks = &tasks;
            let results = &results;
            let (parse_ns, busy) = (&parse_ns, &busy);
            s.spawn(move || {
                while let Ok((i, mut buf)) = work_rx.recv() {
                    let t0 = Instant::now();
                    let t = &tasks[i];
                    let mut out = ChunkOut { first_record: t.first, count: t.count, ..Default::default() };
                    out.names.reserve(t.count as usize * 24);
                    let data = buf.as_mut_slice();
                    for k in 0..t.count as usize {
                        let r = t.first as usize + k;
                        let rec = &mut data[k * rs..(k + 1) * rs];
                        unsafe {
                            parse_record(rec, r as u32, &mut *nodes_p.get().add(r), &mut *seq_p.get().add(r), &mut *pseq_p.get().add(r), &mut out);
                        }
                    }
                    busy(parse_ns, t0);
                    progress.files.fetch_add(t.count as u64, Ordering::Relaxed);
                    results.lock().push(out);
                    let _ = free_tx.send(buf);
                }
            });
        }
    });
    drop(work_rx);
    if let Some(e) = err.into_inner() {
        return Err(at(Step::ReadRecords)(e));
    }
    if progress.cancelled() {
        return Err(at(Step::ReadRecords)(io::Error::new(io::ErrorKind::Interrupted, "cancelled")));
    }

    let mut chunks = results.into_inner();
    chunks.sort_by_key(|c| c.first_record);
    let t0 = Instant::now();
    let per_thread = |ns: AtomicU64, threads: usize| ns.into_inner() / threads as u64 / 1_000_000;
    let mut s = assemble(nodes, seq, pseq, chunks, label, &layout, total_bytes_to_read);
    (s.read_ms, s.parse_ms) = (per_thread(read_ns, io_threads), per_thread(parse_ns, parse_threads));
    s.assemble_ms = t0.elapsed().as_millis() as u64;
    Ok(s)
}

fn assemble(mut nodes: Vec<Node>, seq: Vec<u16>, mut pseq: Vec<u16>, chunks: Vec<ChunkOut>, label: &str, layout: &MftLayout, bytes_read: u64) -> NtfsScan {
    use rayon::prelude::*;
    let n = nodes.len();
    let mut counts = MftCounts {
        bad_fixups: chunks.iter().map(|c| c.bad_fixups).sum(),
        dropped_names: chunks.iter().map(|c| c.dropped_names).sum(),
        bitmap_error: layout.bitmap_error.clone(),
        attribute_list_error: layout.list_error.clone(),
        ..Default::default()
    };
    // 1. Concatenate names and fix offsets.
    let total_names: usize = chunks.iter().map(|c| c.names.len()).sum();
    let mut names = Vec::with_capacity(total_names + label.len() + 64);
    let mut bases = Vec::with_capacity(chunks.len());
    for c in &chunks {
        bases.push(names.len() as u32);
        names.extend_from_slice(&c.names);
    }
    {
        let np = crate::tree::SyncPtr(nodes.as_mut_ptr());
        chunks.par_iter().zip(bases.par_iter()).for_each(|(c, &b)| {
            for r in c.first_record..c.first_record + c.count {
                let nd = unsafe { &mut *np.get().add(r as usize) };
                if nd.flags & flags::IN_USE != 0 && nd.name_len > 0 {
                    nd.name_off += b;
                }
            }
        });
    }
    // 2. Extension records.
    let mut extra_links: Vec<(u32, u64, u32, u16)> = Vec::new();
    for (c, &b) in chunks.iter().zip(bases.iter()) {
        for e in &c.ext {
            let bi = e.base as usize;
            if bi >= n || nodes[bi].flags & flags::IN_USE == 0 {
                continue;
            }
            let nd = &mut nodes[bi];
            if let Some(sz) = e.size {
                if !nd.is_dir() {
                    nd.size = sz;
                }
            }
            nd.alloc += e.alloc_add;
            nd.flags |= e.flags_add;
            for &(pref, o, l) in &e.names {
                if nd.parent == NONE {
                    nd.parent = (pref & 0x0000_FFFF_FFFF_FFFF).min(u32::MAX as u64 - 1) as u32;
                    nd.name_off = o + b;
                    nd.name_len = l;
                    pseq[bi] = (pref >> 48) as u16;
                } else if !nd.is_dir() {
                    extra_links.push((e.base, pref, o + b, l));
                }
            }
        }
        for l in &c.links {
            extra_links.push((l.base, l.parent_ref, l.name_off + b, l.name_len));
        }
    }
    // 3. Hard links become extra nodes sharing a link key.
    let mut link_keys: Vec<(u32, u64)> = Vec::new();
    if !extra_links.is_empty() {
        extra_links.sort_by_key(|x| x.0);
        nodes.reserve(extra_links.len() + 1);
        pseq.reserve(extra_links.len() + 1);
        link_keys.reserve(extra_links.len() * 2);
        let mut last = NONE;
        for (base, pref, off, len) in extra_links {
            let b = nodes[base as usize];
            if b.flags & flags::IN_USE == 0 {
                continue;
            }
            if base != last {
                link_keys.push((base, base as u64 + 1));
                last = base;
            }
            let id = nodes.len() as u32;
            nodes.push(Node {
                size: b.size,
                alloc: b.alloc,
                parent: (pref & 0x0000_FFFF_FFFF_FFFF).min(u32::MAX as u64 - 1) as u32,
                name_off: off,
                name_len: len,
                mtime: b.mtime,
                flags: b.flags | flags::HARDLINK,
                ..Default::default()
            });
            pseq.push((pref >> 48) as u16);
            link_keys.push((id, base as u64 + 1));
        }
    }
    // 4. Validate parents; collect orphans.
    let root = ROOT_RECORD;
    let total = nodes.len();
    // 0 = fine, 1 = orphan, 2 = nameless record with a bad parent (dropped)
    let verdict: Vec<u8> = {
        use rayon::prelude::*;
        let nodes = &nodes;
        let (seq, pseq) = (&seq, &pseq);
        (0..total)
            .into_par_iter()
            .map(|i| {
                let nd = &nodes[i];
                if i as u32 == root || nd.flags & flags::IN_USE == 0 {
                    return 0;
                }
                let p = nd.parent as usize;
                let ok = p < n && nodes[p].flags & flags::IN_USE != 0 && nodes[p].flags & flags::DIR != 0 && seq[p] == pseq[i] && p != i;
                match (ok, nd.name_len == 0) {
                    (true, _) => 0,
                    (false, false) => 1,
                    (false, true) => 2,
                }
            })
            .collect()
    };
    let mut orphans: Vec<u32> = Vec::new();
    for (i, &v) in verdict.iter().enumerate() {
        match v {
            1 => orphans.push(i as u32),
            2 => nodes[i].flags &= !flags::IN_USE,
            _ => {}
        }
    }
    counts.orphans = orphans.len() as u64;
    // 5. Root.
    {
        let off = names.len() as u32;
        names.extend_from_slice(label.as_bytes());
        let r = &mut nodes[root as usize];
        r.parent = NONE;
        r.name_off = off;
        r.name_len = label.len() as u16;
        r.flags |= flags::FS_ROOT | flags::DIR | flags::IN_USE;
    }
    if !orphans.is_empty() {
        let off = names.len() as u32;
        let nm = "$Orphaned files";
        names.extend_from_slice(nm.as_bytes());
        let id = nodes.len() as u32;
        nodes.push(Node { parent: root, name_off: off, name_len: nm.len() as u16, flags: flags::DIR | flags::IN_USE | flags::VIRTUAL | flags::ORPHANS, ..Default::default() });
        for o in orphans {
            nodes[o as usize].parent = id;
        }
    }
    let builder = TreeBuilder { nodes, names, link_keys, root, windows: true };
    NtfsScan {
        builder,
        records: n as u64,
        bytes_read,
        serial: layout.boot.serial,
        cluster_size: layout.boot.cluster_size,
        total_bytes: layout.boot.total_sectors * layout.boot.bytes_per_sector as u64,
        counts,
        read_ms: 0,
        parse_ms: 0,
        assemble_ms: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runlist_decoding() {
        // 0x21: len 1 byte, off 2 bytes: len=0x18, lcn=0x5634
        // 0x11: len 1, off 1: len=0x10, delta=-0x10 (0xF0)
        // 0x01: sparse run len 0x08
        let data = [0x21, 0x18, 0x34, 0x56, 0x11, 0x10, 0xF0, 0x01, 0x08, 0x00];
        let r = decode_runs(&data, 0);
        assert_eq!(r[0], Run { vcn: 0, len: 0x18, lcn: Some(0x5634) });
        assert_eq!(r[1], Run { vcn: 0x18, len: 0x10, lcn: Some(0x5624) });
        assert_eq!(r[2], Run { vcn: 0x28, len: 0x08, lcn: None });
    }

    #[test]
    fn fixup_roundtrip() {
        let mut rec = vec![0u8; 1024];
        rec[0..4].copy_from_slice(b"FILE");
        rec[4..6].copy_from_slice(&0x30u16.to_le_bytes());
        rec[6..8].copy_from_slice(&3u16.to_le_bytes());
        rec[0x30..0x32].copy_from_slice(&[0xAB, 0xCD]);
        rec[0x32..0x34].copy_from_slice(&[1, 2]);
        rec[0x34..0x36].copy_from_slice(&[3, 4]);
        rec[510..512].copy_from_slice(&[0xAB, 0xCD]);
        rec[1022..1024].copy_from_slice(&[0xAB, 0xCD]);
        assert!(apply_fixup(&mut rec));
        assert_eq!(&rec[510..512], &[1, 2]);
        assert_eq!(&rec[1022..1024], &[3, 4]);
        let mut bad = rec.clone();
        bad[4..6].copy_from_slice(&0x30u16.to_le_bytes());
        bad[1022..1024].copy_from_slice(&[0, 0]);
        bad[510..512].copy_from_slice(&[0xAB, 0xCD]);
        bad[0x30..0x32].copy_from_slice(&[0xAB, 0xCD]);
        assert!(!apply_fixup(&mut bad));
    }

    #[test]
    fn ea_bit_is_not_cloud() {
        // a signed program with a code-integrity cache EA
        assert_eq!(attr_flags(0x0004_0020, 0) & flags::CLOUD, 0);
        assert_eq!(attr_flags(ATTR_EA | ATTR_READONLY, 0), flags::READONLY);
    }

    #[test]
    fn cloud_means_online_only() {
        let online = attr_flags(0x0040_1620, 0x9000_001A);
        let want = flags::CLOUD | flags::OFFLINE | flags::SPARSE | flags::REPARSE;
        assert_eq!(online & want, want);
        assert_ne!(attr_flags(0x0050_1620, 0x9000_301A) & flags::CLOUD, 0);
        // locally available, always kept on this device: synced, but here
        assert_eq!(attr_flags(0x0420, 0x9000_001A) & (flags::CLOUD | flags::SYNCED), flags::SYNCED);
        let pinned = attr_flags(0x8_0420, 0x9000_101A);
        assert_eq!(pinned & (flags::PINNED | flags::CLOUD | flags::SYNCED), flags::PINNED | flags::SYNCED);
        // OFFLINE alone is any app's say-so
        assert_eq!(attr_flags(0x1020, 0), flags::OFFLINE);
        assert_ne!(attr_flags(0x1420, 0x9000_001A) & flags::CLOUD, 0);
        // HSM / Azure File Sync without a cloud tag
        assert_ne!(attr_flags(0x40_0020, 0) & flags::CLOUD, 0);
        // a folder placeholder kept on this device; the directory bit is the caller's
        assert_eq!(attr_flags(0x0410, 0x9000_601A), flags::REPARSE | flags::SYNCED);
    }

    #[test]
    fn reparse_tags() {
        for t in [0x9000_001A, 0x9000_101A, 0x9000_F01A] {
            assert!(is_cloud_tag(t), "{t:#x}");
        }
        // ProjFS, WCI, Azure File Sync folder, AF_UNIX
        for t in [0x9000_001C, 0x9000_1018, 0x9000_0027, 0x8000_0023] {
            assert!(!is_cloud_tag(t), "{t:#x}");
            assert_eq!(reparse_flags(t), 0, "{t:#x}");
        }
        for t in [0xA000_000C, 0xA000_0003, 0xA000_001D] {
            assert_eq!(reparse_flags(t), flags::SYMLINK, "{t:#x}");
        }
        assert_eq!(reparse_flags(0x8000_0017), flags::WOF | flags::COMPRESSED);
        assert_eq!(reparse_flags(0x9000_101A), flags::SYNCED);
        assert_eq!(attr_flags(0, 0xA000_000C), flags::REPARSE | flags::SYMLINK);
        for t in [0xA000_0003, 0xA000_000C, 0xA000_001D, 0xA000_0019] {
            assert!(is_name_surrogate(t), "{t:#x}");
        }
        for t in [0x9000_601A, 0x9000_001A, 0x9000_001C, 0x9000_1018, 0x8000_0017] {
            assert!(!is_name_surrogate(t), "{t:#x}");
        }
        // the walker lists plain and cloud folders only
        assert!(descends(0x10, 0));
        for t in [0x9000_001A, 0x9000_601A, 0x9000_F01A] {
            assert!(descends(0x10 | ATTR_REPARSE, t), "{t:#x}");
            // not one whose listing is still in the cloud
            assert!(!descends(0x10 | ATTR_REPARSE | ATTR_RECALL_ON_OPEN, t), "{t:#x}");
        }
        // links, ProjFS, WCI, DFS, an unknown tag, a tag that could not be read
        for t in [0xA000_0003, 0xA000_000C, 0xA000_001D, 0xA000_0019, 0x9000_001C, 0x9000_1018, 0x8000_000A, 0x8000_0023, 0] {
            assert!(!descends(0x10 | ATTR_REPARSE, t), "{t:#x}");
        }
    }

    /// A 1 KiB in-use FILE record (no fixups) holding resident attributes.
    fn record(base: u64, attrs: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut r = vec![0u8; 1024];
        r[0..4].copy_from_slice(b"FILE");
        r[0x10..0x12].copy_from_slice(&1u16.to_le_bytes());
        r[0x14..0x16].copy_from_slice(&0x38u16.to_le_bytes());
        r[0x16..0x18].copy_from_slice(&1u16.to_le_bytes());
        r[0x20..0x28].copy_from_slice(&base.to_le_bytes());
        let mut off = 0x38;
        for (ty, v) in attrs {
            let len = (0x18 + v.len()).div_ceil(8) * 8;
            r[off..off + 4].copy_from_slice(&ty.to_le_bytes());
            r[off + 4..off + 8].copy_from_slice(&(len as u32).to_le_bytes());
            r[off + 0x10..off + 0x14].copy_from_slice(&(v.len() as u32).to_le_bytes());
            r[off + 0x14..off + 0x16].copy_from_slice(&0x18u16.to_le_bytes());
            r[off + 0x18..off + 0x18 + v.len()].copy_from_slice(v);
            off += len;
        }
        r[off..off + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        r[0x18..0x1C].copy_from_slice(&(off as u32 + 8).to_le_bytes());
        r
    }

    fn si(attr: u32) -> (u32, Vec<u8>) {
        let mut v = vec![0u8; 0x48];
        v[0x20..0x24].copy_from_slice(&attr.to_le_bytes());
        (0x10, v)
    }

    fn fname(parent: u64, fa: u32, ext: u32, name: &str) -> (u32, Vec<u8>) {
        let w: Vec<u16> = name.encode_utf16().collect();
        let mut v = vec![0u8; 0x42 + 2 * w.len()];
        v[0..8].copy_from_slice(&parent.to_le_bytes());
        v[0x38..0x3C].copy_from_slice(&fa.to_le_bytes());
        v[0x3C..0x40].copy_from_slice(&ext.to_le_bytes());
        v[0x40] = w.len() as u8;
        v[0x41] = 1;
        for (i, c) in w.iter().enumerate() {
            v[0x42 + 2 * i..0x44 + 2 * i].copy_from_slice(&c.to_le_bytes());
        }
        (0x30, v)
    }

    fn reparse(tag: u32) -> (u32, Vec<u8>) {
        let mut v = tag.to_le_bytes().to_vec();
        v.extend_from_slice(&4u16.to_le_bytes());
        v.extend_from_slice(&[0, 0, 1, 2, 3, 4]);
        (0xC0, v)
    }

    fn parse(mut rec: Vec<u8>) -> (Node, ChunkOut) {
        let (mut node, mut seq, mut pseq, mut out) = (Node::default(), 0u16, 0u16, ChunkOut::default());
        parse_record(&mut rec, 40, &mut node, &mut seq, &mut pseq, &mut out);
        (node, out)
    }

    #[test]
    fn record_flags() {
        let both = flags::REPARSE | flags::SYMLINK;
        // (a) a program with an EA
        let (n, _) = parse(record(0, &[si(0x0004_0020), fname(5, 0x0004_0020, 0x80, "app.exe")]));
        assert_eq!(n.flags & (flags::IN_USE | flags::CLOUD), flags::IN_USE);
        assert_eq!(n.name_len, 7);
        // (b) online-only placeholder with a resident reparse point
        let (n, _) = parse(record(0, &[si(0x0040_1620), fname(5, 0x0040_1620, 0x9000_001A, "a.pdf"), reparse(0x9000_001A)]));
        assert_eq!(n.flags & (flags::CLOUD | flags::REPARSE), flags::CLOUD | flags::REPARSE);
        // (c) non-resident reparse point: the tag comes from $FILE_NAME
        let (n, _) = parse(record(0, &[si(0x1420), fname(5, 0x1420, 0x9000_001A, "b.pdf")]));
        assert_eq!(n.flags & (flags::CLOUD | flags::REPARSE), flags::CLOUD | flags::REPARSE);
        // (d) same for a symlink
        let (n, _) = parse(record(0, &[si(0x420), fname(5, 0x420, 0xA000_000C, "link")]));
        assert_eq!(n.flags & both, both);
        // (e) a reparse point in an extension record reaches the base record
        let (_, out) = parse(record(7, &[reparse(0xA000_000C)]));
        assert_eq!(out.ext.len(), 1);
        assert_eq!(out.ext[0].flags_add, both);
        // (f) the fallback needs the reparse bit in $STANDARD_INFORMATION too
        let (n, _) = parse(record(0, &[si(0x20), fname(5, 0x420, 0xA000_000C, "stale")]));
        assert_eq!(n.flags & both, 0);
    }

    /// `record` with its two sectors' ends protected by fixups, as on disk.
    fn protected(mut r: Vec<u8>) -> Vec<u8> {
        r[4..6].copy_from_slice(&0x30u16.to_le_bytes());
        r[6..8].copy_from_slice(&3u16.to_le_bytes());
        r[0x30..0x32].copy_from_slice(&[0xAB, 0xCD]);
        for (i, end) in [510, 1022].into_iter().enumerate() {
            r.copy_within(end..end + 2, 0x32 + 2 * i);
            r[end..end + 2].copy_from_slice(&[0xAB, 0xCD]);
        }
        r
    }

    #[test]
    fn records_that_cannot_be_used_are_counted() {
        let file = || protected(record(0, &[si(0x20), fname(5, 0x20, 0, "a.txt")]));
        let (n, out) = parse(file());
        assert!(n.flags & flags::IN_USE != 0 && out.bad_fixups == 0);
        // its second sector is from another write
        let mut torn = file();
        torn[1022] ^= 1;
        let (n, out) = parse(torn.clone());
        assert_eq!((n.flags, out.bad_fixups), (0, 1));
        // a free record had nothing to lose
        torn[0x16] = 0;
        assert_eq!(parse(torn).1.bad_fixups, 0);
        // marked by NTFS itself
        let mut baad = file();
        baad[..4].copy_from_slice(b"BAAD");
        assert_eq!(parse(baad).1.bad_fixups, 1);
        // never used
        assert_eq!(parse(vec![0; 1024]).1.bad_fixups, 0);
        // eight names are read, DOS names do not count
        let mut attrs = vec![si(0x20)];
        attrs.extend((0..9).map(|i| fname(5, 0x20, 0, &format!("{i}"))));
        let (_, out) = parse(record(0, &attrs));
        assert_eq!((out.links.len(), out.dropped_names), (7, 1));
        attrs.truncate(9);
        attrs.push(fname(5, 0x20, 0, "D"));
        attrs[9].1[0x41] = 2;
        assert_eq!(parse(record(0, &attrs)).1.dropped_names, 0);
    }

    /// A volume in memory: the boot sector, then `$MFT` at cluster 1 with
    /// `records` from number 5 on. Reads at or beyond `bad` fail.
    struct Mem {
        data: Vec<u8>,
        bad: u64,
    }

    impl VolumeReader for Mem {
        fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
            if off + buf.len() as u64 > self.bad {
                return Err(io::Error::from_raw_os_error(23));
            }
            for (i, b) in buf.iter_mut().enumerate() {
                *b = self.data.get(off as usize + i).copied().unwrap_or(0);
            }
            Ok(())
        }
    }

    /// A non-resident attribute of `clusters` clusters at `lcn`.
    fn non_resident(ty: u32, lcn: u8, clusters: u8) -> Vec<u8> {
        let mut a = vec![0u8; 0x48];
        a[0..4].copy_from_slice(&ty.to_le_bytes());
        a[4..8].copy_from_slice(&0x48u32.to_le_bytes());
        a[8] = 1;
        a[0x20..0x22].copy_from_slice(&0x40u16.to_le_bytes());
        for o in [0x28, 0x30, 0x38] {
            a[o..o + 8].copy_from_slice(&(clusters as u64 * 4096).to_le_bytes());
        }
        a[0x40..0x43].copy_from_slice(&[0x11, clusters, lcn]);
        a
    }

    fn volume(records: &[Vec<u8>]) -> Mem {
        let mut data = vec![0u8; 4096];
        data[3..11].copy_from_slice(b"NTFS    ");
        data[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
        data[0x0D] = 8;
        data[0x28..0x30].copy_from_slice(&1024u64.to_le_bytes());
        data[0x30..0x38].copy_from_slice(&1u64.to_le_bytes());
        data[0x40] = (-10i8) as u8;
        // the table in clusters 1 to 4, its bitmap in cluster 100
        let mut mft = record(0, &[]);
        let attrs = [non_resident(0x80, 1, 4), non_resident(0xB0, 100, 1), 0xFFFF_FFFFu32.to_le_bytes().to_vec()].concat();
        mft[0x38..0x38 + attrs.len()].copy_from_slice(&attrs);
        mft[0x18..0x1C].copy_from_slice(&(0x38 + attrs.len() as u32 + 4).to_le_bytes());
        data.extend(mft);
        data.resize(4096 + 5 * 1024, 0);
        records.iter().for_each(|r| data.extend(r));
        Mem { data, bad: u64::MAX }
    }

    #[test]
    fn a_damaged_table_is_read_and_says_what_is_missing() {
        let dir = |parent| {
            let mut r = record(0, &[si(0x10), fname(parent, 0x10, 0, "dir")]);
            r[0x16] = 3;
            protected(r)
        };
        let file = |parent, name: &str| protected(record(0, &[si(0x20), fname(parent, 0x20, 0, name)]));
        // the sequence number of every record is 1
        let at = |n: u64| n | 1 << 48;
        let mut torn = file(at(6), "torn.txt");
        torn[510] ^= 1;
        let recs = [dir(at(5)), dir(at(5)), file(at(6), "kept.txt"), torn, file(at(9) + (1 << 48), "lost.txt")];
        let mut vol = volume(&recs);
        let whole = scan(&vol, "X:", &Progress::default(), 2, 2).unwrap();
        // the bitmap, all zero here, says no record is used
        assert_eq!(whole.counts, MftCounts::default());
        // it cannot be read: all of the table is
        vol.bad = 100 * 4096;
        let s = scan(&vol, "X:", &Progress::default(), 2, 2).unwrap();
        assert_eq!(s.counts, MftCounts { bad_fixups: 1, orphans: 1, bitmap_error: Some(Cause::from(&io::Error::from_raw_os_error(23))), ..Default::default() });
        let t = s.builder.finalize(crate::tree::TreeInfo { root_path: "X:\\".into(), ..Default::default() });
        assert!(t.resolve("X:\\dir\\kept.txt").is_some() && t.resolve("X:\\dir\\torn.txt").is_none() && t.resolve("X:\\$Orphaned files\\lost.txt").is_some());
        // a table that cannot be read names the step and the error
        vol.bad = 3 * 4096;
        let e = scan(&vol, "X:", &Progress::default(), 2, 2).err().unwrap();
        assert_eq!((e.step, e.error.raw_os_error(), e.cancelled()), (Step::ReadRecords, Some(23), false));
        vol.bad = 0;
        assert_eq!(scan(&vol, "X:", &Progress::default(), 2, 2).err().map(|e| e.step), Some(Step::ReadLayout));
        // cancelled is no failure of a step
        let prog = Progress::default();
        prog.cancel.store(true, Ordering::Relaxed);
        vol.bad = u64::MAX;
        assert!(scan(&vol, "X:", &prog, 2, 2).err().unwrap().cancelled());
    }
}
