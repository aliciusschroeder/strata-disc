//! Static Linux helper streamed into WSL distros by the Strata app.
//!
//! Commands:
//!   scan [ROOT]   walk one filesystem, write the encoded tree to stdout,
//!                 progress lines ("P files dirs bytes") to stderr
//!   info          print environment info as JSON
//!   hash          read "p|f<TAB>path\0" requests from stdin, answer "path\thex\n"
//!   rm-stream     say hello (one JSON line), then read NUL-terminated absolute
//!                 paths as they come, delete each, answer one JSON line each

use std::ffi::{CStr, CString};
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Instant;
use strata_core::codec::{self, HelperInfo, MountInfo};
use strata_core::tree::TreeInfo;
use strata_core::walk::{self, linux::LinuxFs, Progress};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--self-delete") {
        if let Ok(exe) = std::fs::read_link("/proc/self/exe") {
            let _ = std::fs::remove_file(exe);
        }
    }
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("scan");
    let code = match cmd {
        "scan" => scan(args.get(2).filter(|a| !a.starts_with("--")).map(|s| s.as_str()).unwrap_or("/")),
        "info" => {
            let info = gather_info("/");
            println!("{}", serde_json::to_string(&info).unwrap());
            0
        }
        "hash" => hash(),
        // named apart from the old "rm" (which read all input before answering):
        // an app and a helper that disagree fail at once instead of waiting
        "rm-stream" => rm(),
        "version" => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            0
        }
        _ => {
            eprintln!("unknown command");
            2
        }
    };
    std::process::exit(code);
}

fn statvfs(path: &str) -> Option<(u64, u64, u64)> {
    let c = CString::new(path).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let fr = s.f_frsize as u64;
    Some((s.f_blocks as u64 * fr, s.f_bfree as u64 * fr, s.f_bavail as u64 * fr))
}

fn unescape_mount(s: &str) -> String {
    s.replace("\\040", " ").replace("\\011", "\t").replace("\\012", "\n").replace("\\134", "\\")
}

fn gather_info(root: &str) -> HelperInfo {
    let mut info = HelperInfo {
        distro: std::env::var("WSL_DISTRO_NAME").unwrap_or_default(),
        root_path: root.to_string(),
        helper_version: env!("CARGO_PKG_VERSION").to_string(),
        ..Default::default()
    };
    if let Ok(osr) = std::fs::read_to_string("/etc/os-release") {
        for line in osr.lines() {
            if let Some(v) = line.strip_prefix("PRETTY_NAME=") {
                info.os_name = v.trim_matches('"').to_string();
            }
        }
    }
    info.kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default().trim().to_string();
    if let Some((t, f, a)) = statvfs(root) {
        info.total_bytes = t;
        info.free_bytes = f;
        info.avail_bytes = a;
        info.used_bytes = t.saturating_sub(f);
    }
    if let Ok(mi) = std::fs::read_to_string("/proc/self/mountinfo") {
        for line in mi.lines() {
            // id parent major:minor root mountpoint opts ... - fstype source superopts
            let mut parts = line.split(" - ");
            let left: Vec<&str> = parts.next().unwrap_or("").split(' ').collect();
            let right: Vec<&str> = parts.next().unwrap_or("").split(' ').collect();
            if left.len() < 5 || right.len() < 2 {
                continue;
            }
            let mp = unescape_mount(left[4]);
            let fs = right[0].to_string();
            let src = right[1].to_string();
            if mp == root {
                info.fs_type = fs.clone();
                info.fs_source = src.clone();
                continue;
            }
            let block = src.starts_with("/dev/sd") || src.starts_with("/dev/vd") || src.starts_with("/dev/nvme") || src.starts_with("/dev/mapper");
            if block && matches!(fs.as_str(), "ext4" | "ext3" | "xfs" | "btrfs" | "f2fs") && left[3] == "/" {
                let (t, f, _) = statvfs(&mp).unwrap_or((0, 0, 0));
                if !info.mounts.iter().any(|m: &MountInfo| m.source == src) {
                    info.mounts.push(MountInfo { path: mp, fs, source: src, total: t, free: f });
                }
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir("/home") {
        for e in rd.flatten() {
            info.homes.push(format!("/home/{}", e.file_name().to_string_lossy()));
        }
    }
    info.homes.push("/root".into());
    info.has_docker = std::path::Path::new("/var/lib/docker").exists();
    info.has_systemd = std::path::Path::new("/run/systemd/system").exists();
    info.fstrim_timer = std::path::Path::new("/etc/systemd/system/timers.target.wants/fstrim.timer").exists();
    info
}

fn scan(root: &str) -> i32 {
    let t0 = Instant::now();
    let be = match LinuxFs::for_path(root) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("E cannot stat {root}: {e}");
            return 1;
        }
    };
    // Raise the open-files limit; the walker keeps one directory open per task.
    unsafe {
        let mut rl: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) == 0 {
            rl.rlim_cur = rl.rlim_max;
            libc::setrlimit(libc::RLIMIT_NOFILE, &rl);
        }
    }
    let prog = Progress::default();
    let threads = walk::default_threads().max(8);
    let done = std::sync::atomic::AtomicBool::new(false);
    let builder = std::thread::scope(|s| {
        s.spawn(|| {
            let mut last = Instant::now();
            while !done.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(20));
                if last.elapsed().as_millis() >= 100 {
                    last = Instant::now();
                    let mut e = io::stderr().lock();
                    let _ = writeln!(e, "P {} {} {}", prog.files.load(Ordering::Relaxed), prog.dirs.load(Ordering::Relaxed), prog.bytes.load(Ordering::Relaxed));
                }
            }
        });
        let b = walk::walk(&be, walk::linux::dir_path(root), "/", false, &prog, threads);
        done.store(true, Ordering::Relaxed);
        b
    });
    let mut info = gather_info(root);
    let tree = builder.finalize(TreeInfo { label: "/".into(), root_path: "/".into(), linux: true, ..Default::default() });
    info.scan_ms = t0.elapsed().as_millis() as u64;
    info.files = prog.files.load(Ordering::Relaxed);
    info.dirs = prog.dirs.load(Ordering::Relaxed);
    info.errors = prog.errors.load(Ordering::Relaxed);
    info.nodes = tree.nodes.len() as u64;
    let stdout = io::stdout();
    let mut out = io::BufWriter::with_capacity(1 << 20, stdout.lock());
    if let Err(e) = codec::encode(&tree, &info, &mut out) {
        eprintln!("E encode: {e}");
        return 1;
    }
    let _ = out.flush();
    eprintln!("D {} ms, {} nodes", t0.elapsed().as_millis(), tree.nodes.len());
    0
}

fn hash() -> i32 {
    let stdin = io::stdin();
    let mut rd = stdin.lock();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut req = Vec::new();
    loop {
        req.clear();
        match rd.read_until(0, &mut req) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        if req.last() == Some(&0) {
            req.pop();
        }
        let s = String::from_utf8_lossy(&req).into_owned();
        let Some((mode, path)) = s.split_once('\t') else { continue };
        let p = std::path::Path::new(path);
        let res = match mode {
            "f" => strata_core::hash::full(p).map(|h| strata_core::hash::hex(&h)),
            _ => strata_core::hash::partial(p).map(|h| format!("{h:032x}")),
        };
        let _ = match res {
            Ok(h) => writeln!(out, "{path}\t{h}"),
            Err(e) => writeln!(out, "{path}\t!{e}"),
        };
        let _ = out.flush();
    }
    0
}

const PROTECTED: &[&str] = &[
    "/", "/bin", "/boot", "/dev", "/etc", "/home", "/lib", "/lib32", "/lib64", "/libx32", "/mnt", "/opt", "/proc", "/root", "/run", "/sbin", "/snap", "/srv", "/sys", "/tmp",
    "/usr", "/var", "/var/lib", "/var/log", "/usr/lib", "/usr/bin",
];

fn rm() -> i32 {
    let root_dev = std::fs::symlink_metadata("/").map(|m| std::os::unix::fs::MetadataExt::dev(&m)).unwrap_or(0);
    rm_from(&mut io::stdin().lock(), &mut io::stdout().lock(), root_dev);
    0
}

/// The first line of `rm-stream`: the app hands over no path before it.
fn rm_hello() -> serde_json::Value {
    serde_json::json!({"hello": "rm-stream", "version": env!("CARGO_PKG_VERSION")})
}

/// Deletes the paths as they come in (the app hands over a few at a time and
/// stops handing them over when the user cancels), one answer line each,
/// for every request. Only a complete request (ending in NUL) is acted on:
/// one cut short could name a folder above the one meant.
fn rm_from(input: &mut impl BufRead, out: &mut impl Write, root_dev: u64) {
    let _ = writeln!(out, "{}", rm_hello());
    let mut raw = Vec::new();
    loop {
        // every answer is out before waiting for the next path
        let _ = out.flush();
        raw.clear();
        if input.read_until(0, &mut raw).unwrap_or(0) == 0 {
            break;
        }
        let complete = raw.last() == Some(&0);
        if complete {
            raw.pop();
        }
        let entry = String::from_utf8_lossy(&raw).into_owned();
        if !complete || raw.is_empty() {
            let why = if complete { "refused: empty request" } else { "refused: incomplete request" };
            let _ = writeln!(out, "{}", serde_json::json!({"path": entry, "error": why}));
            continue;
        }
        let Some((unchanged_since, path)) = parse_entry(&entry) else {
            let _ = writeln!(out, "{}", serde_json::json!({"path": entry, "error": "refused: malformed request"}));
            continue;
        };
        let trimmed = path.trim_end_matches('/');
        let bad = !path.starts_with('/')
            || path.contains("/../")
            || path.ends_with("/..")
            || PROTECTED.contains(&trimmed)
            || PROTECTED.contains(&path.as_str())
            || trimmed.matches('/').count() < 2 && !trimmed.starts_with("/tmp/");
        if bad {
            let _ = writeln!(out, "{}", serde_json::json!({"path": path, "error": "refused: protected path"}));
            continue;
        }
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                let _ = writeln!(out, "{}", serde_json::json!({"path": path, "error": e.to_string()}));
                continue;
            }
        };
        if std::os::unix::fs::MetadataExt::dev(&meta) != root_dev {
            let _ = writeln!(out, "{}", serde_json::json!({"path": path, "error": "refused: not on the distro's own disk"}));
            continue;
        }
        if let Some(t) = unchanged_since {
            let error = match changed_after(Path::new(&path), root_dev, t, &mut 200_000) {
                Ok(false) => None,
                Ok(true) => Some("changed since the scan, so it is no longer old; kept".to_string()),
                Err(why) => Some(format!("{why}; kept")),
            };
            if let Some(error) = error {
                let _ = writeln!(out, "{}", serde_json::json!({"path": path, "error": error}));
                let _ = out.flush();
                continue;
            }
        }
        let mut freed = 0u64;
        let res = remove_tree(Path::new(&path), root_dev, &mut freed);
        let _ = match res {
            Ok(()) => writeln!(out, "{}", serde_json::json!({"path": path, "freed": freed})),
            Err(e) => writeln!(out, "{}", serde_json::json!({"path": path, "freed": freed, "error": e.to_string()})),
        };
        let _ = out.flush();
    }
}

/// "/path", or "@<unix secs>@/path" to delete only if nothing in it changed
/// after that time. None for anything else.
fn parse_entry(entry: &str) -> Option<(Option<i64>, String)> {
    match entry.strip_prefix('@') {
        Some(rest) => {
            let (t, p) = rest.split_once('@')?;
            Some((Some(t.parse().ok()?), p.to_string()))
        }
        None => Some((None, entry.to_string())),
    }
}

/// Whether anything at or below `path` (on this disk) was modified after
/// `t`. Err when that cannot be told for sure: more entries than `budget`,
/// or a folder that cannot be listed. Walked with a stack, not recursion.
fn changed_after(path: &Path, dev: u64, t: i64, budget: &mut usize) -> Result<bool, &'static str> {
    use std::os::unix::fs::MetadataExt;
    let unreadable = "a folder inside cannot be read to check its age again";
    let mut stack = vec![path.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
        if m.dev() != dev {
            continue;
        }
        if m.mtime() > t {
            return Ok(true);
        }
        if *budget == 0 {
            return Err("too many files to check their age again");
        }
        *budget -= 1;
        if m.is_dir() {
            for e in std::fs::read_dir(&p).map_err(|_| unreadable)? {
                stack.push(e.map_err(|_| unreadable)?.path());
            }
        }
    }
    Ok(false)
}

/// Removes `path` and everything below it on this disk; names are passed as
/// raw bytes, so names that are not valid UTF-8 are removed too. Folders are
/// opened relative to their parent without following links (a folder swapped
/// for a link while it is emptied is refused, never followed) and walked with
/// a stack of open folders, not recursion, however deep the tree.
fn remove_tree(path: &Path, dev: u64, freed: &mut u64) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path)?;
    if m.dev() != dev {
        return Ok(()); // never cross into other filesystems
    }
    if !m.is_dir() {
        std::fs::remove_file(path)?;
        if m.nlink() <= 1 {
            *freed += m.blocks() * 512;
        }
        return Ok(());
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else { return Err(io::ErrorKind::InvalidInput.into()) };
    let cstr = |b: &[u8]| CString::new(b).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput));
    let top = Fd::open(&cstr(parent.as_os_str().as_bytes())?)?;
    let name = cstr(name.as_bytes())?;
    let dir = match Dir::open_at(top.0, &name)? {
        // the very folder that was looked at
        (d, st) if st.st_ino == m.ino() && st.st_dev == m.dev() => d,
        _ => return Err(io::Error::other("the folder changed while it was being deleted")),
    };
    struct Frame {
        dir: Dir,
        names: Vec<CString>,
        next: usize,
        name: CString,
    }
    let mut first_err: Option<io::Error> = None;
    let mut keep = |e: io::Error| {
        if e.kind() != io::ErrorKind::NotFound && first_err.is_none() {
            first_err = Some(e);
        }
    };
    let names = dir.names();
    let mut stack = vec![Frame { dir, names, next: 0, name }];
    while let Some(i) = stack.len().checked_sub(1) {
        if stack[i].next == stack[i].names.len() {
            // emptied: closed, then removed from its parent
            let f = stack.pop().unwrap();
            let at = stack.last().map_or(top.0, |p| p.dir.fd());
            drop(f.dir);
            if let Err(e) = unlink_at(at, &f.name, true) {
                keep(e);
            }
            continue;
        }
        let name = stack[i].names[stack[i].next].clone();
        stack[i].next += 1;
        let at = stack[i].dir.fd();
        let st = match stat_at(at, &name) {
            Ok(st) => st,
            Err(e) => {
                keep(e);
                continue;
            }
        };
        if st.st_dev != dev {
            continue;
        }
        if st.st_mode & libc::S_IFMT == libc::S_IFDIR {
            match Dir::open_at(at, &name) {
                Ok((d, s2)) if s2.st_ino == st.st_ino && s2.st_dev == st.st_dev => {
                    let names = d.names();
                    stack.push(Frame { dir: d, names, next: 0, name });
                }
                Ok(_) => keep(io::Error::other("a folder changed while it was being deleted")),
                Err(e) => keep(e),
            }
        } else {
            match unlink_at(at, &name, false) {
                Ok(()) if st.st_nlink <= 1 => *freed += st.st_blocks as u64 * 512,
                Ok(()) => {}
                Err(e) => keep(e),
            }
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// An open file descriptor, closed on drop.
struct Fd(i32);

impl Fd {
    /// Opens a folder by path (its own name may be a link: it is a parent).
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
        unsafe { libc::close(self.0) };
    }
}

/// An open folder being read, closed on drop.
struct Dir(*mut libc::DIR);

impl Dir {
    /// Opens the folder `name` inside the folder `at`, never through a link.
    fn open_at(at: i32, name: &CStr) -> io::Result<(Dir, libc::stat)> {
        let fd = unsafe { libc::openat(at, name.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            let e = io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(e);
        }
        let d = unsafe { libc::fdopendir(fd) };
        if d.is_null() {
            let e = io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(e);
        }
        Ok((Dir(d), st))
    }
    fn fd(&self) -> i32 {
        unsafe { libc::dirfd(self.0) }
    }
    /// The names in the folder, read before anything in it is deleted.
    fn names(&self) -> Vec<CString> {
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
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn requests_parse_strictly() {
        assert_eq!(parse_entry("/tmp/a@b"), Some((None, "/tmp/a@b".into())));
        assert_eq!(parse_entry("@1700000000@/tmp/a@b"), Some((Some(1_700_000_000), "/tmp/a@b".into())));
        assert_eq!(parse_entry("@12x@/tmp/a"), None);
        assert_eq!(parse_entry("@/tmp/a"), None);
    }

    #[test]
    fn rm_answers_each_request_and_acts_only_on_complete_ones() {
        let base = std::env::temp_dir().join(format!("strata-helper-rm-{}", std::process::id()));
        std::fs::create_dir_all(base.join("dir/sub")).unwrap();
        std::fs::write(base.join("dir/sub/a.bin"), vec![1u8; 8192]).unwrap();
        std::fs::write(base.join("b.bin"), vec![2u8; 4096]).unwrap();
        let dev = std::fs::symlink_metadata(&base).unwrap().dev();
        let p = |n: &str| base.join(n).to_string_lossy().into_owned();
        // the last request is cut short (no NUL): it names b.bin but must not delete it
        let input = format!("{}\0relative\0\0{}", p("dir"), p("b.bin"));
        let mut out = Vec::new();
        rm_from(&mut io::Cursor::new(input.into_bytes()), &mut out, dev);
        let lines: Vec<serde_json::Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 5, "{lines:?}");
        assert_eq!(lines[0], rm_hello());
        assert_eq!(lines[1]["path"], p("dir"));
        assert!(lines[1]["freed"].as_u64().unwrap() >= 8192);
        assert!(lines[2]["error"].as_str().unwrap().starts_with("refused"));
        // an empty request is answered too, so the app's count of answers stays right
        assert_eq!((lines[3]["path"].as_str(), lines[3]["error"].as_str()), (Some(""), Some("refused: empty request")));
        assert_eq!((lines[4]["path"].as_str().unwrap(), lines[4]["error"].as_str()), (p("b.bin").as_str(), Some("refused: incomplete request")));
        assert!(!base.join("dir").exists() && base.join("b.bin").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rm_removes_links_never_what_they_point_to() {
        let base = std::env::temp_dir().join(format!("strata-helper-links-{}", std::process::id()));
        let (t, outside) = (base.join("t"), base.join("outside"));
        // deep enough to show it is not one path per level, shallow enough for the open-folder limit
        let mut deep = t.join("deep");
        for _ in 0..400 {
            deep.push("a");
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("f.bin"), vec![1u8; 4096]).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("precious.txt"), b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, t.join("link")).unwrap();
        std::os::unix::fs::symlink(outside.join("precious.txt"), t.join("file-link")).unwrap();
        let dev = std::fs::symlink_metadata(&base).unwrap().dev();
        let mut freed = 0;
        remove_tree(&t, dev, &mut freed).unwrap();
        assert!(!t.exists());
        assert!(outside.join("precious.txt").exists());
        assert!(freed >= 4096);
        // a link given as the path itself goes as a link
        std::os::unix::fs::symlink(&outside, base.join("top-link")).unwrap();
        remove_tree(&base.join("top-link"), dev, &mut freed).unwrap();
        assert!(outside.join("precious.txt").exists() && std::fs::symlink_metadata(base.join("top-link")).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn age_check_sees_changes_deep_inside() {
        let base = std::env::temp_dir().join(format!("strata-helper-age-{}", std::process::id()));
        let deep = base.join("cache/a/b");
        std::fs::create_dir_all(&deep).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 86400);
        let f = std::fs::File::create(deep.join("old.bin")).unwrap();
        f.set_modified(old).unwrap();
        for d in ["cache/a/b", "cache/a", "cache"] {
            std::fs::File::open(base.join(d)).unwrap().set_modified(old).unwrap();
        }
        let dev = std::fs::symlink_metadata(&base).unwrap().dev();
        let cutoff = strata_core::fmt::now_secs() - 7 * 86400;
        assert_eq!(changed_after(&base.join("cache"), dev, cutoff, &mut 1000), Ok(false));
        // written after the scan, three levels down: the folder top looks old
        std::fs::write(deep.join("new.bin"), b"x").unwrap();
        std::fs::File::open(&deep).unwrap().set_modified(old).unwrap();
        assert_eq!(changed_after(&base.join("cache"), dev, cutoff, &mut 1000), Ok(true));
        // too much to look through: kept
        std::fs::remove_file(deep.join("new.bin")).unwrap();
        std::fs::File::open(&deep).unwrap().set_modified(old).unwrap();
        assert!(changed_after(&base.join("cache"), dev, cutoff, &mut 2).is_err());
        let mut freed = 0;
        remove_tree(&base, dev, &mut freed).unwrap();
        assert!(!base.exists());
    }
}
