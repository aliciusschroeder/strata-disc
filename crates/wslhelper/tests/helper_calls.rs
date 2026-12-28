//! Starting the helper as the app does, with `sh` in place of `wsl.exe`: what
//! it says when it runs, and what is left on stderr to tell why it did not.
#![cfg(unix)]

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use strata_core::helperlog::{self, Line, Tail};

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: Vec<String>,
}

/// Runs helper command `cmd` with `input` after the helper's bytes and `path` as PATH.
fn run(cmd: &str, input: &[u8], path: &str) -> Ran {
    let helper = std::fs::read(env!("CARGO_BIN_EXE_strata-wslhelper")).unwrap();
    let script = strata_core::wsl::helper_script(cmd, Some(helper.len()));
    let mut child = Command::new("/bin/sh").args(["-c", &script]).env("PATH", path).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let stderr = Tail::spawn(child.stderr.take().unwrap(), |_| true);
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    // the shell may be gone before it has read everything
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&helper).and_then(|_| stdin.write_all(&input));
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    Ran { code: out.status.code(), stdout: String::from_utf8_lossy(&out.stdout).into_owned(), stderr: stderr.take(Duration::from_secs(20)) }
}

/// A folder of programs that stand in for the distro's own.
fn programs(name: &str, list: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("strata-programs-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (n, script) in list {
        let p = dir.join(n);
        std::fs::write(&p, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    dir
}

fn path_with(dir: &Path) -> String {
    format!("{}:{}", dir.display(), std::env::var("PATH").unwrap())
}

#[test]
fn hashing_says_hello_and_answers_for_every_file() {
    let dir = programs("hash", &[]);
    let file = dir.join("a.bin");
    std::fs::write(&file, b"hello").unwrap();
    let missing = dir.join("missing");
    let r = run("hash", format!("f\t{}\0p\t{}\0", file.display(), missing.display()).as_bytes(), &path_with(&dir));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(r.code, Some(0), "{:?}", r.stderr);
    let hello = r.stderr.iter().any(|l| helperlog::line(l) == Line::Hello { cmd: "hash", version: Some(env!("CARGO_PKG_VERSION")) });
    assert!(hello, "{:?}", r.stderr);
    let lines: Vec<&str> = r.stdout.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(!lines[0].contains("\t!") && lines[1].contains("\t!"), "{lines:?}");
}

#[test]
fn a_helper_that_cannot_start_says_why() {
    let bare = programs("bare", &[]);
    let full = programs("full", &[("mktemp", "echo /dev/full")]);
    // a file that stays without the right to run, as on a noexec mount
    let noexec = programs("noexec", &[("chmod", "exit 0")]);
    for cmd in ["scan /proc/self/fdinfo", "rm-stream", "hash"] {
        for (path, code, why) in [(bare.display().to_string(), 1, "mktemp"), (path_with(&full), 1, "No space left on device"), (path_with(&noexec), 126, "Permission denied")] {
            let r = run(cmd, b"", &path);
            assert_eq!(r.code, Some(code), "{cmd}: {:?}", r.stderr);
            assert!(r.stderr.last().is_some_and(|l| l.contains(why)), "{cmd}: {why} in {:?}", r.stderr);
            assert!(r.stdout.is_empty() && r.stderr.iter().all(|l| helperlog::line(l) == Line::Text), "{cmd}: {:?}", r.stderr);
        }
    }
    for d in [bare, full, noexec] {
        let _ = std::fs::remove_dir_all(d);
    }
}
