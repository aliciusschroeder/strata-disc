//! What the diagnostics tell about WSL and Docker: the last calls of the
//! helper per distro with what they wrote to stderr, what the helper said
//! about the distro, and the answers of `docker system df` and
//! `wsl.exe --version`. Kept in memory for as long as the program runs.

use crate::codec::HelperInfo;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufRead, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Lines of output kept per call, and characters per line.
pub const KEEP_LINES: usize = 20;
const LINE_CHARS: usize = 500;
/// Different error texts of single files kept per call.
const ITEM_ERRORS: usize = 3;
/// How long the end of an output is waited for once its process has ended: a
/// process it left behind (wsl.exe starts some) can hold the pipe open.
pub const PIPE_WAIT: Duration = Duration::from_secs(2);

// ---------------------------------------------------------------------------
// Output of a process

/// A line of `raw` as text. wsl.exe writes its own messages as UTF-16LE where
/// it does not know WSL_UTF8; cut at the newline byte, the second byte of
/// that character starts the next line.
fn line_text(raw: &[u8]) -> String {
    let s = if raw.contains(&0) {
        let b = raw.strip_prefix(&[0]).unwrap_or(raw);
        let w: Vec<u16> = b.chunks(2).map(|c| u16::from_le_bytes([c[0], c.get(1).copied().unwrap_or(0)])).collect();
        String::from_utf16_lossy(&w)
    } else {
        String::from_utf8_lossy(raw).into_owned()
    };
    s.trim_start_matches('\u{feff}').trim_end().chars().take(LINE_CHARS).collect()
}

/// The last lines of an output, shared with the thread reading it.
#[derive(Clone, Default)]
pub struct Kept(Arc<Mutex<VecDeque<String>>>);

impl Kept {
    pub fn push(&self, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        let mut k = self.0.lock();
        if k.len() == KEEP_LINES {
            k.pop_front();
        }
        k.push_back(line.trim_end().chars().take(LINE_CHARS).collect());
    }

    pub fn lines(&self) -> Vec<String> {
        self.0.lock().iter().cloned().collect()
    }

    /// Reads `pipe` to its end on the calling thread; `keep` sees every line
    /// and says which are kept. However long a line is, a bounded part of it
    /// is held.
    pub fn read(&self, pipe: impl Read, mut keep: impl FnMut(&str) -> bool) {
        const HOLD: usize = LINE_CHARS * 4 + 2;
        let mut r = io::BufReader::new(pipe);
        let mut line: Vec<u8> = Vec::new();
        let mut end = |line: &mut Vec<u8>| {
            let s = line_text(line);
            line.clear();
            if !s.is_empty() && keep(&s) {
                self.push(&s);
            }
        };
        loop {
            let (n, nl) = match r.fill_buf() {
                Ok([]) => break,
                Ok(b) => {
                    let nl = memchr::memchr(b'\n', b);
                    let part = &b[..nl.unwrap_or(b.len())];
                    line.extend_from_slice(&part[..part.len().min(HOLD - line.len())]);
                    (nl.map_or(b.len(), |i| i + 1), nl.is_some())
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            r.consume(n);
            if nl {
                end(&mut line);
            }
        }
        end(&mut line);
    }
}

/// A pipe read on a thread of its own, so the process writing to it never
/// waits and neither does the one that started it.
pub struct Tail {
    kept: Kept,
    done: Receiver<()>,
}

impl Tail {
    pub fn spawn(pipe: impl Read + Send + 'static, keep: impl FnMut(&str) -> bool + Send + 'static) -> Tail {
        let kept = Kept::default();
        let (tx, done) = channel();
        let k = kept.clone();
        // without a thread the pipe closes, and what is written to it is lost
        let _ = std::thread::Builder::new().name("stderr".into()).spawn(move || {
            k.read(pipe, keep);
            let _ = tx.send(());
        });
        Tail { kept, done }
    }

    /// The last lines, once the pipe has ended or `wait` is over.
    pub fn take(self, wait: Duration) -> Vec<String> {
        let _ = self.done.recv_timeout(wait);
        self.kept.lines()
    }
}

/// The exit code of `child` if it ends within `wait`.
pub fn exit_within(child: &mut Child, wait: Duration) -> Option<std::process::ExitStatus> {
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return Some(s),
            Ok(None) if t0.elapsed() < wait => std::thread::sleep(Duration::from_millis(20)),
            _ => return None,
        }
    }
}

// ---------------------------------------------------------------------------
// The helper's calls

/// What a line the helper wrote to stderr is.
#[derive(Debug, PartialEq, Eq)]
pub enum Line<'a> {
    /// Files, folders and bytes so far.
    Progress([u64; 3]),
    /// The helper runs: the command it was started for and its version.
    Hello { cmd: &'a str, version: Option<&'a str> },
    /// Its closing figures.
    Done,
    /// Anything else: an error of the helper, the shell or wsl.exe.
    Text,
}

pub fn line(s: &str) -> Line<'_> {
    let w: Vec<&str> = s.split_whitespace().take(6).collect();
    let n = |s: &str| s.parse::<u64>().ok();
    match w[..] {
        ["P", f, d, b] => match (n(f), n(d), n(b)) {
            (Some(f), Some(d), Some(b)) => Line::Progress([f, d, b]),
            _ => Line::Text,
        },
        ["H", cmd] => Line::Hello { cmd, version: None },
        ["H", cmd, v] => Line::Hello { cmd, version: Some(v) },
        ["D", ms, "ms,", nodes, "nodes"] if n(ms).is_some() && n(nodes).is_some() => Line::Done,
        _ => Line::Text,
    }
}

/// What the helper was started for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Scan,
    Rescan,
    Delete,
    Hash,
}

/// Who ended a call that did not end by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EndedBy {
    /// No sign of life for too long.
    Watchdog,
    /// Cancelled in the app.
    User,
    /// Something other than the helper answered.
    App,
}

/// One call of the helper.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Call {
    /// Start (Unix seconds) and how long it took.
    pub at: i64,
    pub ms: u64,
    /// None when wsl.exe did not start, or did not end in time.
    pub exit_code: Option<i32>,
    pub ended_by: Option<EndedBy>,
    /// The helper ran, and in which version.
    pub hello: bool,
    pub helper_version: Option<String>,
    /// The helper is of this app's version.
    pub same_version: Option<bool>,
    /// Why the call failed, as the app tells it.
    pub error: Option<String>,
    /// Paths it was given, and those that failed or got no answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paths: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paths_failed: Option<usize>,
    /// Some of the errors of single paths, each text once.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub path_errors: Vec<String>,
    /// The last lines written to stderr.
    pub stderr: Vec<String>,
    /// What was on stdout in place of the helper's answers (wsl.exe writes
    /// some of its errors there).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stdout: Vec<String>,
}

impl Call {
    pub fn said_hello(&mut self, version: Option<&str>) {
        self.hello = true;
        self.helper_version = version.map(String::from);
        self.same_version = version.map(|v| v == env!("CARGO_PKG_VERSION"));
    }

    pub fn path_error(&mut self, e: &str) {
        if self.path_errors.len() < ITEM_ERRORS && !self.path_errors.iter().any(|x| x == e) {
            self.path_errors.push(e.to_string());
        }
    }

    /// The last thing said about why it failed: stderr, else what stood in
    /// place of the answers. A panic of the helper ends with a hint that is
    /// no reason.
    pub fn last_words(&self) -> Option<&str> {
        self.stderr.iter().rfind(|l| !l.starts_with("note: ")).or(self.stdout.last()).map(|s| s.strip_prefix("E ").unwrap_or(s))
    }
}

/// The calls of one kind on one distro.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Calls {
    pub count: u64,
    pub failed: u64,
    pub running: u64,
    /// Paths given to all of them, and those that failed or got no answer.
    #[serde(skip_serializing_if = "is_zero")]
    pub paths: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub paths_failed: u64,
    pub last: Option<Call>,
    /// The latest failed one before `last`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_before: Option<Call>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// What is known of one distro.
#[derive(Clone, Debug, Default)]
pub struct Distro {
    /// What the helper told with its last whole scan, and when that was.
    pub info: Option<(i64, HelperInfo)>,
    pub scan: Calls,
    pub rescan: Calls,
    pub delete: Calls,
    pub hash: Calls,
}

impl Distro {
    fn calls(&mut self, k: Kind) -> &mut Calls {
        match k {
            Kind::Scan => &mut self.scan,
            Kind::Rescan => &mut self.rescan,
            Kind::Delete => &mut self.delete,
            Kind::Hash => &mut self.hash,
        }
    }
}

static DISTROS: Mutex<BTreeMap<String, Distro>> = Mutex::new(BTreeMap::new());

/// A call under way; it is in the log as running until `finish`.
pub struct Running {
    distro: String,
    kind: Kind,
    t0: Instant,
    pub call: Call,
}

/// Notes the start of a call.
pub fn begin(distro: &str, kind: Kind) -> Running {
    DISTROS.lock().entry(distro.to_string()).or_default().calls(kind).running += 1;
    Running { distro: distro.to_string(), kind, t0: Instant::now(), call: Call { at: crate::fmt::now_secs(), ..Default::default() } }
}

impl Running {
    /// The call is over; `error` says why it failed, if it did.
    pub fn finish(mut self, error: Option<&str>) {
        self.call.error = error.map(String::from);
        self.call.ms = self.t0.elapsed().as_millis() as u64;
        let call = std::mem::take(&mut self.call);
        let mut d = DISTROS.lock();
        let c = d.entry(self.distro.clone()).or_default().calls(self.kind);
        c.count += 1;
        c.failed += call.error.is_some() as u64;
        c.paths += call.paths.unwrap_or(0) as u64;
        c.paths_failed += call.paths_failed.unwrap_or(0) as u64;
        if let Some(was) = c.last.replace(call).filter(|w| w.error.is_some()) {
            c.failed_before = Some(was);
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // also when the call broke off
        if let Some(d) = DISTROS.lock().get_mut(&self.distro) {
            let c = d.calls(self.kind);
            c.running = c.running.saturating_sub(1);
        }
    }
}

/// Keeps what the helper told about `distro` with a whole scan.
pub fn set_info(distro: &str, info: &HelperInfo) {
    DISTROS.lock().entry(distro.to_string()).or_default().info = Some((crate::fmt::now_secs(), info.clone()));
}

/// The log of every distro something is known of.
pub fn distros() -> BTreeMap<String, Distro> {
    DISTROS.lock().clone()
}

// ---------------------------------------------------------------------------
// Programs asked once

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    NotInstalled,
    TimedOut,
    Failed,
}

/// How a program answered.
#[derive(Clone, Debug, Serialize)]
pub struct Answer {
    pub at: i64,
    pub ms: u64,
    pub status: Status,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    /// Its last lines on stdout.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub output: Vec<String>,
}

impl Answer {
    pub fn not_installed() -> Answer {
        Answer { at: crate::fmt::now_secs(), ms: 0, status: Status::NotInstalled, exit_code: None, error: None, output: Vec::new() }
    }
}

/// Runs `cmd` for at most `limit`, then ends it. Both outputs are read as
/// they come, so neither can hold it up.
pub fn ask(cmd: &mut Command, limit: Duration) -> Answer {
    let (at, t0) = (crate::fmt::now_secs(), Instant::now());
    let mut a = Answer { at, ms: 0, status: Status::Failed, exit_code: None, error: None, output: Vec::new() };
    match cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Err(e) => {
            if e.kind() == io::ErrorKind::NotFound {
                a.status = Status::NotInstalled;
            }
            a.error = Some(e.to_string());
        }
        Ok(mut child) => {
            let out = child.stdout.take().map(|p| Tail::spawn(p, |_| true));
            let err = child.stderr.take().map(|p| Tail::spawn(p, |_| true));
            let status = exit_within(&mut child, limit);
            if status.is_none() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let lines = |t: Option<Tail>| t.map(|t| t.take(PIPE_WAIT)).unwrap_or_default();
            a.output = lines(out);
            let err = lines(err);
            a.error = (!err.is_empty()).then(|| err.join("\n"));
            a.exit_code = status.and_then(|s| s.code());
            a.status = match status {
                None => Status::TimedOut,
                Some(s) if s.success() => Status::Ok,
                Some(_) => Status::Failed,
            };
        }
    }
    a.ms = t0.elapsed().as_millis() as u64;
    a
}

/// What was asked of the machine; None until it has answered.
#[derive(Clone, Debug, Default)]
pub struct Machine {
    pub docker: Option<Answer>,
    pub wsl: Option<Answer>,
}

pub static MACHINE: Mutex<Machine> = Mutex::new(Machine { docker: None, wsl: None });

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(raw: &[u8]) -> Vec<String> {
        let k = Kept::default();
        k.read(raw, |_| true);
        k.lines()
    }

    #[test]
    fn the_last_lines_are_kept_whatever_the_encoding() {
        let many: String = (0..100).map(|i| format!("line {i}\r\n\n")).collect();
        let k = kept(many.as_bytes());
        assert_eq!((k.len(), k[0].as_str(), k[19].as_str()), (KEEP_LINES, "line 80", "line 99"));
        // no newline at the end, bytes that are no UTF-8
        assert_eq!(kept(b"a\xFFb\nlast"), ["a\u{FFFD}b", "last"]);
        // one endless line is cut, and the next one is whole
        let mut long = vec![b'x'; 1 << 20];
        long.extend_from_slice(b"\nnext\n");
        let k = kept(&long);
        assert_eq!((k[0].len(), k[1].as_str()), (LINE_CHARS, "next"));
        // wsl.exe's own messages
        let s = "\u{feff}Es gibt keine Distribution für diesen Namen.\r\nFehlercode: Wsl/WSL_E_DISTRO_NOT_FOUND\r\n";
        let w: Vec<u8> = s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        assert_eq!(kept(&w), ["Es gibt keine Distribution für diesen Namen.", "Fehlercode: Wsl/WSL_E_DISTRO_NOT_FOUND"]);
    }

    #[test]
    fn helper_lines_are_told_from_errors() {
        assert_eq!(line("P 1 2 3"), Line::Progress([1, 2, 3]));
        assert_eq!(line("H rescan"), Line::Hello { cmd: "rescan", version: None });
        assert_eq!(line("H hash 1.3.0"), Line::Hello { cmd: "hash", version: Some("1.3.0") });
        assert_eq!(line("D 120 ms, 7 nodes"), Line::Done);
        for t in ["E cannot stat /", "Device not ready", "D", "P x y z", "Permission denied", "", "D 1 ms, 7 nodes left"] {
            assert_eq!(line(t), Line::Text, "{t}");
        }
    }

    #[test]
    fn a_failed_call_stays_known_after_one_that_worked() {
        let d = "log-test-distro";
        let mut r = begin(d, Kind::Hash);
        assert_eq!(distros()[d].hash.running, 1);
        (r.call.paths, r.call.paths_failed) = (Some(5), Some(5));
        r.call.stderr = vec!["sh: mktemp: not found".into()];
        for e in ["a", "a", "b", "c", "d"] {
            r.call.path_error(e);
        }
        assert_eq!(r.call.path_errors, ["a", "b", "c"]);
        r.finish(Some("the helper did not start"));
        let mut r = begin(d, Kind::Hash);
        r.call.said_hello(Some(env!("CARGO_PKG_VERSION")));
        (r.call.paths, r.call.paths_failed) = (Some(2), Some(0));
        r.finish(None);
        // one that breaks off is not running any more
        drop(begin(d, Kind::Hash));
        let c = &distros()[d].hash;
        assert_eq!((c.count, c.failed, c.running, c.paths, c.paths_failed), (2, 1, 0, 7, 5));
        assert_eq!(c.last.as_ref().map(|l| (l.hello, l.same_version)), Some((true, Some(true))));
        assert_eq!(c.failed_before.as_ref().and_then(|l| l.last_words()), Some("sh: mktemp: not found"));
        assert_eq!(distros()[d].scan.count, 0);
        let panic = ["E one", "called `Option::unwrap()` on a `None` value", "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace"];
        let c = Call { stderr: panic.map(String::from).to_vec(), ..Default::default() };
        assert_eq!(c.last_words(), Some(panic[1]));
        let mut old = Call::default();
        old.said_hello(Some("0.9.0"));
        assert_eq!(old.same_version, Some(false));
    }

    #[cfg(unix)]
    #[test]
    fn a_program_is_asked_for_so_long_only() {
        let sh = |s: &str| {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", s]);
            c
        };
        let a = ask(&mut sh("echo out; echo why >&2; exit 3"), Duration::from_secs(20));
        assert_eq!((a.status, a.exit_code, a.error.as_deref(), a.output), (Status::Failed, Some(3), Some("why"), vec!["out".to_string()]));
        // more than a pipe holds
        let a = ask(&mut sh("i=0; while [ $i -lt 5000 ]; do echo 0123456789012345678901234567890123456789; i=$((i+1)); done"), Duration::from_secs(20));
        assert_eq!((a.status, a.output.len()), (Status::Ok, KEEP_LINES));
        let a = ask(&mut sh("exec sleep 60"), Duration::from_millis(200));
        assert_eq!((a.status, a.exit_code), (Status::TimedOut, None));
        assert_eq!(ask(&mut Command::new("strata-no-such-program"), Duration::from_secs(1)).status, Status::NotInstalled);
        // a process left behind holds the pipes: the answer comes all the same
        let t0 = Instant::now();
        let a = ask(&mut sh("echo hi; sleep 60 & exit 0"), Duration::from_secs(20));
        assert_eq!((a.status, a.output), (Status::Ok, vec!["hi".to_string()]));
        assert!(t0.elapsed() < Duration::from_secs(15));
    }
}
