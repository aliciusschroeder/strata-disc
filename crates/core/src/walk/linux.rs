//! getdents64 + fstatat backend (used by the WSL helper and Linux builds).

use super::{restat_inside, single, walk, Backend, Entry, Progress};
use crate::tree::{flags, unix_to_minutes, TreeBuilder, NONE};
use std::cell::RefCell;

pub struct LinuxFs {
    /// Device of the filesystem being scanned; other devices are mount points.
    pub root_dev: u64,
    pub one_fs: bool,
}

impl LinuxFs {
    pub fn for_path(path: &str) -> std::io::Result<Self> {
        let c = std::ffi::CString::new(path).unwrap();
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::lstat(c.as_ptr(), &mut st) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(LinuxFs { root_dev: st.st_dev as u64, one_fs: true })
    }
}

/// NUL-terminated absolute path.
pub type DirPath = Vec<u8>;

pub fn dir_path(path: &str) -> DirPath {
    let mut v = path.as_bytes().to_vec();
    v.push(0);
    v
}

/// Kind, sizes and link identity of one entry from its `lstat`; `mount` when it
/// is a folder on another filesystem (not descended).
#[allow(clippy::unnecessary_cast)] // `st_ino` is not 64-bit on every target
fn entry_of(st: &libc::stat, mount: bool) -> Entry {
    let mut e = Entry::default();
    let fmt = st.st_mode & libc::S_IFMT;
    e.mtime = unix_to_minutes(st.st_mtime);
    if fmt == libc::S_IFDIR {
        e.flags |= flags::DIR;
        if mount {
            e.flags |= flags::MOUNT;
        } else {
            e.descend = true;
            e.alloc = st.st_blocks as u64 * 512;
        }
    } else {
        if fmt == libc::S_IFLNK {
            e.flags |= flags::SYMLINK;
        }
        e.size = st.st_size as u64;
        e.alloc = st.st_blocks as u64 * 512;
        if st.st_nlink > 1 && fmt == libc::S_IFREG {
            e.key = (st.st_ino as u64) | (1u64 << 63);
        }
    }
    e
}

/// `path` itself as a listing of its folder reports it (a file scanned again
/// on its own). None when it cannot be read.
pub fn stat_entry(path: &str) -> Option<Entry> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::lstat(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let mut e = entry_of(&st, false);
    if path.rsplit('/').next().is_some_and(|n| n.starts_with('.')) {
        e.flags |= flags::HIDDEN;
    }
    Some(e)
}

/// `paths` scanned again, in the shape `Tree::splice` takes: a root named ""
/// with one child per path, named by it (a folder walked, anything else read
/// on its own). A path that cannot be read is a child with ERROR, one that is
/// gone is left out. The files among `disks` inside a folder walked are read
/// on their own too (see `restat_inside`).
pub fn rescan(paths: &[String], disks: &[String], prog: &Progress, threads: usize) -> TreeBuilder {
    let mut b = TreeBuilder::new(false);
    let root = b.push(NONE, "", flags::DIR, 0, 0, 0);
    b.root = root;
    for p in paths {
        if prog.cancelled() {
            break;
        }
        match stat_entry(p) {
            Some(e) if e.descend => match LinuxFs::for_path(p) {
                Ok(be) => {
                    let mut sub = walk(&be, dir_path(p), p, false, prog, threads);
                    restat_inside(&mut sub, p, disks, stat_entry);
                    b.adopt(root, sub, p);
                }
                Err(_) => {
                    b.push(root, p, flags::DIR | flags::ERROR, 0, 0, 0);
                }
            },
            Some(e) => {
                prog.files.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                b.adopt(root, single(e, p, false), p);
            }
            None if std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {}
            None => {
                b.push(root, p, flags::ERROR, 0, 0, 0);
            }
        }
    }
    b
}

thread_local! {
    static DBUF: RefCell<Vec<u8>> = RefCell::new(vec![0u8; 64 * 1024]);
}

impl Backend for LinuxFs {
    type Dir = DirPath;

    fn read_dir(&self, dir: &DirPath, entries: &mut Vec<Entry>, names: &mut Vec<u8>) -> std::io::Result<()> {
        let fd = unsafe { libc::open(dir.as_ptr() as *const libc::c_char, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        DBUF.with(|b| {
            let mut buf = b.borrow_mut();
            loop {
                let n = unsafe { libc::syscall(libc::SYS_getdents64, fd, buf.as_mut_ptr(), buf.len()) };
                if n <= 0 {
                    break;
                }
                let n = n as usize;
                let mut off = 0usize;
                while off < n {
                    let reclen = u16::from_ne_bytes([buf[off + 16], buf[off + 17]]) as usize;
                    let dtype = buf[off + 18];
                    let name_start = off + 19;
                    let raw = &buf[name_start..off + reclen];
                    let nlen = memchr::memchr(0, raw).unwrap_or(raw.len());
                    let name = &raw[..nlen];
                    off += reclen;
                    if name == b"." || name == b".." {
                        continue;
                    }
                    let mut st: libc::stat = unsafe { std::mem::zeroed() };
                    let mut cname = [0u8; 256];
                    let l = name.len().min(255);
                    cname[..l].copy_from_slice(&name[..l]);
                    let rc = unsafe { libc::fstatat(fd, cname.as_ptr() as *const libc::c_char, &mut st, libc::AT_SYMLINK_NOFOLLOW) };
                    let mut e = if rc != 0 {
                        let mut e = Entry::default();
                        if dtype == libc::DT_DIR {
                            e.flags |= flags::DIR | flags::ERROR;
                        }
                        e
                    } else {
                        entry_of(&st, self.one_fs && st.st_dev as u64 != self.root_dev)
                    };
                    let name_off = names.len();
                    match std::str::from_utf8(name) {
                        Ok(s) => names.extend_from_slice(s.as_bytes()),
                        Err(_) => names.extend_from_slice(String::from_utf8_lossy(name).as_bytes()),
                    }
                    e.name_off = name_off as u32;
                    e.name_len = (names.len() - name_off).min(u16::MAX as usize) as u16;
                    if name.first() == Some(&b'.') {
                        e.flags |= flags::HIDDEN;
                    }
                    entries.push(e);
                }
            }
        });
        unsafe { libc::close(fd) };
        Ok(())
    }

    fn child(&self, parent: &DirPath, name: &[u8], _: &Entry) -> DirPath {
        let plen = parent.len() - 1; // without NUL
        let mut v = Vec::with_capacity(plen + name.len() + 2);
        v.extend_from_slice(&parent[..plen]);
        if plen == 0 || parent[plen - 1] != b'/' {
            v.push(b'/');
        }
        v.extend_from_slice(name);
        v.push(0);
        v
    }
}
