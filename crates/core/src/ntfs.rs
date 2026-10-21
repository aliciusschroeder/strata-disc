//! Raw NTFS master file table reader.
//!
//! Reads the boot sector, locates `$MFT` and its run list, then streams the
//! whole table with several concurrent readers while a pool of parsers decodes
//! FILE records (fixups, $STANDARD_INFORMATION, $FILE_NAME, $DATA, index
//! allocations, reparse points). Extension records and extra hard-link names
//! are merged afterwards, then the result is handed to `TreeBuilder`.

use crate::tree::{filetime_to_minutes, flags, Node, TreeBuilder, NONE};
use crate::walk::Progress;
use crossbeam_channel::{bounded, Receiver, Sender};
use parking_lot::Mutex;
use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};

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

pub fn reparse_flags(tag: u32) -> u32 {
    match tag {
        0xA000_000C | 0xA000_0003 | 0xA000_001D => flags::SYMLINK,
        0x8000_0017 => flags::WOF | flags::COMPRESSED,
        t if t & 0xFFFF_0FFF == 0x9000_001A => flags::CLOUD,
        0x9000_001A..=0x9000_F01A => flags::CLOUD,
        _ => 0,
    }
}

/// Whether a directory walk goes into a folder that is a reparse point with
/// `tag`: a cloud folder (OneDrive and the like) holds its files here, as the
/// MFT has them; a link, junction or mount point leads elsewhere, and a
/// ProjFS root or container layer shows a provider's listing. Only the cloud
/// tags themselves, not the wider range `reparse_flags` marks as cloud.
pub fn reparse_descends(tag: u32) -> bool {
    tag & 0xFFFF_0FFF == 0x9000_001A
}

fn attr_flags(fattr: u32) -> u32 {
    let mut f = 0;
    if fattr & 0x2 != 0 {
        f |= flags::HIDDEN;
    }
    if fattr & 0x4 != 0 {
        f |= flags::SYSTEM;
    }
    if fattr & 0x1 != 0 {
        f |= flags::READONLY;
    }
    if fattr & 0x800 != 0 {
        f |= flags::COMPRESSED;
    }
    if fattr & 0x200 != 0 {
        f |= flags::SPARSE;
    }
    if fattr & 0x400 != 0 {
        f |= flags::REPARSE;
    }
    if fattr & 0x1000 != 0 {
        f |= flags::OFFLINE | flags::CLOUD;
    }
    if fattr & 0x4000 != 0 {
        f |= flags::ENCRYPTED;
    }
    if fattr & (0x0040_0000 | 0x0004_0000) != 0 {
        f |= flags::CLOUD;
    }
    if fattr & 0x0008_0000 != 0 {
        f |= flags::PINNED;
    }
    f
}

pub struct MftLayout {
    pub boot: Boot,
    pub record_size: u32,
    pub runs: Vec<Run>,
    pub total_records: u64,
    pub bitmap: Option<Vec<u8>>,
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
                bitmap = read_attr_data(rdr, &boot, &a, 1 << 30).ok();
            }
            0x20 => {
                attr_list = read_attr_data(rdr, &boot, &a, 1 << 24).ok();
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
            let tmp = MftLayout { boot: boot.clone(), record_size: rs as u32, runs: runs.clone(), total_records: 0, bitmap: None };
            let mut rec = vec![0u8; rs];
            tmp.read_range(rdr, mref * rs as u64, rs as u64, &mut rec)?;
            if &rec[0..4] != b"FILE" || !apply_fixup(&mut rec) {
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
    Ok(MftLayout { boot, record_size: rs as u32, runs, total_records, bitmap })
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
    if rec.len() < 48 || &rec[0..4] != b"FILE" {
        return;
    }
    if !apply_fixup(rec) {
        return;
    }
    let rflags = u16le(rec, 0x16);
    if rflags & 1 == 0 {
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
                        let nlen = v[0x40] as usize;
                        let ns = v[0x41];
                        if ns != 2 && 0x42 + nlen * 2 <= v.len() && nnames < names.len() {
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

    if base != 0 {
        // Extension record: route everything to the base record.
        let mut e = ExtRec { base: base as u32, size, alloc_add: alloc, flags_add: extra, names: Vec::new() };
        for &(pref, off, len) in &names[..nnames] {
            let (o, l) = push_name_utf16(&mut out.names, &rec_ro[off..off + len]);
            e.names.push((pref, o, l));
        }
        if e.size.is_some() || e.alloc_add > 0 || !e.names.is_empty() || e.flags_add != 0 {
            out.ext.push(e);
        }
        return;
    }

    let mut fl = flags::IN_USE | attr_flags(fattr) | extra;
    if is_dir {
        fl |= flags::DIR;
    }
    if reparse_tag != 0 {
        fl |= flags::REPARSE | reparse_flags(reparse_tag);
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
}

struct Task {
    first: u32,
    count: u32,
}

/// Scans a whole NTFS volume through `rdr`. `io_threads` concurrent readers
/// feed `parse_threads` parsers.
pub fn scan(rdr: &dyn VolumeReader, label: &str, progress: &Progress, io_threads: usize, parse_threads: usize) -> io::Result<NtfsScan> {
    let layout = read_layout(rdr)?;
    let rs = layout.record_size as usize;
    let n = layout.total_records as usize;
    if n <= ROOT_RECORD as usize {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "MFT too small"));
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

    std::thread::scope(|s| {
        for _ in 0..io_threads {
            let work_tx = work_tx.clone();
            let free_rx = free_rx.clone();
            let tasks = &tasks;
            let layout = &layout;
            let next = &next;
            let err = &err;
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
                if let Err(e) = layout.read_range(rdr, off, len as u64, &mut buf.as_mut_slice()[..len]) {
                    *err.lock() = Some(e);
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
            s.spawn(move || {
                while let Ok((i, mut buf)) = work_rx.recv() {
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
                    progress.files.fetch_add(t.count as u64, Ordering::Relaxed);
                    results.lock().push(out);
                    let _ = free_tx.send(buf);
                }
            });
        }
    });
    drop(work_rx);
    if let Some(e) = err.into_inner() {
        return Err(e);
    }
    if progress.cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }

    let mut chunks = results.into_inner();
    chunks.sort_by_key(|c| c.first_record);
    assemble(nodes, seq, pseq, chunks, label, &layout, total_bytes_to_read)
}

fn assemble(mut nodes: Vec<Node>, seq: Vec<u16>, mut pseq: Vec<u16>, chunks: Vec<ChunkOut>, label: &str, layout: &MftLayout, bytes_read: u64) -> io::Result<NtfsScan> {
    use rayon::prelude::*;
    let n = nodes.len();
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
    Ok(NtfsScan {
        builder,
        records: n as u64,
        bytes_read,
        serial: layout.boot.serial,
        cluster_size: layout.boot.cluster_size,
        total_bytes: layout.boot.total_sectors * layout.boot.bytes_per_sector as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_go_into_cloud_folders_only() {
        // OneDrive's tags, and cloud tags in general
        for tag in [0x9000_001A, 0x9000_101A, 0x9000_601A, 0x9000_701A, 0x9000_F01A] {
            assert!(reparse_descends(tag), "{tag:#x}");
        }
        // symlink, junction or mount point, WSL symlink, deduplicated or WOF file, ProjFS, WCI layer, unknown
        for tag in [0xA000_000C, 0xA000_0003, 0xA000_001D, 0x8000_0013, 0x8000_0017, 0x9000_001C, 0x9000_1018, 0] {
            assert!(!reparse_descends(tag), "{tag:#x}");
        }
    }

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
}
