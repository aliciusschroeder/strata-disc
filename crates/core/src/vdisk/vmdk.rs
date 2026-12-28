//! VMDK images (VMware, VirtualBox, OVA exports).
//!
//! A VMDK is a text descriptor listing extents: files that each hold a run of
//! the disk's sectors, flat (the sectors as they are) or sparse (grains of 64
//! KiB found through a two-level table, deflate-compressed in a
//! stream-optimized file). The descriptor is a file of its own, or sits inside
//! the one sparse file of a monolithic disk. A snapshot names its parent, and
//! what it has no grain for is read from there.

use super::{base_name, invalid, join_path, le16, le32, le64, open_chained, unsupported, Disk, Error, FileSource, Image, Source};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SECTOR: u64 = 512;
const SPARSE_MAGIC: &[u8; 4] = b"KDMV";
/// ESXi's older sparse format (redo logs, `-delta.vmdk`).
const COWD_MAGIC: &[u8; 4] = b"COWD";
const SESPARSE_MAGIC: u64 = 0xcafe_babe;
const FLAG_REDUNDANT_GD: u32 = 1 << 1;
const FLAG_ZERO_GRAIN: u32 = 1 << 2;
const FLAG_COMPRESSED: u32 = 1 << 16;
const FLAG_MARKERS: u32 = 1 << 17;
const GD_AT_END: u64 = u64::MAX;
/// A descriptor file is a few hundred bytes of text; nothing this large is one.
const MAX_DESCRIPTOR: u64 = 4 << 20;

/// Whether the first sector of a file is the start of a VMDK file of any kind.
pub(crate) fn is_vmdk(head: &[u8]) -> bool {
    head.starts_with(SPARSE_MAGIC) || head.starts_with(COWD_MAGIC) || is_descriptor(head)
}

fn is_descriptor(head: &[u8]) -> bool {
    let text = String::from_utf8_lossy(&head[..head.len().min(512)]).to_ascii_lowercase();
    text.contains("# disk descriptorfile") || (text.contains("version=") && text.contains("createtype"))
}

#[derive(Debug, Default, PartialEq)]
struct Descriptor {
    create_type: String,
    parent: Option<String>,
    extents: Vec<ExtentLine>,
}

#[derive(Debug, PartialEq)]
struct ExtentLine {
    /// NOACCESS: the guest never sees what the file holds.
    readable: bool,
    sectors: u64,
    /// FLAT, SPARSE, ZERO, VMFS, …
    kind: String,
    file: Option<String>,
    /// Flat extents: the sector of the file the extent starts at.
    offset: u64,
}

fn parse_descriptor(text: &str) -> Descriptor {
    let mut d = Descriptor::default();
    let mut parent_cid = String::new();
    for line in text.lines() {
        let line = line.trim().trim_matches('\0');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut words = line.split_whitespace();
        let access = words.next().unwrap_or("").to_ascii_uppercase();
        if matches!(access.as_str(), "RW" | "RDONLY" | "NOACCESS") {
            let Some(sectors) = words.next().and_then(|w| w.parse::<u64>().ok()) else { continue };
            let kind = words.next().unwrap_or("").to_ascii_uppercase();
            // the name is quoted and may hold spaces; a flat extent's offset follows it
            let (file, rest) = match (line.find('"'), line.rfind('"')) {
                (Some(a), Some(b)) if b > a => (Some(line[a + 1..b].to_string()), &line[b + 1..]),
                _ => (None, ""),
            };
            let offset = rest.split_whitespace().next().and_then(|w| w.parse().ok()).unwrap_or(0);
            d.extents.push(ExtentLine { readable: access != "NOACCESS", sectors, kind, file, offset });
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim().trim_matches('"');
        match key.trim().to_ascii_lowercase().as_str() {
            "createtype" => d.create_type = value.to_string(),
            "parentfilenamehint" if !value.is_empty() => d.parent = Some(value.to_string()),
            "parentcid" => parent_cid = value.to_ascii_lowercase(),
            _ => {}
        }
    }
    // no parent content: a hint left behind by a tool means nothing
    if parent_cid == "ffffffff" {
        d.parent = None;
    }
    d
}

/// A hosted sparse extent: grains found through the grain directory and its tables.
struct Sparse {
    src: Box<dyn Source>,
    /// Sectors per grain.
    grain: u64,
    /// Entries per grain table.
    per_table: u64,
    /// Sector of each grain table (0: none of its grains are here).
    directory: Vec<u32>,
    zero_grain: bool,
    compressed: bool,
    markers: bool,
    tables: Mutex<FxHashMap<u32, Arc<Vec<u32>>>>,
    /// Grains inflated last, newest at the end.
    inflated: Mutex<Vec<(u64, Arc<Vec<u8>>)>>,
}

/// What the header of a sparse extent says.
struct SparseHeader {
    flags: u32,
    capacity: u64,
    grain: u64,
    desc_offset: u64,
    desc_sectors: u64,
    per_table: u64,
    redundant_gd: u64,
    gd: u64,
    compressed: bool,
}

fn sparse_header(h: &[u8]) -> Option<SparseHeader> {
    (h.len() >= 512 && h.starts_with(SPARSE_MAGIC)).then(|| SparseHeader {
        flags: le32(h, 8),
        capacity: le64(h, 12),
        grain: le64(h, 20),
        desc_offset: le64(h, 28),
        desc_sectors: le64(h, 36),
        per_table: le32(h, 44) as u64,
        redundant_gd: le64(h, 48),
        gd: le64(h, 56),
        compressed: le16(h, 77) == 1,
    })
}

impl Sparse {
    /// Reads the tables of the sparse extent `src`; also returns its header.
    fn open(src: Box<dyn Source>, path: &Path) -> Result<(Sparse, SparseHeader), Error> {
        let io_err = |e| Error::Io(path.to_path_buf(), e);
        let mut h = [0u8; 512];
        src.read_at(0, &mut h).map_err(io_err)?;
        if h.starts_with(COWD_MAGIC) {
            return Err(unsupported("an ESXi snapshot (vmfsSparse); these are not read yet"));
        }
        let version = le32(&h, 4);
        let mut head = sparse_header(&h).ok_or_else(|| invalid(format!("{} is not a VMDK sparse extent", base_name(&path.to_string_lossy()))))?;
        if !(1..=3).contains(&version) {
            return Err(unsupported(format!("a VMDK image of version {version}; versions 1 to 3 are read")));
        }
        if head.gd == GD_AT_END {
            // a stream-optimized file ends in: footer marker, footer (the header again, with the directory's place), end-of-stream marker
            let len = src.len();
            let mut f = [0u8; 512];
            if len >= 1536 {
                src.read_at(len - 1024, &mut f).map_err(io_err)?;
            }
            head = sparse_header(&f).filter(|f| f.gd != GD_AT_END).ok_or_else(|| invalid("the VMDK image is cut short: its footer is missing"))?;
        }
        if head.gd == 0 && head.flags & FLAG_REDUNDANT_GD != 0 {
            head.gd = head.redundant_gd;
        }
        let table_sectors = head.per_table.checked_mul(head.grain).unwrap_or(0);
        if !head.grain.is_power_of_two() || head.grain > (1 << 21) || head.per_table == 0 || head.per_table > 4096 || head.gd == 0 {
            return Err(invalid("the VMDK image's header is damaged"));
        }
        let tables = head.capacity.div_ceil(table_sectors);
        if tables > (64 << 20) {
            return Err(invalid("the VMDK image's header is damaged: its size cannot be"));
        }
        let mut raw = vec![0u8; tables as usize * 4];
        src.read_at(head.gd.saturating_mul(SECTOR), &mut raw).map_err(io_err)?;
        let directory = raw.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
        let s = Sparse {
            src,
            grain: head.grain,
            per_table: head.per_table,
            directory,
            zero_grain: head.flags & FLAG_ZERO_GRAIN != 0,
            compressed: head.compressed || head.flags & FLAG_COMPRESSED != 0,
            markers: head.flags & FLAG_MARKERS != 0,
            tables: Mutex::new(FxHashMap::default()),
            inflated: Mutex::new(Vec::new()),
        };
        Ok((s, head))
    }

    fn table(&self, sector: u32) -> io::Result<Arc<Vec<u32>>> {
        if let Some(t) = self.tables.lock().get(&sector) {
            return Ok(t.clone());
        }
        let mut raw = vec![0u8; self.per_table as usize * 4];
        self.src.read_at(sector as u64 * SECTOR, &mut raw)?;
        let t: Arc<Vec<u32>> = Arc::new(raw.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect());
        self.tables.lock().insert(sector, t.clone());
        Ok(t)
    }

    /// The whole grain at `sector` of the file, inflated.
    fn inflate(&self, sector: u64) -> io::Result<Arc<Vec<u8>>> {
        if let Some((_, g)) = self.inflated.lock().iter().rev().find(|g| g.0 == sector) {
            return Ok(g.clone());
        }
        let grain_bytes = (self.grain * SECTOR) as usize;
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "a compressed grain of the VMDK image is damaged");
        // with markers the grain says how long it is; without, it is no longer than deflate can make it
        let (skip, len) = if self.markers {
            let mut m = [0u8; 12];
            self.src.read_at(sector * SECTOR, &mut m)?;
            (12, le32(&m, 8) as usize)
        } else {
            (0, grain_bytes + grain_bytes / 8 + 1024)
        };
        if len == 0 || len > 2 * grain_bytes + 1024 {
            return Err(bad());
        }
        let mut packed = vec![0u8; len];
        self.src.read_at(sector * SECTOR + skip, &mut packed)?;
        let mut data = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&packed, grain_bytes).map_err(|_| bad())?;
        data.resize(grain_bytes, 0);
        let data = Arc::new(data);
        let mut cache = self.inflated.lock();
        if cache.len() >= 64 {
            cache.remove(0);
        }
        cache.push((sector, data.clone()));
        Ok(data)
    }

    /// Fills `buf` from `offset` of the extent, inside one grain. False when
    /// the extent has no such grain (it is the parent's, or was never written).
    fn read_grain(&self, offset: u64, buf: &mut [u8]) -> io::Result<bool> {
        let grain_bytes = self.grain * SECTOR;
        let grain = offset / grain_bytes;
        let in_grain = offset % grain_bytes;
        let table = self.directory.get((grain / self.per_table) as usize).copied().unwrap_or(0);
        if table == 0 {
            return Ok(false);
        }
        let entry = self.table(table)?[(grain % self.per_table) as usize];
        match entry {
            0 => return Ok(false),
            1 if self.zero_grain => buf.fill(0),
            e if self.compressed => {
                let g = self.inflate(e as u64)?;
                buf.copy_from_slice(&g[in_grain as usize..in_grain as usize + buf.len()]);
            }
            e => self.src.read_at(e as u64 * SECTOR + in_grain, buf)?,
        }
        Ok(true)
    }
}

enum Data {
    /// The sectors as they are, from this offset of the file.
    Flat(Box<dyn Source>, u64),
    Sparse(Sparse),
    Zero,
}

struct Extent {
    start: u64,
    len: u64,
    data: Data,
}

pub struct Vmdk {
    extents: Vec<Extent>,
    size: u64,
    parent: Option<Box<dyn Disk>>,
}

impl Disk for Vmdk {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let have = self.size.saturating_sub(offset).min(buf.len() as u64) as usize;
        let (buf, past) = buf.split_at_mut(have);
        past.fill(0);
        let mut done = 0usize;
        let mut i = self.extents.partition_point(|e| e.start + e.len <= offset);
        while done < buf.len() {
            let pos = offset + done as u64;
            let Some(e) = self.extents.get(i) else {
                buf[done..].fill(0);
                break;
            };
            let in_extent = pos - e.start;
            let n = ((e.len - in_extent) as usize).min(buf.len() - done);
            let dst = &mut buf[done..done + n];
            match &e.data {
                Data::Flat(src, at) => src.read_at(at.saturating_add(in_extent), dst)?,
                Data::Zero => dst.fill(0),
                Data::Sparse(s) => {
                    let grain_bytes = s.grain * SECTOR;
                    let mut d = 0usize;
                    while d < n {
                        let off = in_extent + d as u64;
                        let m = ((grain_bytes - off % grain_bytes) as usize).min(n - d);
                        let part = &mut dst[d..d + m];
                        if !s.read_grain(off, part)? {
                            match &self.parent {
                                Some(p) => p.read_at(pos + d as u64, part)?,
                                None => part.fill(0),
                            }
                        }
                        d += m;
                    }
                }
            }
            done += n;
            i += 1;
        }
        Ok(())
    }
}

/// The descriptor a data file belongs to, by the names VMware gives the
/// pieces of a disk: `disk-flat.vmdk`, `disk-s001.vmdk`, `disk-f001.vmdk`,
/// `disk-delta.vmdk` and `disk-sesparse.vmdk` are all parts of `disk.vmdk`.
fn descriptor_for(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let stem = name.get(..name.len().checked_sub(5)?).filter(|_| name.to_ascii_lowercase().ends_with(".vmdk"))?;
    let (base, piece) = stem.rsplit_once('-')?;
    let p = piece.to_ascii_lowercase();
    let numbered = p.len() == 4 && (p.starts_with('s') || p.starts_with('f')) && p[1..].bytes().all(|b| b.is_ascii_digit());
    (numbered || matches!(p.as_str(), "flat" | "delta" | "sesparse") && !base.is_empty()).then(|| path.with_file_name(format!("{base}.vmdk")))
}

/// The text of the descriptor file `src`, if it is one.
fn descriptor_text(src: &dyn Source) -> Option<String> {
    if src.len() > MAX_DESCRIPTOR {
        return None;
    }
    let mut raw = vec![0u8; src.len() as usize];
    src.read_at(0, &mut raw).ok()?;
    is_descriptor(&raw).then(|| String::from_utf8_lossy(&raw).into_owned())
}

pub(crate) fn open(path: &Path, src: Box<dyn Source>, depth: usize) -> Result<Image, Error> {
    let io_err = |e| Error::Io(path.to_path_buf(), e);
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = base_name(&path.to_string_lossy()).to_string();
    let mut head = [0u8; 512];
    src.read_at(0, &mut head).map_err(io_err)?;
    let text = descriptor_text(&*src);
    // the descriptor inside a sparse file (the pieces of a split disk have room for one, left empty)
    let inside = sparse_header(&head).filter(|h| h.desc_offset != 0).map(|h| {
        let mut text = vec![0u8; (h.desc_sectors.min(MAX_DESCRIPTOR / SECTOR) * SECTOR) as usize];
        src.read_at(h.desc_offset.saturating_mul(SECTOR), &mut text).map_err(io_err)?;
        let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
        Ok(parse_descriptor(&String::from_utf8_lossy(&text[..end])))
    });
    let inside = inside.transpose()?.filter(|d| *d != Descriptor::default());

    // one piece of a disk was picked: the disk is what its descriptor says
    if text.is_none() && inside.is_none() {
        if let Some(d) = descriptor_for(path).filter(|d| d.is_file() && d != path) {
            let listed = FileSource::open(&d).ok().and_then(|s| descriptor_text(&s)).is_some_and(|t| t.to_ascii_lowercase().contains(&name.to_ascii_lowercase()));
            if listed {
                return open_chained(&d, depth + 1);
            }
        }
    }

    let mut files = vec![path.to_path_buf()];
    let mut extents = Vec::new();
    let mut size = 0u64;
    let desc;
    if let Some(text) = text {
        desc = parse_descriptor(&text);
        if desc.extents.is_empty() {
            return Err(invalid(format!("{name} lists no extents: it is not a VMDK descriptor Strata can read")));
        }
        for line in &desc.extents {
            let len = line.sectors.saturating_mul(SECTOR);
            let file = || line.file.as_deref().map(|f| join_path(dir, f)).ok_or_else(|| invalid(format!("{name} has an extent without a file")));
            let data = match line.kind.as_str() {
                _ if !line.readable => Data::Zero,
                "ZERO" => Data::Zero,
                "FLAT" | "VMFS" => {
                    let p = file()?;
                    let s = FileSource::open(&p)?;
                    files.push(p);
                    Data::Flat(Box::new(s), line.offset.saturating_mul(SECTOR))
                }
                "SPARSE" => {
                    let p = file()?;
                    let (s, _) = Sparse::open(Box::new(FileSource::open(&p)?), &p)?;
                    files.push(p);
                    Data::Sparse(s)
                }
                "VMFSSPARSE" | "SESPARSE" => return Err(unsupported("an ESXi snapshot (vmfsSparse, seSparse); these are not read yet")),
                "VMFSRDM" | "VMFSRAW" => return Err(unsupported("a VMDK that stands for a physical disk; there is no image to read")),
                other => return Err(unsupported(format!("a VMDK with an extent of type {other}, which is not read yet"))),
            };
            extents.push(Extent { start: size, len, data });
            size = size.checked_add(len).ok_or_else(|| invalid(format!("{name} describes a disk larger than a disk can be")))?;
        }
    } else if head.starts_with(SPARSE_MAGIC) {
        // a monolithic sparse file: the extent, with the descriptor inside
        let (s, h) = Sparse::open(src, path)?;
        desc = inside.unwrap_or_default();
        size = h.capacity.saturating_mul(SECTOR);
        extents.push(Extent { start: 0, len: size, data: Data::Sparse(s) });
    } else if head.starts_with(COWD_MAGIC) || le64(&head, 0) == SESPARSE_MAGIC {
        return Err(unsupported("an ESXi snapshot (vmfsSparse, seSparse); these are not read yet"));
    } else if name.to_ascii_lowercase().ends_with("-flat.vmdk") {
        // the data file of an ESXi disk whose descriptor is gone: it is the disk
        desc = Descriptor { create_type: "vmfs".into(), ..Default::default() };
        size = src.len();
        extents.push(Extent { start: 0, len: size, data: Data::Flat(src, 0) });
    } else {
        return Err(invalid(format!("{name} is not a VMDK image: it is neither a descriptor nor a sparse extent")));
    }
    if size == 0 {
        return Err(invalid(format!("{name} describes a disk of no size")));
    }

    let mut parent = None;
    if let Some(hint) = &desc.parent {
        // as it was written, or by its name next to this file (a folder moved as a whole)
        let named = join_path(dir, hint);
        let beside = dir.join(base_name(hint));
        let found = [&named, &beside].into_iter().find(|p| p.is_file()).ok_or_else(|| Error::Missing(named.clone()))?;
        let p = open_chained(found, depth + 1)?;
        files.extend(p.files);
        parent = Some(p.disk);
    }
    let sparse = extents.iter().find_map(|e| match &e.data {
        Data::Sparse(s) => Some(s.compressed),
        _ => None,
    });
    let kind = match (desc.create_type.as_str(), sparse) {
        ("", Some(true)) => "streamOptimized".to_string(),
        ("", Some(false)) => "monolithicSparse".to_string(),
        ("", None) => "flat".to_string(),
        (t, _) => t.to_string(),
    };
    Ok(Image { disk: Box::new(Vmdk { extents, size, parent }), format: "VMDK", kind, files })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::vdisk::vhdx::tests::temp_dir;

    const GRAIN: u64 = 128;
    const GRAIN_BYTES: usize = (GRAIN * SECTOR) as usize;

    fn header(capacity: u64, flags: u32, desc: (u64, u64), gd: u64, compressed: bool) -> Vec<u8> {
        let mut h = vec![0u8; 512];
        h[..4].copy_from_slice(SPARSE_MAGIC);
        h[4..8].copy_from_slice(&(if compressed { 3u32 } else { 1 }).to_le_bytes());
        h[8..12].copy_from_slice(&(flags | 1).to_le_bytes());
        h[12..20].copy_from_slice(&capacity.to_le_bytes());
        h[20..28].copy_from_slice(&GRAIN.to_le_bytes());
        h[28..36].copy_from_slice(&desc.0.to_le_bytes());
        h[36..44].copy_from_slice(&desc.1.to_le_bytes());
        h[44..48].copy_from_slice(&512u32.to_le_bytes());
        h[56..64].copy_from_slice(&gd.to_le_bytes());
        h[73..77].copy_from_slice(b"\n \r\n");
        h[77..79].copy_from_slice(&(compressed as u16).to_le_bytes());
        h
    }

    fn pad(v: &mut Vec<u8>) {
        v.resize(v.len().div_ceil(512) * 512, 0);
    }

    /// A sparse extent of `capacity` sectors holding `grains` (grain number,
    /// bytes; None: a grain marked as zeros), as VMware Workstation lays it
    /// out, or stream-optimized as an OVA export is.
    pub fn sparse(capacity: u64, descriptor: &str, grains: &[(u64, Option<Vec<u8>>)], stream: bool) -> Vec<u8> {
        let tables = capacity.div_ceil(512 * GRAIN) as usize;
        let mut gts = vec![vec![0u32; 512]; tables];
        let mut out;
        let desc = if descriptor.is_empty() { (0, 0) } else { (1, 20) };
        let lay_tables = |out: &mut Vec<u8>, gts: &[Vec<u32>], markers: bool| -> u64 {
            let mut gd = Vec::new();
            for t in gts {
                if markers {
                    let mut m = vec![0u8; 512];
                    m[..8].copy_from_slice(&4u64.to_le_bytes());
                    m[12..16].copy_from_slice(&1u32.to_le_bytes());
                    out.extend_from_slice(&m);
                }
                gd.push((out.len() / 512) as u32);
                out.extend(t.iter().flat_map(|e| e.to_le_bytes()));
            }
            if markers {
                let mut m = vec![0u8; 512];
                m[..8].copy_from_slice(&1u64.to_le_bytes());
                m[12..16].copy_from_slice(&2u32.to_le_bytes());
                out.extend_from_slice(&m);
            }
            let at = (out.len() / 512) as u64;
            out.extend(gd.iter().flat_map(|e| e.to_le_bytes()));
            pad(out);
            at
        };
        if stream {
            out = header(capacity, FLAG_COMPRESSED | FLAG_MARKERS, desc, GD_AT_END, true);
            out.resize(21 * 512, 0);
            out[512..512 + descriptor.len()].copy_from_slice(descriptor.as_bytes());
            for (g, data) in grains {
                let data = data.as_ref().expect("a stream-optimized file leaves zero grains out");
                gts[*g as usize / 512][*g as usize % 512] = (out.len() / 512) as u32;
                let packed = miniz_oxide::deflate::compress_to_vec_zlib(data, 6);
                out.extend_from_slice(&(g * GRAIN).to_le_bytes());
                out.extend_from_slice(&(packed.len() as u32).to_le_bytes());
                out.extend_from_slice(&packed);
                pad(&mut out);
            }
            let gd = lay_tables(&mut out, &gts, true);
            let mut m = vec![0u8; 512];
            m[..8].copy_from_slice(&1u64.to_le_bytes());
            m[12..16].copy_from_slice(&3u32.to_le_bytes());
            out.extend_from_slice(&m);
            out.extend_from_slice(&header(capacity, FLAG_COMPRESSED | FLAG_MARKERS, desc, gd, true));
            out.extend_from_slice(&[0u8; 512]);
        } else {
            // tables first, as their place is in the header; grains after them
            let tables_at = 21u64;
            let first_grain = (tables_at + tables as u64 * 4 + (tables as u64 * 4).div_ceil(512)).div_ceil(GRAIN) * GRAIN;
            let mut next = first_grain;
            let mut body = Vec::new();
            for (g, data) in grains {
                gts[*g as usize / 512][*g as usize % 512] = match data {
                    None => 1,
                    Some(d) => {
                        body.extend_from_slice(d);
                        next += GRAIN;
                        (next - GRAIN) as u32
                    }
                };
            }
            out = vec![0u8; 21 * 512];
            out[512..512 + descriptor.len()].copy_from_slice(descriptor.as_bytes());
            let gd = lay_tables(&mut out, &gts, false);
            out[..512].copy_from_slice(&header(capacity, FLAG_ZERO_GRAIN, desc, gd, false));
            out.resize(first_grain as usize * 512, 0);
            out.extend_from_slice(&body);
        }
        out
    }

    fn grain(tag: u8) -> Vec<u8> {
        (0..GRAIN_BYTES).map(|i| tag ^ (i / 512) as u8 ^ (i as u8).wrapping_mul(13)).collect()
    }

    fn read(d: &dyn Disk, off: u64, len: usize) -> Vec<u8> {
        let mut b = vec![0xEEu8; len];
        d.read_at(off, &mut b).unwrap();
        b
    }

    fn descriptor(create: &str, extents: &str, parent: Option<&str>) -> String {
        let p = parent.map(|p| format!("parentCID=12345678\nparentFileNameHint=\"{p}\"\n")).unwrap_or_else(|| "parentCID=ffffffff\n".into());
        format!("# Disk DescriptorFile\nversion=1\nCID=fffffffe\n{p}createType=\"{create}\"\n\n# Extent description\n{extents}\n# The Disk Data Base\n#DDB\nddb.adapterType = \"ide\"\n")
    }

    #[test]
    fn descriptors() {
        let d = parse_descriptor(&descriptor(
            "twoGbMaxExtentSparse",
            "RW 4192256 SPARSE \"my disk-s001.vmdk\"\nRDONLY 2048 FLAT \"flat.vmdk\" 63\nNOACCESS 100 ZERO\nrw 8 VMFS \"x-flat.vmdk\"\n",
            Some("..\\base\\b.vmdk"),
        ));
        assert_eq!(d.create_type, "twoGbMaxExtentSparse");
        assert_eq!(d.parent.as_deref(), Some("..\\base\\b.vmdk"));
        let e = |readable, sectors, kind: &str, file: Option<&str>, offset| ExtentLine { readable, sectors, kind: kind.into(), file: file.map(String::from), offset };
        assert_eq!(
            d.extents,
            vec![
                e(true, 4192256, "SPARSE", Some("my disk-s001.vmdk"), 0),
                e(true, 2048, "FLAT", Some("flat.vmdk"), 63),
                e(false, 100, "ZERO", None, 0),
                e(true, 8, "VMFS", Some("x-flat.vmdk"), 0)
            ]
        );
        // a hint without parent content is no parent
        assert_eq!(parse_descriptor("parentFileNameHint=\"old.vmdk\"\nparentCID=ffffffff\n").parent, None);
        assert!(is_descriptor(b"# Disk DescriptorFile\nversion=1\n"));
        assert!(is_descriptor(b"\n\nversion=1\nCID=1\ncreateType=\"vmfs\"\n"));
        assert!(!is_descriptor(b"MZ\x90\0version"));
    }

    #[test]
    fn pieces_name_their_descriptor() {
        // compared as paths: Windows joins them with a backslash
        let d = |n: &str| descriptor_for(Path::new(n));
        assert_eq!(d("/vm/disk-flat.vmdk").as_deref(), Some(Path::new("/vm/disk.vmdk")));
        assert_eq!(d("/vm/my-disk-s012.VMDK").as_deref(), Some(Path::new("/vm/my-disk.vmdk")));
        assert_eq!(d("/vm/disk-f001.vmdk").as_deref(), Some(Path::new("/vm/disk.vmdk")));
        assert_eq!(d("/vm/disk-000001-delta.vmdk").as_deref(), Some(Path::new("/vm/disk-000001.vmdk")));
        assert_eq!(d("/vm/disk.vmdk"), None);
        assert_eq!(d("/vm/win-server.vmdk"), None);
        assert_eq!(d("/vm/disk-s01.vmdk"), None);
    }

    #[test]
    fn monolithic_sparse_and_stream_optimized() {
        let dir = temp_dir("vmdk-mono");
        let capacity = 3 * 512 * GRAIN / 2;
        let (g0, g700) = (grain(1), grain(2));
        for (stream, create) in [(false, "monolithicSparse"), (true, "streamOptimized")] {
            let desc = descriptor(create, &format!("RW {capacity} SPARSE \"renamed-since.vmdk\"\n"), None);
            let zero = if stream { vec![] } else { vec![(5, None)] };
            let grains = [vec![(0, Some(g0.clone())), (700, Some(g700.clone()))], zero].concat();
            let p = dir.join(format!("{create}.vmdk"));
            std::fs::write(&p, sparse(capacity, &desc, &grains, stream)).unwrap();
            let img = crate::vdisk::open(&p).unwrap();
            assert_eq!((img.format, img.kind.as_str(), img.disk.size(), img.disk.sector()), ("VMDK", create, capacity * 512, 512));
            assert_eq!(img.files, vec![p.clone()]);
            assert_eq!(read(&*img.disk, 0, GRAIN_BYTES), g0);
            assert_eq!(read(&*img.disk, 700 * GRAIN_BYTES as u64 + 777, 3000), &g700[777..3777]);
            // from a grain into what was never written, and unaligned
            let got = read(&*img.disk, GRAIN_BYTES as u64 - 100, 300);
            assert_eq!(&got[..100], &g0[GRAIN_BYTES - 100..]);
            assert!(got[100..].iter().all(|&b| b == 0));
            assert!(read(&*img.disk, 5 * GRAIN_BYTES as u64, GRAIN_BYTES).iter().all(|&b| b == 0));
            // past the end
            assert!(read(&*img.disk, capacity * 512 - 512, 2048).iter().all(|&b| b == 0));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extents_in_files_of_their_own() {
        let dir = temp_dir("vmdk-split");
        let piece = 512 * GRAIN;
        let (a, b) = (grain(7), grain(8));
        std::fs::write(dir.join("d-s001.vmdk"), sparse(piece, "", &[(3, Some(a.clone()))], false)).unwrap();
        std::fs::write(dir.join("d-s002.vmdk"), sparse(piece, "", &[(0, Some(b.clone()))], false)).unwrap();
        let flat: Vec<u8> = (0..(63 + 16) * 512).map(|i| (i / 512) as u8).collect();
        std::fs::write(dir.join("d-f003.vmdk"), &flat).unwrap();
        let lines = format!("RW {piece} SPARSE \"d-s001.vmdk\"\nRW {piece} SPARSE \"d-s002.vmdk\"\nRW 16 FLAT \"d-f003.vmdk\" 63\nRW 8 ZERO\nNOACCESS 16 FLAT \"d-f003.vmdk\" 0\n");
        let p = dir.join("d.vmdk");
        std::fs::write(&p, descriptor("custom", &lines, None)).unwrap();
        let img = crate::vdisk::open(&p).unwrap();
        assert_eq!((img.kind.as_str(), img.disk.size()), ("custom", (2 * piece + 16 + 8 + 16) * 512));
        assert_eq!(img.files.len(), 4);
        assert_eq!(read(&*img.disk, 3 * GRAIN_BYTES as u64, GRAIN_BYTES), a);
        // the end of the first extent (never written) into the second
        let got = read(&*img.disk, piece * 512 - 4096, 8192);
        assert!(got[..4096].iter().all(|&x| x == 0));
        assert_eq!(&got[4096..], &b[..4096]);
        // the flat extent starts at sector 63 of its file; then zeros
        let got = read(&*img.disk, 2 * piece * 512, 40 * 512);
        assert_eq!(&got[..16 * 512], &flat[63 * 512..]);
        assert!(got[16 * 512..].iter().all(|&x| x == 0));

        // a piece picked by itself opens the disk it is part of
        let part = crate::vdisk::open(&dir.join("d-s002.vmdk")).unwrap();
        assert_eq!(part.disk.size(), img.disk.size());
        assert_eq!(part.files[0], p);
        // a missing extent is named
        std::fs::remove_file(dir.join("d-s002.vmdk")).unwrap();
        assert!(matches!(crate::vdisk::open(&p), Err(Error::Missing(m)) if m == dir.join("d-s002.vmdk")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshots_read_through_to_their_parents() {
        let dir = temp_dir("vmdk-snap");
        let capacity = 512 * GRAIN;
        let (base0, base1, snap1, top2) = (grain(1), grain(2), grain(3), grain(4));
        std::fs::write(dir.join("base-flat.vmdk"), [base0.clone(), base1.clone(), vec![0x55; (capacity as usize - 2 * GRAIN as usize) * 512]].concat()).unwrap();
        std::fs::write(dir.join("base.vmdk"), descriptor("vmfs", &format!("RW {capacity} VMFS \"base-flat.vmdk\"\n"), None)).unwrap();
        let line = format!("RW {capacity} SPARSE \"x.vmdk\"\n");
        std::fs::write(dir.join("snap1.vmdk"), sparse(capacity, &descriptor("monolithicSparse", &line, Some("base.vmdk")), &[(1, Some(snap1.clone())), (3, None)], false)).unwrap();
        // the top snapshot names its parent by a path that is gone: found by name beside it
        let top = sparse(capacity, &descriptor("monolithicSparse", &line, Some("C:\\old place\\snap1.vmdk")), &[(2, Some(top2.clone()))], false);
        let p = dir.join("top.vmdk");
        std::fs::write(&p, top).unwrap();
        let img = crate::vdisk::open(&p).unwrap();
        assert_eq!(img.files, vec![p.clone(), dir.join("snap1.vmdk"), dir.join("base.vmdk"), dir.join("base-flat.vmdk")]);
        assert_eq!(read(&*img.disk, 0, GRAIN_BYTES), base0);
        assert_eq!(read(&*img.disk, GRAIN_BYTES as u64, GRAIN_BYTES), snap1);
        assert_eq!(read(&*img.disk, 2 * GRAIN_BYTES as u64, GRAIN_BYTES), top2);
        // zeroed in the middle snapshot, whatever the base holds
        assert!(read(&*img.disk, 3 * GRAIN_BYTES as u64, GRAIN_BYTES).iter().all(|&b| b == 0));
        assert!(read(&*img.disk, 4 * GRAIN_BYTES as u64, GRAIN_BYTES).iter().all(|&b| b == 0x55));
        // the flat file alone is the disk when its descriptor is gone
        std::fs::remove_file(dir.join("base.vmdk")).unwrap();
        let flat = crate::vdisk::open(&dir.join("base-flat.vmdk")).unwrap();
        assert_eq!((flat.kind.as_str(), flat.disk.size()), ("vmfs", capacity * 512));
        assert!(matches!(crate::vdisk::open(&p), Err(Error::Missing(m)) if m == dir.join("base.vmdk")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_is_not_read_says_so() {
        let dir = temp_dir("vmdk-not");
        let p = dir.join("delta.vmdk");
        std::fs::write(&p, [b"COWD".to_vec(), vec![0; 4096]].concat()).unwrap();
        assert!(matches!(crate::vdisk::open(&p), Err(Error::Unsupported(_))));
        std::fs::write(&p, descriptor("vmfsSparse", "RW 100 VMFSSPARSE \"delta-delta.vmdk\"\n", None)).unwrap();
        assert!(matches!(crate::vdisk::open(&p), Err(Error::Unsupported(_))));
        std::fs::write(&p, vec![0x42u8; 70_000]).unwrap();
        assert!(matches!(crate::vdisk::open(&p), Err(Error::Invalid(_))));
        // a stream-optimized file cut short has no footer
        let cut = sparse(512 * GRAIN, "", &[(0, Some(grain(1)))], true);
        std::fs::write(&p, &cut[..cut.len() - 1024]).unwrap();
        assert!(matches!(crate::vdisk::open(&p), Err(Error::Invalid(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
