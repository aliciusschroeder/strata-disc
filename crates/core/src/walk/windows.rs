//! Directory enumeration backend for Windows using bulk
//! `GetFileInformationByHandleEx(FileIdExtdDirectoryInfo)` calls. Used for
//! non-NTFS volumes (ReFS Dev Drives, exFAT, network shares) and when the
//! process is not elevated.

use super::{Backend, Entry};
use crate::tree::{filetime_to_minutes, flags};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FileAttributeTagInfo, FileBasicInfo, FileIdBothDirectoryInfo, FileIdExtdDirectoryInfo, FileIdInfo, FileStandardInfo, GetFileInformationByHandleEx,
    FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_BOTH_DIR_INFO, FILE_ID_EXTD_DIR_INFO, FILE_ID_INFO,
    FILE_INFO_BY_HANDLE_CLASS, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, OPEN_EXISTING,
};

pub const ATTR_READONLY: u32 = 0x1;
pub const ATTR_HIDDEN: u32 = 0x2;
pub const ATTR_SYSTEM: u32 = 0x4;
pub const ATTR_DIRECTORY: u32 = 0x10;
pub const ATTR_SPARSE: u32 = 0x200;
pub const ATTR_REPARSE: u32 = 0x400;
pub const ATTR_COMPRESSED: u32 = 0x800;
pub const ATTR_OFFLINE: u32 = 0x1000;
pub const ATTR_ENCRYPTED: u32 = 0x4000;
pub const ATTR_RECALL_ON_OPEN: u32 = 0x40000;
pub const ATTR_PINNED: u32 = 0x80000;
pub const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x400000;

pub struct WinFs {
    /// Track file ids so hard links inside the scanned area are counted once.
    pub dedupe_links: bool,
    /// Set once the file system rejects FileIdExtdDirectoryInfo (FAT, some
    /// network shares); FileIdBothDirectoryInfo is used from then on.
    pub legacy: AtomicBool,
}

impl WinFs {
    pub fn new(dedupe_links: bool) -> Self {
        WinFs { dedupe_links, legacy: AtomicBool::new(false) }
    }
}

/// Fields shared by the two directory information layouts.
struct Raw<'a> {
    next: u32,
    attr: u32,
    tag: u32,
    mtime: i64,
    size: i64,
    alloc: i64,
    id: (u64, u64),
    name: &'a [u16],
}

unsafe fn raw_extd<'a>(p: *const u8) -> Raw<'a> {
    let i = &*(p as *const FILE_ID_EXTD_DIR_INFO);
    let id = i.FileId.Identifier;
    Raw {
        next: i.NextEntryOffset,
        attr: i.FileAttributes,
        tag: i.ReparsePointTag,
        mtime: i.LastWriteTime,
        size: i.EndOfFile,
        alloc: i.AllocationSize,
        id: (u64::from_le_bytes(id[0..8].try_into().unwrap()), u64::from_le_bytes(id[8..16].try_into().unwrap())),
        name: std::slice::from_raw_parts(i.FileName.as_ptr(), i.FileNameLength as usize / 2),
    }
}

unsafe fn raw_both<'a>(p: *const u8) -> Raw<'a> {
    let i = &*(p as *const FILE_ID_BOTH_DIR_INFO);
    Raw {
        next: i.NextEntryOffset,
        attr: i.FileAttributes,
        // For reparse points EaSize holds the reparse tag.
        tag: if i.FileAttributes & ATTR_REPARSE != 0 { i.EaSize } else { 0 },
        mtime: i.LastWriteTime,
        size: i.EndOfFile,
        alloc: i.AllocationSize,
        id: (i.FileId as u64, 0),
        name: std::slice::from_raw_parts(i.FileName.as_ptr(), i.FileNameLength as usize / 2),
    }
}

/// NUL-terminated wide path, `\\?\` prefixed.
pub type WidePath = Vec<u16>;

pub fn wide_path(path: &str) -> WidePath {
    let mut p = path.replace('/', "\\");
    if !p.starts_with("\\\\?\\") {
        if let Some(rest) = p.strip_prefix("\\\\") {
            p = format!("\\\\?\\UNC\\{rest}");
        } else {
            p = format!("\\\\?\\{p}");
        }
    }
    if p.ends_with('\\') && p.len() > 7 && !p.ends_with(":\\") {
        p.pop();
    }
    let mut v: Vec<u16> = p.encode_utf16().collect();
    v.push(0);
    v
}

thread_local! {
    static BUF: RefCell<Vec<u64>> = RefCell::new(vec![0u64; 64 * 1024 / 8]);
}

pub fn attr_flags(attr: u32, reparse_tag: u32) -> u32 {
    let mut f = 0;
    if attr & ATTR_DIRECTORY != 0 {
        f |= flags::DIR;
    }
    if attr & ATTR_HIDDEN != 0 {
        f |= flags::HIDDEN;
    }
    if attr & ATTR_SYSTEM != 0 {
        f |= flags::SYSTEM;
    }
    if attr & ATTR_READONLY != 0 {
        f |= flags::READONLY;
    }
    if attr & ATTR_COMPRESSED != 0 {
        f |= flags::COMPRESSED;
    }
    if attr & ATTR_SPARSE != 0 {
        f |= flags::SPARSE;
    }
    if attr & ATTR_ENCRYPTED != 0 {
        f |= flags::ENCRYPTED;
    }
    if attr & ATTR_OFFLINE != 0 {
        f |= flags::OFFLINE | flags::CLOUD;
    }
    if attr & (ATTR_RECALL_ON_DATA_ACCESS | ATTR_RECALL_ON_OPEN) != 0 {
        f |= flags::CLOUD;
    }
    if attr & ATTR_PINNED != 0 {
        f |= flags::PINNED;
    }
    if attr & ATTR_REPARSE != 0 {
        f |= flags::REPARSE;
        f |= crate::ntfs::reparse_flags(reparse_tag);
    }
    f
}

impl Backend for WinFs {
    type Dir = WidePath;

    fn read_dir(&self, dir: &WidePath, entries: &mut Vec<Entry>, names: &mut Vec<u8>) -> bool {
        let h = unsafe {
            CreateFileW(
                dir.as_ptr(),
                FILE_LIST_DIRECTORY | 0x0010_0000, /* SYNCHRONIZE */
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return false;
        }
        BUF.with(|b| {
            let mut buf = b.borrow_mut();
            let bytes = buf.len() * 8;
            let mut first = true;
            loop {
                let legacy = self.legacy.load(Ordering::Relaxed);
                let class = if legacy { FileIdBothDirectoryInfo } else { FileIdExtdDirectoryInfo };
                let ok = unsafe { GetFileInformationByHandleEx(h, class, buf.as_mut_ptr() as *mut _, bytes as u32) };
                if ok == 0 {
                    let err = unsafe { GetLastError() };
                    // ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, ERROR_INVALID_PARAMETER, ERROR_INVALID_LEVEL
                    if first && !legacy && err != ERROR_NO_MORE_FILES && matches!(err, 1 | 50 | 87 | 124) {
                        self.legacy.store(true, Ordering::Relaxed);
                        continue;
                    }
                    break;
                }
                first = false;
                let base = buf.as_ptr() as *const u8;
                let mut off = 0usize;
                loop {
                    let info = unsafe {
                        if legacy {
                            raw_both(base.add(off))
                        } else {
                            raw_extd(base.add(off))
                        }
                    };
                    let wname = info.name;
                    let nlen = wname.len();
                    let skip = (nlen == 1 && wname[0] == b'.' as u16) || (nlen == 2 && wname[0] == b'.' as u16 && wname[1] == b'.' as u16);
                    if !skip {
                        let mut e = Entry::default();
                        let name_off = names.len();
                        push_utf16(names, wname);
                        e.name_off = name_off as u32;
                        e.name_len = (names.len() - name_off).min(u16::MAX as usize) as u16;
                        e.flags = attr_flags(info.attr, info.tag);
                        e.mtime = filetime_to_minutes(info.mtime.max(0) as u64);
                        if e.flags & flags::DIR != 0 {
                            // Never follow junctions / symlinks / mount points; cloud folders hold their files.
                            e.descend = info.attr & ATTR_REPARSE == 0 || crate::ntfs::reparse_descends(info.tag);
                        } else {
                            e.size = info.size.max(0) as u64;
                            e.alloc = info.alloc.max(0) as u64;
                            if self.dedupe_links && e.size >= 4096 && (info.id.0 | info.id.1) != 0 {
                                // the whole file id: NTFS ids fit in 64 bits; 128-bit ids (ReFS) are hashed
                                e.key = if info.id.1 == 0 { info.id.0 } else { link_key_128(info.id.0, info.id.1) };
                            }
                        }
                        entries.push(e);
                    }
                    if info.next == 0 {
                        break;
                    }
                    off += info.next as usize;
                }
            }
        });
        unsafe { CloseHandle(h) };
        true
    }

    fn child(&self, parent: &WidePath, name: &[u8]) -> WidePath {
        let plen = parent.len() - 1;
        let mut v = Vec::with_capacity(plen + name.len() + 2);
        v.extend_from_slice(&parent[..plen]);
        if v.last() != Some(&(b'\\' as u16)) {
            v.push(b'\\' as u16);
        }
        let s = std::str::from_utf8(name).unwrap_or("?");
        v.extend(s.encode_utf16());
        v.push(0);
        v
    }
}

/// `path` itself, read from the file and not from its folder's listing (NTFS
/// updates directory entries lazily, and a disk file may be open again by
/// now), as a listing reports it. None when it cannot be opened.
pub fn stat_entry(path: &WidePath, dedupe_links: bool) -> Option<Entry> {
    let h = unsafe {
        CreateFileW(
            path.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return None;
    }
    fn info<T: Default>(h: windows_sys::Win32::Foundation::HANDLE, class: FILE_INFO_BY_HANDLE_CLASS) -> Option<T> {
        let mut v = T::default();
        let ok = unsafe { GetFileInformationByHandleEx(h, class, &mut v as *mut T as *mut _, std::mem::size_of::<T>() as u32) };
        (ok != 0).then_some(v)
    }
    let basic = info::<FILE_BASIC_INFO>(h, FileBasicInfo);
    let std_info = info::<FILE_STANDARD_INFO>(h, FileStandardInfo);
    let tag = info::<FILE_ATTRIBUTE_TAG_INFO>(h, FileAttributeTagInfo).map(|t| t.ReparseTag).unwrap_or(0);
    let id = info::<FILE_ID_INFO>(h, FileIdInfo).map(|i| {
        let b = i.FileId.Identifier;
        (u64::from_le_bytes(b[0..8].try_into().unwrap()), u64::from_le_bytes(b[8..16].try_into().unwrap()))
    });
    unsafe { CloseHandle(h) };
    let (basic, std_info) = (basic?, std_info?);
    let mut e = Entry { flags: attr_flags(basic.FileAttributes, tag), mtime: filetime_to_minutes(basic.LastWriteTime.max(0) as u64), ..Default::default() };
    if e.flags & flags::DIR != 0 {
        e.descend = basic.FileAttributes & ATTR_REPARSE == 0 || crate::ntfs::reparse_descends(tag);
    } else {
        e.size = std_info.EndOfFile.max(0) as u64;
        e.alloc = std_info.AllocationSize.max(0) as u64;
        if let Some((lo, hi)) = id.filter(|&(lo, hi)| dedupe_links && e.size >= 4096 && (lo | hi) != 0) {
            e.key = if hi == 0 { lo } else { link_key_128(lo, hi) };
        }
    }
    Some(e)
}

/// Appends UTF-16 as UTF-8 with an ASCII fast path.
pub fn push_utf16(out: &mut Vec<u8>, w: &[u16]) {
    if w.iter().all(|&c| c < 0x80) {
        out.extend(w.iter().map(|&c| c as u8));
    } else {
        for ch in char::decode_utf16(w.iter().copied()) {
            let ch = ch.unwrap_or('\u{FFFD}');
            let mut b = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut b).as_bytes());
        }
    }
}

/// A non-zero 64-bit key for a 128-bit file id.
fn link_key_128(lo: u64, hi: u64) -> u64 {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&lo.to_le_bytes());
    b[8..].copy_from_slice(&hi.to_le_bytes());
    xxhash_rust::xxh3::xxh3_64(&b).max(1)
}
