//! Static Linux helper streamed into WSL distros by the Strata app.
//!
//! Commands:
//!   scan [ROOT]   say hello ("H scan <version>" on stderr), walk one
//!                 filesystem, write the encoded tree to stdout, progress
//!                 lines ("P files dirs bytes") to stderr
//!   rescan N      say hello ("H rescan <version>"), then read N NUL-terminated
//!                 paths from stdin, scan each again, write one tree whose
//!                 root holds them (progress as scan)
//!   info          print environment info as JSON
//!   hash          say hello ("H hash <version>"), read "p|f<TAB>path\0"
//!                 requests from stdin, answer "path\thex\n"
//!   rm-stream     say hello (one JSON line), then read NUL-terminated absolute
//!                 paths as they come, delete each, answer one JSON line each

use std::ffi::CString;
use std::io::{self, BufRead, Read, Write};
use std::sync::atomic::Ordering;
use std::time::Instant;
use strata_core::codec::{self, HelperInfo, MountInfo};
use strata_core::tree::{Tree, TreeInfo};
use strata_core::walk::{self, linux::LinuxFs, Progress};

mod rm;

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
        "rescan" => rescan(args.get(2).and_then(|a| a.parse().ok())),
        "info" => {
            let info = gather_info("/");
            println!("{}", serde_json::to_string(&info).unwrap());
            0
        }
        "hash" => hash(),
        // named apart from the old "rm" (which read all input before answering):
        // an app and a helper that disagree fail at once instead of waiting
        "rm-stream" => rm::run(),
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

/// Raises the open-files limit; the walker keeps one directory open per task.
fn raise_nofile() {
    unsafe {
        let mut rl: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) == 0 {
            rl.rlim_cur = rl.rlim_max;
            libc::setrlimit(libc::RLIMIT_NOFILE, &rl);
        }
    }
}

/// Runs `f` while a thread writes "P files dirs bytes" to stderr every 100 ms.
fn with_progress<T>(prog: &Progress, f: impl FnOnce() -> T) -> T {
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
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
        let r = f();
        done.store(true, Ordering::Relaxed);
        r
    })
}

/// Writes `tree` with `info` (its counters filled in) to stdout.
fn emit(tree: &Tree, mut info: HelperInfo, prog: &Progress, t0: Instant) -> i32 {
    info.scan_ms = t0.elapsed().as_millis() as u64;
    info.files = prog.files.load(Ordering::Relaxed);
    info.dirs = prog.dirs.load(Ordering::Relaxed);
    info.errors = prog.errors.load(Ordering::Relaxed);
    info.nodes = tree.nodes.len() as u64;
    let stdout = io::stdout();
    let mut out = io::BufWriter::with_capacity(1 << 20, stdout.lock());
    if let Err(e) = codec::encode(tree, &info, &mut out) {
        eprintln!("E encode: {e}");
        return 1;
    }
    let _ = out.flush();
    eprintln!("D {} ms, {} nodes", t0.elapsed().as_millis(), tree.nodes.len());
    0
}

/// Tells the app on stderr that the helper runs, and which one it is. A
/// stderr nobody reads is no reason to stop.
fn hello(cmd: &str) {
    let _ = writeln!(io::stderr(), "H {cmd} {}", env!("CARGO_PKG_VERSION"));
}

fn scan(root: &str) -> i32 {
    let t0 = Instant::now();
    hello("scan");
    let be = match LinuxFs::for_path(root) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("E cannot stat {root}: {e}");
            return 1;
        }
    };
    raise_nofile();
    let prog = Progress::default();
    let threads = walk::default_threads().max(8);
    let builder = with_progress(&prog, || walk::walk(&be, walk::linux::dir_path(root), "/", false, &prog, threads));
    let mut info = gather_info(root);
    info.unread = prog.take_unread(root);
    let tree = builder.finalize(TreeInfo { label: "/".into(), root_path: "/".into(), linux: true, ..Default::default() });
    emit(&tree, info, &prog, t0)
}

/// Scans `want` paths again. The app hands them over only after the hello: a
/// `head -c` that copied the helper may have read past it (busybox's does),
/// and the count catches paths that went missing anyway.
fn rescan(want: Option<usize>) -> i32 {
    let t0 = Instant::now();
    hello("rescan");
    let mut input = Vec::new();
    if let Err(e) = io::stdin().lock().read_to_end(&mut input) {
        eprintln!("E stdin: {e}");
        return 1;
    }
    let paths = match read_paths(&input, want) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("E {e}");
            return 1;
        }
    };
    raise_nofile();
    let prog = Progress::default();
    let tree = with_progress(&prog, || rescan_tree(&paths, &prog));
    emit(&tree, gather_info("/"), &prog, t0)
}

/// The NUL-terminated paths in `input`, `want` of them.
fn read_paths(input: &[u8], want: Option<usize>) -> Result<Vec<String>, String> {
    let paths: Vec<String> = input.split(|&b| b == 0).filter(|p| !p.is_empty()).map(|p| String::from_utf8_lossy(p).into_owned()).collect();
    match want {
        Some(n) if n != paths.len() => Err(format!("{n} paths to rescan were asked for, {} arrived", paths.len())),
        _ => Ok(paths),
    }
}

/// The places at `paths` as they are now: one child of the root per path,
/// named by it, none for a path that is gone (see `walk::linux::rescan`).
fn rescan_tree(paths: &[String], prog: &Progress) -> Tree {
    walk::linux::rescan(paths, &[], prog, walk::default_threads().max(8)).finalize(TreeInfo { label: "/".into(), root_path: "/".into(), linux: true, ..Default::default() })
}

fn hash() -> i32 {
    hello("hash");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rescan_takes_as_many_paths_as_asked() {
        assert_eq!(read_paths(b"/a\0/b c\0", Some(2)), Ok(vec!["/a".to_string(), "/b c".to_string()]));
        assert_eq!(read_paths(b"/a\0", None), Ok(vec!["/a".to_string()]));
        // eaten by the copy of the helper: an error, not places that are gone
        assert!(read_paths(b"", Some(2)).is_err());
        assert!(read_paths(b"/a\0", Some(2)).is_err());
    }

    #[test]
    fn rescan_tree_holds_each_place_by_its_path() {
        let base = std::env::temp_dir().join(format!("strata-rescan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("dir/sub")).unwrap();
        std::fs::write(base.join("dir/sub/a.bin"), vec![1u8; 10_000]).unwrap();
        std::fs::write(base.join("dir/b.txt"), b"hello").unwrap();
        std::fs::write(base.join("file.bin"), vec![2u8; 5000]).unwrap();
        let p = |s: &str| base.join(s).to_string_lossy().into_owned();
        let paths = vec![p("dir"), p("file.bin"), p("missing")];
        let t = rescan_tree(&paths, &Progress::default());
        assert_eq!(t.children(t.root).len(), 2);
        let dir = t.find_child_exact(t.root, &paths[0]).expect("folder");
        assert!(t.node(dir).is_dir());
        assert_eq!(t.node(dir).files, 2);
        assert_eq!(t.node(dir).size, 10_005);
        assert!(t.find_child_ci(dir, "sub").is_some());
        let f = t.find_child_exact(t.root, &paths[1]).expect("file");
        assert_eq!((t.node(f).size, t.node(f).files), (5000, 1));
        assert!(t.find_child_exact(t.root, &paths[2]).is_none());
        let _ = std::fs::remove_dir_all(&base);
    }
}
