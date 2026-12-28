//! The app's way of starting the helper for a rescan, with `sh` in place of
//! `wsl.exe`: the script copies exactly the helper's bytes, the helper says
//! hello, and only then do the paths go in.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::time::Duration;
use strata_core::helperlog;
use strata_core::tree::{flags, TreeInfo};

#[test]
fn rescan_paths_go_in_after_the_hello() {
    let helper = std::fs::read(env!("CARGO_BIN_EXE_strata-wslhelper")).unwrap();
    let base = std::env::temp_dir().join(format!("strata-handshake-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("dir/sub")).unwrap();
    std::fs::write(base.join("dir/sub/a.bin"), vec![1u8; 10_000]).unwrap();
    std::fs::write(base.join("file.bin"), vec![2u8; 5000]).unwrap();
    let p = |s: &str| base.join(s).to_string_lossy().into_owned();
    let paths = [p("dir"), p("file.bin"), p("missing")];
    let script = strata_core::wsl::helper_script(&format!("rescan {}", paths.len()), Some(helper.len()));
    let mut child = Command::new("/bin/sh").args(["-c", &script]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let (mut stdin, stderr, mut stdout) = (child.stdin.take().unwrap(), child.stderr.take().unwrap(), child.stdout.take().unwrap());
    let (hello_tx, hello_rx) = std::sync::mpsc::channel::<()>();
    let reader = std::thread::spawn(move || {
        let mut lines = Vec::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if matches!(helperlog::line(&line), helperlog::Line::Hello { cmd: "rescan", version: Some(_) }) {
                let _ = hello_tx.send(());
            }
            lines.push(line);
        }
        lines
    });
    let mut input = Vec::new();
    for path in &paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    let writer = std::thread::spawn(move || {
        stdin.write_all(&helper).unwrap();
        // as the app does: nothing more until the copy is done and the helper runs
        let hello = hello_rx.recv_timeout(Duration::from_secs(60)).is_ok();
        if hello {
            stdin.write_all(&input).unwrap();
        }
        hello
    });
    let mut out = Vec::new();
    stdout.read_to_end(&mut out).unwrap();
    let hello = writer.join().unwrap();
    let status = child.wait().unwrap();
    let lines = reader.join().unwrap();
    let _ = std::fs::remove_dir_all(&base);
    assert!(hello && status.success(), "{status}: {lines:?}");
    let (b, info) = strata_core::codec::decode(&out).unwrap();
    assert!(info.total_bytes > 0);
    let t = b.finalize(TreeInfo { root_path: "/".into(), linux: true, ..Default::default() });
    assert_eq!(t.children(t.root).len(), 2);
    let dir = t.find_child_exact(t.root, &paths[0]).expect("folder");
    assert_eq!((t.node(dir).files, t.node(dir).size), (1, 10_000));
    assert!(t.node(dir).flags & flags::DIR != 0);
    let f = t.find_child_exact(t.root, &paths[1]).expect("file");
    assert_eq!(t.node(f).size, 5000);
}
