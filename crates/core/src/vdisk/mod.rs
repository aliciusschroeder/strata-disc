//! Virtual disk images read in place. The image file is opened read-only and
//! never mounted: a `Disk` maps an offset on the virtual disk to the file (or
//! files) that hold it, and what was never written reads as zeros.

pub mod part;
pub mod vhdx;
pub mod vmdk;

use crate::ntfs::VolumeReader;
use std::io;
use std::path::{Path, PathBuf};

/// Why an image could not be read.
#[derive(Debug)]
pub enum Error {
    /// Another program has the file open and does not share it (a running virtual machine).
    InUse(PathBuf),
    /// A file the image needs is not there: the parent of a snapshot, an extent.
    Missing(PathBuf),
    /// Not an image of a kind read here, or a damaged one.
    Invalid(String),
    /// A sound image that uses something not read yet.
    Unsupported(String),
    Io(PathBuf, io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string());
        match self {
            Error::InUse(p) => write!(f, "{} is in use by another program, most likely a running virtual machine", name(p)),
            Error::Missing(p) => write!(f, "{} is missing", p.display()),
            Error::Invalid(s) | Error::Unsupported(s) => f.write_str(s),
            Error::Io(p, e) => write!(f, "{}: {e}", name(p)),
        }
    }
}

impl std::error::Error for Error {}

pub(crate) fn invalid(s: impl Into<String>) -> Error {
    Error::Invalid(s.into())
}

pub(crate) fn unsupported(s: impl Into<String>) -> Error {
    Error::Unsupported(s.into())
}

/// A file read at any offset from any thread.
pub trait Source: Send + Sync {
    /// Fills `buf` from `offset`; what lies past the end reads as zeros.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    fn len(&self) -> u64;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

pub struct FileSource {
    file: std::fs::File,
    len: u64,
}

impl FileSource {
    /// Opens `path` for reading, sharing it with whoever reads or writes it.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let file = std::fs::File::open(path).map_err(|e| open_error(path, e))?;
        let len = file.metadata().map_err(|e| Error::Io(path.to_path_buf(), e))?.len();
        Ok(FileSource { file, len })
    }
}

/// ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION: the file is open elsewhere without sharing.
fn open_error(path: &Path, e: io::Error) -> Error {
    if e.kind() == io::ErrorKind::NotFound {
        Error::Missing(path.to_path_buf())
    } else if cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)) {
        Error::InUse(path.to_path_buf())
    } else {
        Error::Io(path.to_path_buf(), e)
    }
}

impl Source for FileSource {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        while done < buf.len() {
            // an offset no file reaches (a damaged image names any) is past the end
            let Some(at) = offset.checked_add(done as u64).filter(|&at| at < self.len) else { break };
            #[cfg(unix)]
            let n = std::os::unix::fs::FileExt::read_at(&self.file, &mut buf[done..], at);
            #[cfg(windows)]
            let n = std::os::windows::fs::FileExt::seek_read(&self.file, &mut buf[done..], at);
            match n {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        buf[done..].fill(0);
        Ok(())
    }

    fn len(&self) -> u64 {
        self.len
    }
}

impl Source for Vec<u8> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let have = (Vec::len(self) as u64).saturating_sub(offset).min(buf.len() as u64) as usize;
        if have > 0 {
            buf[..have].copy_from_slice(&self[offset as usize..offset as usize + have]);
        }
        buf[have..].fill(0);
        Ok(())
    }

    fn len(&self) -> u64 {
        Vec::len(self) as u64
    }
}

/// A virtual disk as its guest sees it.
pub trait Disk: Send + Sync {
    /// Size in bytes.
    fn size(&self) -> u64;
    /// Bytes per sector (512 or 4096).
    fn sector(&self) -> u32 {
        512
    }
    /// Fills `buf` from `offset`; what was never written, and what lies past
    /// the end of the disk, reads as zeros.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
}

/// A file that is the disk, byte for byte (a flat VMDK extent, a raw image).
pub struct Raw {
    pub src: Box<dyn Source>,
    /// Where the disk starts in the file.
    pub start: u64,
    pub size: u64,
}

impl Raw {
    pub fn open(path: &Path) -> Result<Raw, Error> {
        let src = FileSource::open(path)?;
        let size = src.len();
        Ok(Raw { src: Box::new(src), start: 0, size })
    }
}

impl Disk for Raw {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let have = self.size.saturating_sub(offset).min(buf.len() as u64) as usize;
        if have > 0 {
            self.src.read_at(self.start.saturating_add(offset), &mut buf[..have])?;
        }
        buf[have..].fill(0);
        Ok(())
    }
}

/// An opened image.
pub struct Image {
    pub disk: Box<dyn Disk>,
    /// "VHDX" or "VMDK".
    pub format: &'static str,
    /// What kind of it: "dynamic", "differencing", "streamOptimized", …
    pub kind: String,
    /// Every file the disk is read from: the image itself first, then its
    /// extents and the parents of a snapshot.
    pub files: Vec<PathBuf>,
}

/// Snapshots chain to parents; a chain longer than this is a loop.
pub(crate) const MAX_CHAIN: usize = 64;

/// Opens the image at `path`, whatever its name says: the first bytes decide.
pub fn open(path: &Path) -> Result<Image, Error> {
    open_chained(path, 0)
}

pub(crate) fn open_chained(path: &Path, depth: usize) -> Result<Image, Error> {
    if depth > MAX_CHAIN {
        return Err(invalid("the image's chain of parents does not end"));
    }
    open_source(path, Box::new(FileSource::open(path)?), depth)
}

/// Opens the image whose bytes `src` holds; `path` is where it is (its name
/// says what it may be, and its folder is where its other files are).
pub(crate) fn open_source(path: &Path, src: Box<dyn Source>, depth: usize) -> Result<Image, Error> {
    let mut head = [0u8; 512];
    src.read_at(0, &mut head).map_err(|e| Error::Io(path.to_path_buf(), e))?;
    let named = |ext: &str| path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext));
    if &head[..8] == vhdx::SIGNATURE {
        return vhdx::open(path, src, depth);
    }
    if vmdk::is_vmdk(&head) || named("vmdk") {
        return vmdk::open(path, src, depth);
    }
    let what = match &head {
        h if &h[..8] == b"conectix" || footer_is(&*src, b"conectix") => "a VHD image (the older format); only VHDX is read",
        h if &h[..4] == b"QFI\xfb" => "a QCOW image; only VHDX and VMDK are read",
        h if h[..40].starts_with(b"<<< ") && &h[64..68] == b"\x7f\x10\xda\xbe" => "a VirtualBox VDI image; only VHDX and VMDK are read",
        _ if named("vhdx") || named("avhdx") => "not a VHDX image: its signature is missing",
        _ => "not a virtual disk image Strata reads (VHDX, VMDK)",
    };
    Err(if what.starts_with("not") { invalid(what) } else { unsupported(what) })
}

fn footer_is(src: &dyn Source, sig: &[u8; 8]) -> bool {
    let mut f = [0u8; 8];
    src.len() >= 512 && src.read_at(src.len() - 512, &mut f).is_ok() && &f == sig
}

/// Part of a disk as a volume of its own (a partition).
pub struct Slice<'a> {
    pub disk: &'a dyn Disk,
    pub start: u64,
    pub len: u64,
}

impl Slice<'_> {
    pub fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let have = self.len.saturating_sub(offset).min(buf.len() as u64) as usize;
        if have > 0 {
            self.disk.read_at(self.start.saturating_add(offset), &mut buf[..have])?;
        }
        buf[have..].fill(0);
        Ok(())
    }
}

impl VolumeReader for Slice<'_> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.read(offset, buf)
    }
}

/// `named` (a path as Windows or Linux writes it) seen from folder `dir`:
/// a relative one below `dir`, an absolute one as it is.
pub fn join_path(dir: &Path, named: &str) -> PathBuf {
    let b = named.as_bytes();
    let windows_abs = named.starts_with("\\\\") || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'));
    if windows_abs || Path::new(named).is_absolute() {
        return PathBuf::from(named);
    }
    let mut out = dir.to_path_buf();
    for part in named.split(['\\', '/']) {
        match part {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            p => out.push(p),
        }
    }
    out
}

/// The last component of a path written with either separator.
pub fn base_name(named: &str) -> &str {
    named.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or(named)
}

#[inline]
pub(crate) fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
#[inline]
pub(crate) fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
#[inline]
pub(crate) fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

const fn crc_table(poly: u32) -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ poly } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}

static CRC32C: [u32; 256] = crc_table(0x82F6_3B78);
static CRC32: [u32; 256] = crc_table(0xEDB8_8320);

fn crc(table: &[u32; 256], parts: &[&[u8]]) -> u32 {
    let mut c = !0u32;
    for p in parts {
        for &b in *p {
            c = table[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
        }
    }
    !c
}

/// CRC-32C (Castagnoli) of `parts` one after another, as VHDX checksums are.
pub(crate) fn crc32c(parts: &[&[u8]]) -> u32 {
    crc(&CRC32C, parts)
}

/// CRC-32 (IEEE) of `parts` one after another, as GPT checksums are.
pub(crate) fn crc32(parts: &[&[u8]]) -> u32 {
    crc(&CRC32, parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums() {
        assert_eq!(crc32c(&[b"123456789"]), 0xE306_9283);
        assert_eq!(crc32c(&[b"1234", b"56789"]), 0xE306_9283);
        assert_eq!(crc32(&[b"123456789"]), 0xCBF4_3926);
    }

    #[test]
    fn paths_of_parents_and_extents() {
        let dir = Path::new("/vm/disks");
        assert_eq!(join_path(dir, "disk-s001.vmdk"), Path::new("/vm/disks/disk-s001.vmdk"));
        assert_eq!(join_path(dir, "..\\base\\win.vhdx"), Path::new("/vm/base/win.vhdx"));
        assert_eq!(join_path(dir, "./sub/../a.vmdk"), Path::new("/vm/disks/a.vmdk"));
        assert_eq!(join_path(dir, "C:\\VMs\\base.vhdx"), Path::new("C:\\VMs\\base.vhdx"));
        assert_eq!(join_path(dir, "\\\\?\\C:\\VMs\\base.vhdx"), Path::new("\\\\?\\C:\\VMs\\base.vhdx"));
        assert_eq!(base_name("C:\\VMs\\base.vhdx"), "base.vhdx");
        assert_eq!(base_name("/vm/base.vmdk"), "base.vmdk");
        assert_eq!(base_name("base.vmdk"), "base.vmdk");
    }

    #[test]
    fn what_lies_past_the_end_reads_as_zeros() {
        let src: Vec<u8> = (1..=10).collect();
        let mut b = [9u8; 6];
        src.read_at(7, &mut b).unwrap();
        assert_eq!(b, [8, 9, 10, 0, 0, 0]);
        let raw = Raw { src: Box::new(src), start: 2, size: 5 };
        let mut b = [9u8; 4];
        raw.read_at(3, &mut b).unwrap();
        assert_eq!(b, [6, 7, 0, 0]);
        let s = Slice { disk: &raw, start: 1, len: 3 };
        let mut b = [9u8; 5];
        s.read(1, &mut b).unwrap();
        assert_eq!(b, [5, 6, 0, 0, 0]);
    }
}
