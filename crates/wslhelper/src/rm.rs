//! `rm-stream`: deletes paths inside the distro for the app, one request at a
//! time. Nothing is reached through a link or into another mount, the folders
//! above a request included: every folder is opened relative to the one above
//! it (`openat2` with RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV, or one name at a
//! time with O_NOFOLLOW and the mount table on kernels without it), and
//! everything is deleted relative to its open folder.

use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::io::{self, BufRead, Write};
use std::time::{Duration, Instant};

/// Never deleted, however asked.
const PROTECTED: &[&str] = &[
    "/", "/bin", "/boot", "/dev", "/etc", "/home", "/lib", "/lib32", "/lib64", "/libx32", "/mnt", "/opt", "/proc", "/root", "/run", "/sbin", "/snap", "/srv", "/sys", "/tmp",
    "/usr", "/var", "/var/lib", "/var/log", "/usr/lib", "/usr/bin",
];

/// What is listed of what a partly deleted folder kept, at most.
const KEEP_LIST: usize = 200;

pub fn run() -> i32 {
    match Session::new(b"/", io::stdout().lock(), Duration::from_secs(5)) {
        Ok(mut s) => {
            s.serve(&mut io::stdin().lock());
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// The first line of `rm-stream`: the app hands over no path before it.
pub fn hello() -> serde_json::Value {
    serde_json::json!({"hello": "rm-stream", "version": env!("CARGO_PKG_VERSION")})
}

/// "/path", or "@<unix secs>@/path" to delete only if nothing in it changed
/// after that time. None for anything else.
pub fn parse_entry(entry: &str) -> Option<(Option<i64>, String)> {
    match entry.strip_prefix('@') {
        Some(rest) => {
            let (t, p) = rest.split_once('@')?;
            Some((Some(t.parse().ok()?), p.to_string()))
        }
        None => Some((None, entry.to_string())),
    }
}

/// The names of an absolute path; None for anything with an empty, "." or
/// ".." part (`/usr/.`, `//usr`, `/x/../usr`), which could name another place.
fn components(path: &str) -> Option<Vec<&str>> {
    let comps: Vec<&str> = path.strip_prefix('/')?.split('/').collect();
    (!comps.iter().any(|c| c.is_empty() || *c == "." || *c == "..")).then_some(comps)
}

/// One `rm-stream` conversation.
pub struct Session<W: Write> {
    out: W,
    /// A line goes out at least this often while one path takes long.
    every: Duration,
    last: Instant,
    root: Fd,
    root_path: Vec<u8>,
    dev: u64,
    /// `openat2` works here (Linux 5.6+).
    openat2: bool,
    /// Mount points, for kernels without `openat2`.
    mounts: HashSet<Vec<u8>>,
}

/// What became of a folder deleted in part.
#[derive(Default)]
struct Left {
    freed: u64,
    /// Paths (relative to the folder) that could not be deleted.
    kept: Vec<String>,
    /// Folders whose contents were not looked at (left as they are).
    untouched: Vec<String>,
    /// More than listed.
    more: bool,
    first: Option<String>,
}

impl Left {
    fn add(&mut self, rel: &[u8], e: String, untouched: bool) {
        self.first.get_or_insert(e);
        if self.kept.len() + self.untouched.len() >= KEEP_LIST {
            self.more = true;
            return;
        }
        let r = String::from_utf8_lossy(rel).into_owned();
        if untouched {
            self.untouched.push(r);
        } else {
            self.kept.push(r);
        }
    }
}

impl<W: Write> Session<W> {
    /// Deletes under `root_path` (the distro's "/"; a test folder in tests).
    pub fn new(root_path: &[u8], out: W, every: Duration) -> io::Result<Self> {
        let root = Fd::open(&CString::new(root_path).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?)?;
        let dev = fstat(root.0)?.st_dev;
        let openat2 = match openat2(root.0, c".", OPEN_DIR, RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV) {
            Ok(_) => true,
            Err(e) => !matches!(e.raw_os_error(), Some(libc::ENOSYS) | Some(libc::EPERM)),
        };
        let mounts = if openat2 { HashSet::new() } else { mount_points() };
        Ok(Session { out, every, last: Instant::now(), root, root_path: root_path.strip_suffix(b"/").unwrap_or(root_path).to_vec(), dev, openat2, mounts })
    }

    fn line(&mut self, v: serde_json::Value) {
        let _ = writeln!(self.out, "{v}");
        let _ = self.out.flush();
        self.last = Instant::now();
    }

    /// Tells the app it is still at work, now and then.
    fn alive(&mut self) {
        if self.last.elapsed() >= self.every {
            self.line(serde_json::json!({"alive": true}));
        }
    }

    /// Deletes the paths as they come in (the app hands over a few at a time
    /// and stops handing them over when the user cancels), one answer line
    /// each, for every request. Only a complete request (ending in NUL) is
    /// acted on: one cut short could name a folder above the one meant.
    pub fn serve(&mut self, input: &mut impl BufRead) {
        self.line(hello());
        let mut raw = Vec::new();
        loop {
            raw.clear();
            if input.read_until(0, &mut raw).unwrap_or(0) == 0 {
                break;
            }
            let complete = raw.last() == Some(&0);
            if complete {
                raw.pop();
            }
            let entry = String::from_utf8_lossy(&raw).into_owned();
            let answer = if !complete || raw.is_empty() {
                let why = if complete { "refused: empty request" } else { "refused: incomplete request" };
                serde_json::json!({"path": entry, "error": why})
            } else {
                match parse_entry(&entry) {
                    Some((since, path)) => self.request(&path, since),
                    None => serde_json::json!({"path": entry, "error": "refused: malformed request"}),
                }
            };
            self.line(answer);
        }
    }

    fn request(&mut self, path: &str, since: Option<i64>) -> serde_json::Value {
        let err = |e: &str| serde_json::json!({"path": path, "error": e});
        let Some(comps) = components(path) else { return err("refused: malformed request") };
        // the path cannot lead anywhere else (no links or mounts are passed below), so this is where it is
        if PROTECTED.contains(&path) || comps.len() < 2 {
            return err("refused: protected path");
        }
        let (name, dirs) = comps.split_last().unwrap();
        let parent = match self.open_path(dirs) {
            Ok(fd) => fd,
            Err(e) => return err(&why(&e, "a folder on the way")),
        };
        let Ok(cname) = CString::new(*name) else { return err("refused: malformed request") };
        let st = match stat_at(parent.0, &cname) {
            Ok(st) => st,
            Err(e) => return err(&e.to_string()),
        };
        if st.st_dev != self.dev {
            return err("refused: not on the distro's own disk");
        }
        let abs = [self.root_path.as_slice(), path.as_bytes()].concat();
        let dir = if is_dir(&st) {
            match self.open_dir(parent.0, &cname, &abs) {
                Ok((d, s2)) if (s2.st_ino, s2.st_dev) == (st.st_ino, st.st_dev) => Some(d),
                Ok(_) => return err("refused: it changed while it was looked at"),
                Err(e) => return err(&why(&e, "it")),
            }
        } else {
            None
        };
        if let Some(t) = since {
            let changed = match &dir {
                _ if st.st_mtime > t => Ok(true),
                Some(d) => self.changed_after(d, &abs, t, &mut 200_000),
                None => Ok(false),
            };
            match changed {
                Ok(false) => {}
                Ok(true) => return err("changed since the scan, so it is no longer old; kept"),
                Err(why) => return err(&format!("{why}; kept")),
            }
        }
        match dir {
            None => match unlink_at(parent.0, &cname, false) {
                Ok(()) => serde_json::json!({"path": path, "freed": if st.st_nlink <= 1 { st.st_blocks as u64 * 512 } else { 0 }}),
                Err(e) => err(&e.to_string()),
            },
            Some(d) => {
                let left = self.remove_dir(parent.0, &cname, d, &abs, &st);
                match left.first {
                    None => serde_json::json!({"path": path, "freed": left.freed}),
                    Some(e) => serde_json::json!({"path": path, "freed": left.freed, "error": e, "kept": left.kept, "untouched": left.untouched, "more": left.more}),
                }
            }
        }
    }

    /// Opens the folder at `dirs` below the root without passing a link or a mount.
    fn open_path(&mut self, dirs: &[&str]) -> io::Result<Fd> {
        if self.openat2 {
            let rel = CString::new(if dirs.is_empty() { ".".to_string() } else { dirs.join("/") }).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            return openat2(self.root.0, &rel, OPEN_DIR, RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV);
        }
        let mut fd = Fd(unsafe { libc::dup(self.root.0) });
        if fd.0 < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut abs = self.root_path.clone();
        for d in dirs {
            abs.extend_from_slice(b"/");
            abs.extend_from_slice(d.as_bytes());
            let name = CString::new(*d).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            fd = self.open_one(fd.0, &name, &abs)?;
        }
        Ok(fd)
    }

    /// Opens the folder `name` in the open folder `at` (at `abs`), never through a link or into a mount.
    fn open_one(&self, at: i32, name: &CStr, abs: &[u8]) -> io::Result<Fd> {
        if self.openat2 {
            return openat2(at, name, OPEN_DIR, RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV);
        }
        let fd = Fd(unsafe { libc::openat(at, name.as_ptr(), OPEN_DIR as i32) });
        if fd.0 < 0 {
            return Err(io::Error::last_os_error());
        }
        if fstat(fd.0)?.st_dev != self.dev || self.mounts.contains(abs) {
            return Err(io::Error::from_raw_os_error(libc::EXDEV));
        }
        Ok(fd)
    }

    fn open_dir(&self, at: i32, name: &CStr, abs: &[u8]) -> io::Result<(Dir, libc::stat)> {
        let fd = self.open_one(at, name, abs)?;
        let st = fstat(fd.0)?;
        Ok((Dir::from(fd)?, st))
    }

    /// Whether anything in the folder `top` (on this disk) was modified after
    /// `t`. Err when that cannot be told for sure: more entries than
    /// `budget`, or a folder that cannot be listed. Mounts inside are not
    /// looked into (they are never deleted either). One open folder per
    /// level, no recursion.
    fn changed_after(&mut self, top: &Dir, abs: &[u8], t: i64, budget: &mut usize) -> Result<bool, &'static str> {
        let unreadable = "a folder inside cannot be read to check its age again";
        let mut stack = vec![Frame { dir: None, at: top.fd(), names: top.names(), next: 0, rel: Vec::new(), name: CString::default() }];
        while let Some(f) = stack.last_mut() {
            let Some(n) = f.names.get(f.next).cloned() else {
                stack.pop();
                continue;
            };
            f.next += 1;
            let (at, rel) = (f.at, [f.rel.as_slice(), b"/", n.to_bytes()].concat());
            self.alive();
            let Ok(st) = stat_at(at, &n) else { continue };
            if st.st_dev != self.dev {
                continue;
            }
            if st.st_mtime > t {
                return Ok(true);
            }
            if *budget == 0 {
                return Err("too many files to check their age again");
            }
            *budget -= 1;
            if is_dir(&st) {
                match self.open_dir(at, &n, &[abs, rel.as_slice()].concat()) {
                    Ok((d, _)) => stack.push(Frame { at: d.fd(), names: d.names(), dir: Some(d), next: 0, rel, name: n }),
                    Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {}
                    Err(_) => return Err(unreadable),
                }
            }
        }
        Ok(false)
    }

    /// Deletes the open folder `top` (the entry `name` in the folder `parent`)
    /// and everything in it on this disk, relative to each open folder; names
    /// are raw bytes, so names that are not valid UTF-8 go too. A link inside
    /// goes as a link; a mount inside is left alone, as is a folder that is no
    /// longer the one listed. One open folder per level, no recursion.
    fn remove_dir(&mut self, parent: i32, name: &CStr, top: Dir, abs: &[u8], st: &libc::stat) -> Left {
        let mut left = Left::default();
        let names = top.names();
        let mut stack = vec![Frame { at: top.fd(), dir: Some(top), names, next: 0, rel: Vec::new(), name: name.to_owned() }];
        let mut blocks = vec![st.st_blocks as u64];
        while let Some(f) = stack.last_mut() {
            let Some(n) = f.names.get(f.next).cloned() else {
                // emptied: closed, then removed from the folder above
                let f = stack.pop().unwrap();
                let b = blocks.pop().unwrap_or(0);
                let at = stack.last().map_or(parent, |p| p.at);
                drop(f.dir);
                match unlink_at(at, &f.name, true) {
                    Ok(()) => left.freed += b * 512,
                    Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {}
                    Err(e) => left.add(trim(&f.rel), e.to_string(), false),
                }
                continue;
            };
            f.next += 1;
            let (at, rel) = (f.at, [f.rel.as_slice(), b"/", n.to_bytes()].concat());
            self.alive();
            let st = match stat_at(at, &n) {
                Ok(st) => st,
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => continue,
                Err(e) => {
                    left.add(trim(&rel), e.to_string(), true);
                    continue;
                }
            };
            if st.st_dev != self.dev {
                left.add(trim(&rel), "another disk is mounted here; left alone".into(), true);
                continue;
            }
            if is_dir(&st) {
                match self.open_dir(at, &n, &[abs, rel.as_slice()].concat()) {
                    Ok((d, s2)) if (s2.st_ino, s2.st_dev) == (st.st_ino, st.st_dev) => {
                        stack.push(Frame { at: d.fd(), names: d.names(), dir: Some(d), next: 0, rel, name: n });
                        blocks.push(st.st_blocks as u64);
                    }
                    Ok(_) => left.add(trim(&rel), "it changed while it was being deleted; left alone".into(), true),
                    Err(e) if e.raw_os_error() == Some(libc::EXDEV) => left.add(trim(&rel), "a mounted folder; left alone".into(), true),
                    Err(e) => left.add(trim(&rel), e.to_string(), true),
                }
            } else {
                match unlink_at(at, &n, false) {
                    Ok(()) if st.st_nlink <= 1 => left.freed += st.st_blocks as u64 * 512,
                    Ok(()) => {}
                    Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {}
                    Err(e) => left.add(trim(&rel), e.to_string(), false),
                }
            }
        }
        left
    }
}

/// A relative path without its leading slash.
fn trim(rel: &[u8]) -> &[u8] {
    rel.strip_prefix(b"/").unwrap_or(rel)
}

/// A folder being walked: its open handle (none for one owned elsewhere),
/// its names, the next one to look at, and where it is.
struct Frame {
    dir: Option<Dir>,
    at: i32,
    names: Vec<CString>,
    next: usize,
    /// Path relative to the request ("" for the request itself, else "/a/b").
    rel: Vec<u8>,
    /// Its name in the folder above.
    name: CString,
}

/// Opens a folder for reading, never through a link.
const OPEN_DIR: u64 = (libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) as u64;
const RESOLVE_NO_XDEV: u64 = 0x01;
const RESOLVE_NO_SYMLINKS: u64 = 0x04;

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

fn openat2(at: i32, path: &CStr, flags: u64, resolve: u64) -> io::Result<Fd> {
    let how = OpenHow { flags, mode: 0, resolve };
    let fd = unsafe { libc::syscall(libc::SYS_openat2, at, path.as_ptr(), &how as *const OpenHow, std::mem::size_of::<OpenHow>()) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Fd(fd as i32))
}

/// A plain message for why a folder could not be opened.
fn why(e: &io::Error, what: &str) -> String {
    match e.raw_os_error() {
        // O_NOFOLLOW with O_DIRECTORY answers a link with ENOTDIR
        Some(libc::ELOOP) | Some(libc::ENOTDIR) => format!("refused: {what} is a link, not a folder"),
        Some(libc::EXDEV) => format!("refused: {what} is another mount"),
        _ => e.to_string(),
    }
}

fn is_dir(st: &libc::stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFDIR
}

/// Mount points from /proc/self/mountinfo (the fifth field, octal escapes undone).
fn mount_points() -> HashSet<Vec<u8>> {
    let text = std::fs::read("/proc/self/mountinfo").unwrap_or_default();
    let unescape = |f: &[u8]| {
        let mut out = Vec::with_capacity(f.len());
        let mut i = 0;
        while i < f.len() {
            if f[i] == b'\\' && i + 3 < f.len() && f[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
                out.push((f[i + 1] - b'0') * 64 + (f[i + 2] - b'0') * 8 + (f[i + 3] - b'0'));
                i += 4;
            } else {
                out.push(f[i]);
                i += 1;
            }
        }
        out
    };
    text.split(|&b| b == b'\n').filter_map(|l| l.split(|&b| b == b' ').nth(4)).map(unescape).collect()
}

/// An open file descriptor, closed on drop.
struct Fd(i32);

impl Fd {
    /// Opens a folder by path (the root the requests are below).
    fn open(p: &CStr) -> io::Result<Fd> {
        let fd = unsafe { libc::open(p.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Fd(fd))
    }
}

impl Drop for Fd {
    fn drop(&mut self) {
        if self.0 >= 0 {
            unsafe { libc::close(self.0) };
        }
    }
}

/// An open folder being read, closed on drop.
struct Dir(*mut libc::DIR);

impl Dir {
    fn from(mut fd: Fd) -> io::Result<Dir> {
        let d = unsafe { libc::fdopendir(fd.0) };
        if d.is_null() {
            return Err(io::Error::last_os_error());
        }
        // the stream owns the descriptor now
        fd.0 = -1;
        Ok(Dir(d))
    }
    fn fd(&self) -> i32 {
        unsafe { libc::dirfd(self.0) }
    }
    /// The names in the folder (all of them, from the start), read before
    /// anything in it is deleted.
    fn names(&self) -> Vec<CString> {
        unsafe { libc::rewinddir(self.0) };
        let mut out = Vec::new();
        loop {
            let e = unsafe { libc::readdir(self.0) };
            if e.is_null() {
                return out;
            }
            let n = unsafe { CStr::from_ptr((*e).d_name.as_ptr()) };
            if n.to_bytes() != b"." && n.to_bytes() != b".." {
                out.push(n.to_owned());
            }
        }
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        unsafe { libc::closedir(self.0) };
    }
}

fn fstat(fd: i32) -> io::Result<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(st)
}

fn stat_at(at: i32, name: &CStr) -> io::Result<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(at, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(st)
}

fn unlink_at(at: i32, name: &CStr, dir: bool) -> io::Result<()> {
    if unsafe { libc::unlinkat(at, name.as_ptr(), if dir { libc::AT_REMOVEDIR } else { 0 }) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// A folder to delete in, the root of the requests.
    fn base(tag: &str) -> PathBuf {
        let b = std::env::temp_dir().join(format!("strata-rm-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&b);
        std::fs::create_dir_all(&b).unwrap();
        b
    }

    /// The answer lines for `requests` (each sent complete), with `fallback` for kernels without openat2.
    fn ask(root: &Path, requests: &[&str], every: Duration, fallback: bool) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        {
            let mut s = Session::new(root.as_os_str().as_encoded_bytes(), &mut out, every).unwrap();
            if fallback {
                s.openat2 = false;
                s.mounts = mount_points();
            }
            let input: Vec<u8> = requests.iter().flat_map(|r| r.bytes().chain([0])).collect();
            s.serve(&mut io::Cursor::new(input));
        }
        String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    fn answers(lines: &[serde_json::Value]) -> Vec<serde_json::Value> {
        lines.iter().filter(|l| l.get("hello").is_none() && l.get("alive").is_none()).cloned().collect()
    }

    #[test]
    fn requests_parse_strictly() {
        assert_eq!(parse_entry("/tmp/a@b"), Some((None, "/tmp/a@b".into())));
        assert_eq!(parse_entry("@1700000000@/tmp/a@b"), Some((Some(1_700_000_000), "/tmp/a@b".into())));
        assert_eq!(parse_entry("@12x@/tmp/a"), None);
        assert_eq!(parse_entry("@/tmp/a"), None);
        assert_eq!(components("/home/u/.cache"), Some(vec!["home", "u", ".cache"]));
        for bad in ["/usr/.", "/./usr", "//usr", "/x/../usr", "/x/", "x/y", "/", ""] {
            assert_eq!(components(bad), None, "{bad}");
        }
    }

    #[test]
    fn every_request_is_answered_and_only_complete_ones_act() {
        let b = base("req");
        std::fs::create_dir_all(b.join("t/dir/sub")).unwrap();
        std::fs::write(b.join("t/dir/sub/a.bin"), vec![1u8; 8192]).unwrap();
        std::fs::write(b.join("t/b.bin"), vec![2u8; 4096]).unwrap();
        let mut out = Vec::new();
        {
            let mut s = Session::new(b.as_os_str().as_encoded_bytes(), &mut out, Duration::from_secs(5)).unwrap();
            // the last request is cut short (no NUL): it names b.bin but must not delete it
            let input = "/t/dir\0relative\0\0/t/./dir\0/usr\0/t/b.bin".as_bytes().to_vec();
            s.serve(&mut io::Cursor::new(input));
        }
        let lines: Vec<serde_json::Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines[0], hello());
        let a = answers(&lines);
        assert_eq!(a.len(), 6, "{a:?}");
        assert_eq!(a[0]["path"], "/t/dir");
        assert!(a[0]["freed"].as_u64().unwrap() >= 8192 && a[0].get("error").is_none());
        assert_eq!(a[1]["error"], "refused: malformed request");
        // an empty request is answered too, so the app's count of answers stays right
        assert_eq!((a[2]["path"].as_str(), a[2]["error"].as_str()), (Some(""), Some("refused: empty request")));
        assert_eq!(a[3]["error"], "refused: malformed request");
        assert_eq!(a[4]["error"], "refused: protected path");
        assert_eq!((a[5]["path"].as_str(), a[5]["error"].as_str()), (Some("/t/b.bin"), Some("refused: incomplete request")));
        assert!(!b.join("t/dir").exists() && b.join("t/b.bin").exists());
        let _ = std::fs::remove_dir_all(&b);
    }

    /// A folder on the way swapped for a link (`~/.cache` → `/`) never leads
    /// the delete elsewhere; links inside go as links; deep trees are fine.
    #[test]
    fn links_are_never_followed() {
        for fallback in [false, true] {
            let b = base(if fallback { "links-old" } else { "links" });
            std::fs::create_dir_all(b.join("outside/usr")).unwrap();
            std::fs::write(b.join("outside/usr/precious"), b"keep").unwrap();
            std::fs::create_dir_all(b.join("home/u")).unwrap();
            std::os::unix::fs::symlink(b.join("outside"), b.join("home/u/.cache")).unwrap();
            let mut deep = b.join("home/u/proj/deep");
            for _ in 0..300 {
                deep.push("a");
            }
            std::fs::create_dir_all(&deep).unwrap();
            std::fs::write(deep.join("f.bin"), vec![1u8; 4096]).unwrap();
            std::os::unix::fs::symlink(b.join("outside"), b.join("home/u/proj/link")).unwrap();
            std::os::unix::fs::symlink(b.join("outside/usr/precious"), b.join("home/u/proj/file-link")).unwrap();
            let a = answers(&ask(&b, &["/home/u/.cache/usr", "/home/u/proj", "/home/u/.cache"], Duration::from_secs(5), fallback));
            assert_eq!(a[0]["error"], "refused: a folder on the way is a link, not a folder", "{a:?}");
            assert!(a[1].get("error").is_none() && a[1]["freed"].as_u64().unwrap() >= 4096, "{a:?}");
            // the link itself, given as the path, goes as a link
            assert!(a[2].get("error").is_none(), "{a:?}");
            assert!(b.join("outside/usr/precious").exists(), "fallback: {fallback}");
            assert!(!b.join("home/u/proj").exists() && std::fs::symlink_metadata(b.join("home/u/.cache")).is_err());
            let _ = std::fs::remove_dir_all(&b);
        }
    }

    /// A folder or file mounted inside what is deleted (a bind mount from the
    /// same disk included) is left alone, and the answer says what stayed.
    #[test]
    fn mounts_inside_are_left_alone() {
        for fallback in [false, true] {
            let b = base(if fallback { "mnt-old" } else { "mnt" });
            std::fs::create_dir_all(b.join("src/inner")).unwrap();
            std::fs::write(b.join("src/inner/precious"), b"keep").unwrap();
            std::fs::write(b.join("src-file"), b"keep").unwrap();
            std::fs::create_dir_all(b.join("x/t/bm")).unwrap();
            std::fs::create_dir_all(b.join("x/t/plain")).unwrap();
            std::fs::write(b.join("x/t/plain/f"), vec![1u8; 4096]).unwrap();
            std::fs::write(b.join("x/t/fm"), b"").unwrap();
            let c = |p: PathBuf| CString::new(p.as_os_str().as_encoded_bytes()).unwrap();
            let bind = |src: PathBuf, dst: PathBuf| unsafe { libc::mount(c(src).as_ptr(), c(dst).as_ptr(), std::ptr::null(), libc::MS_BIND, std::ptr::null()) } == 0;
            if !bind(b.join("src"), b.join("x/t/bm")) {
                eprintln!("bind mounts need root; skipped");
                let _ = std::fs::remove_dir_all(&b);
                return;
            }
            let file_bound = bind(b.join("src-file"), b.join("x/t/fm"));
            let a = answers(&ask(&b, &["/x/t"], Duration::from_secs(5), fallback));
            for m in ["x/t/fm", "x/t/bm"] {
                unsafe { libc::umount2(c(b.join(m)).as_ptr(), libc::MNT_DETACH) };
            }
            assert!(b.join("src/inner/precious").exists() && b.join("src-file").exists(), "fallback: {fallback}");
            assert!(!b.join("x/t/plain").exists());
            assert!(a[0]["error"].is_string() && a[0]["freed"].as_u64().unwrap() >= 4096, "{a:?}");
            assert_eq!(a[0]["untouched"], serde_json::json!(["bm"]), "{a:?}");
            let kept = a[0]["kept"].as_array().unwrap();
            assert!(kept.contains(&serde_json::json!("")), "{a:?}");
            if file_bound {
                assert!(kept.contains(&serde_json::json!("fm")), "{a:?}");
            }
            let _ = std::fs::remove_dir_all(&b);
        }
    }

    /// Long deletes send keep-alive lines, which are not answers.
    #[test]
    fn long_work_says_it_is_alive() {
        let b = base("alive");
        std::fs::create_dir_all(b.join("x/t")).unwrap();
        for i in 0..5 {
            std::fs::write(b.join(format!("x/t/f{i}")), b"x").unwrap();
        }
        let lines = ask(&b, &["/x/t"], Duration::ZERO, false);
        assert!(lines.iter().filter(|l| l.get("alive").is_some()).count() >= 5, "{lines:?}");
        assert_eq!(answers(&lines).len(), 1);
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn age_check_sees_changes_deep_inside() {
        let b = base("age");
        let deep = b.join("x/cache/a/b");
        std::fs::create_dir_all(&deep).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 86400);
        let set_old = |p: &Path| std::fs::File::open(p).unwrap().set_modified(old).unwrap();
        std::fs::write(deep.join("old.bin"), b"x").unwrap();
        set_old(&deep.join("old.bin"));
        // written after the scan, three levels down: the folder top looks old
        std::fs::write(deep.join("new.bin"), b"x").unwrap();
        for d in ["x/cache/a/b", "x/cache/a", "x/cache"] {
            set_old(&b.join(d));
        }
        let cutoff = strata_core::fmt::now_secs() - 7 * 86400;
        let a = answers(&ask(&b, &[&format!("@{cutoff}@/x/cache")], Duration::from_secs(5), false));
        assert_eq!(a[0]["error"], "changed since the scan, so it is no longer old; kept");
        assert!(deep.join("old.bin").exists());
        std::fs::remove_file(deep.join("new.bin")).unwrap();
        for d in ["x/cache/a/b", "x/cache/a", "x/cache"] {
            set_old(&b.join(d));
        }
        let a = answers(&ask(&b, &[&format!("@{cutoff}@/x/cache")], Duration::from_secs(5), false));
        assert!(a[0].get("error").is_none(), "{a:?}");
        assert!(!b.join("x/cache").exists());
        let _ = std::fs::remove_dir_all(&b);
    }
}
