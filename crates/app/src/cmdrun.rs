//! Command windows: a cleanup's commands run in terminal windows of their
//! own, whose scripts write result files into a folder of the window's own
//! (see `strata_core::cmdscript`). `watch` follows the files until the window
//! is through with its commands, or gone.

use crate::cleanlog::{CmdState, Outcome};
use crate::platform::{self, Child};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use strata_core::insights::DockerDf;

/// One terminal window running commands of a cleanup.
pub struct Window {
    /// Where its script writes the result files.
    pub dir: PathBuf,
    pub child: Child,
    /// Its commands (indexes in `Run::commands`).
    pub cmds: Vec<usize>,
    /// Places inside WSL its script measures (indexes in `Run::places`).
    pub linux: Vec<usize>,
    /// Docker's figures are read once its commands are through.
    pub docker: bool,
    /// It shuts WSL down: nothing may start a distro again afterwards.
    pub shutdown: bool,
    /// Drives its commands work on: (volume, root), their free space is read at the end.
    pub drives: Vec<(usize, String)>,
}

impl std::fmt::Debug for Window {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Window").field("dir", &self.dir).field("cmds", &self.cmds).finish()
    }
}

/// What is known of a window's commands.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    /// (command, how it stands)
    pub cmds: Vec<(usize, CmdState)>,
    /// Sizes measured inside WSL: (place, before, after).
    pub places: Vec<(usize, Option<u64>, Option<u64>)>,
    pub docker: Option<DockerDf>,
    /// (volume, free bytes) at the end.
    pub free: Vec<(usize, u64)>,
    /// Nothing more will come: the commands ended or the window is gone.
    pub over: bool,
}

/// A result file.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Mark {
    at: Option<i64>,
    ok: Option<bool>,
    code: Option<i64>,
    error: Option<String>,
    kb: Option<u64>,
}

/// Exit code of a program that succeeded but asks for a restart (DISM, installers).
const RESTART_NEEDED: i64 = 3010;
/// Longest error text kept of a command.
const MAX_ERROR: usize = 400;

fn mark(dir: &Path, name: &str) -> Option<Mark> {
    let b = std::fs::read(dir.join(format!("{name}.json"))).ok()?;
    let s = String::from_utf8_lossy(&b);
    // Windows PowerShell writes a byte order mark
    serde_json::from_str(s.trim_start_matches('\u{FEFF}').trim()).ok()
}

fn cmd_state(dir: &Path, i: usize) -> CmdState {
    let began = mark(dir, &format!("{i}.start")).and_then(|m| m.at);
    let Some(m) = mark(dir, &format!("{i}.end")) else {
        return CmdState { began, ..Default::default() };
    };
    let error = m.error.map(|e| e.trim().chars().take(MAX_ERROR).collect::<String>()).filter(|e| !e.is_empty());
    let bad_code = m.code.is_some_and(|c| c != 0 && c != RESTART_NEEDED);
    let restart = m.code == Some(RESTART_NEEDED) && error.is_none();
    let failed = bad_code || error.is_some() || (m.ok == Some(false) && !restart);
    CmdState { outcome: if failed { Outcome::Failed } else { Outcome::Done }, exit: m.code, error, began, ended: m.at }
}

/// What the result files in `dir` say about commands `cmds` and places `linux`.
fn read(dir: &Path, cmds: &[usize], linux: &[usize]) -> Seen {
    let size = |i: usize, when: &str| mark(dir, &format!("p{i}.{when}")).and_then(|m| m.kb).map(|k| k * 1024);
    Seen {
        cmds: cmds.iter().map(|&i| (i, cmd_state(dir, i))).collect(),
        places: linux.iter().map(|&i| (i, size(i, "before"), size(i, "after"))).collect(),
        docker: std::fs::read_to_string(dir.join("docker.txt")).ok().and_then(|s| platform::parse_docker_df(s.trim_start_matches('\u{FEFF}'))),
        ..Default::default()
    }
}

/// How long `watch` waits for what.
struct Waits {
    poll: Duration,
    /// For the script's first sign of life (it never ran: blocked by a policy, unreadable).
    open: Duration,
    /// For the script's last word once every command has ended and its places are measured.
    close: Duration,
    /// For anything new, when Windows gave no handle to see the window end by.
    silent: Duration,
}

const WAITS: Waits = Waits { poll: Duration::from_millis(400), open: Duration::from_secs(180), close: Duration::from_secs(10), silent: Duration::from_secs(2 * 3600) };

/// Follows window `w`, telling what changed, until its commands ended or it is
/// gone: what has no result then stays unknown. Its files are removed.
pub fn watch(w: &Window, tell: impl FnMut(Seen)) {
    let end = |s: &mut Seen| {
        #[cfg(windows)]
        s.free.extend(w.drives.iter().filter_map(|(v, root)| Some((*v, strata_core::win::volume_info(root)?.free))));
        // the figures as they are now, unless the script read them before a shutdown
        if w.docker && s.docker.is_none() && !w.shutdown {
            s.docker = platform::docker_df();
        }
    };
    follow(&w.dir, &w.cmds, &w.linux, &|| w.child.exited(), &WAITS, end, tell);
    let _ = std::fs::remove_dir_all(&w.dir);
}

/// `exited`: None while it cannot be told, else the exit code once the window is gone.
fn follow(dir: &Path, cmds: &[usize], linux: &[usize], exited: &dyn Fn() -> Option<Option<u32>>, waits: &Waits, end: impl Fn(&mut Seen), mut tell: impl FnMut(Seen)) {
    let started = Instant::now();
    let (mut last, mut changed) = (Seen::default(), Instant::now());
    loop {
        // looked at before the files: what a window wrote before it ended is seen
        let gone = exited();
        let mut s = read(dir, cmds, linux);
        let (open, closed) = (dir.join("open.json").exists(), dir.join("closed.json").exists());
        if s != last {
            (last, changed) = (s.clone(), Instant::now());
            if !closed {
                tell(s.clone());
            }
        }
        let ended = s.cmds.iter().all(|c| c.1.outcome != Outcome::Unknown);
        // (sizing up a big folder inside WSL afterwards can take minutes)
        let measured = linux.iter().all(|i| dir.join(format!("p{i}.after.json")).exists());
        s.over = closed
            || matches!(gone, Some(Some(_)))
            || (ended && measured && changed.elapsed() >= waits.close)
            || (!open && started.elapsed() >= waits.open)
            || (gone.is_none() && changed.elapsed() >= waits.silent);
        if s.over {
            // the shell or the distro did not even start (closing the window by hand is no failure)
            if let Some(Some(code)) = gone.filter(|c| !open && !closed && c.is_some_and(|c| c != 0 && c != CLOSED_BY_HAND)) {
                for (_, c) in s.cmds.iter_mut().filter(|c| c.1.outcome == Outcome::Unknown) {
                    (c.outcome, c.exit, c.error) = (Outcome::Failed, Some(code as i32 as i64), Some("the window ended before the command could start".into()));
                }
            }
            end(&mut s);
            tell(s);
            return;
        }
        std::thread::sleep(waits.poll);
    }
}

/// STATUS_CONTROL_C_EXIT: how a console program ends when its window is closed.
const CLOSED_BY_HAND: u32 = 0xC000_013A;

/// A new folder for the result files of window `n` of run `id`. Folders left
/// behind (Strata was closed before its windows) go once they are days old.
pub fn result_dir(id: &str, n: usize) -> Result<PathBuf, String> {
    let base = platform::data_dir().join("commands");
    for e in std::fs::read_dir(&base).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().unwrap_or_default() > Duration::from_secs(3 * 86400));
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    let dir = base.join(format!("{id}-{n}"));
    std::fs::create_dir_all(&dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Writes a script for bash into `dir`, returning its name.
pub fn write_script(dir: &Path, n: usize, text: &str) -> Result<String, String> {
    let name = format!("run-{n}.sh");
    std::fs::write(dir.join(&name), text).map_err(|e| e.to_string())?;
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("strata-cmdrun-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn put(dir: &Path, name: &str, json: &str) {
        std::fs::write(dir.join(format!("{name}.json")), json).unwrap();
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    const FAST: Waits = Waits { poll: Duration::from_millis(2), open: Duration::from_millis(60), close: Duration::from_millis(60), silent: Duration::from_millis(120) };

    /// Follows a window that `exited` tells about, returning everything told.
    fn told(dir: &Path, exited: impl Fn() -> Option<Option<u32>>) -> Vec<Seen> {
        let mut out = Vec::new();
        follow(dir, &[0, 1], &[4], &exited, &FAST, |s| s.free.push((7, GB)), |s| out.push(s));
        out
    }

    fn outcomes(s: &Seen) -> Vec<Outcome> {
        s.cmds.iter().map(|c| c.1.outcome).collect()
    }

    #[test]
    fn result_files_tell_how_a_command_ended() {
        let d = temp("files");
        let end = |json: &str| {
            put(&d, "0.end", json);
            cmd_state(&d, 0)
        };
        assert_eq!(cmd_state(&d, 0), CmdState::default());
        put(&d, "0.start", "{\"at\":100}");
        assert_eq!(cmd_state(&d, 0), CmdState { began: Some(100), ..Default::default() });
        // bash: the exit code
        assert_eq!(end("{\"code\":0,\"at\":160}"), CmdState { outcome: Outcome::Done, exit: Some(0), error: None, began: Some(100), ended: Some(160) });
        assert_eq!(end("{\"code\":2,\"at\":160}").why(), "exit code 2");
        // PowerShell: with a byte order mark; no program ran, or an error stopped it
        assert_eq!(end("\u{FEFF}{\"error\":null,\"ok\":true,\"code\":null,\"at\":160}\r\n").outcome, Outcome::Done);
        let s = end("{\"error\":\"The term 'npm' is not recognized\",\"ok\":false,\"code\":null,\"at\":160}");
        assert_eq!((s.outcome, s.why().as_str()), (Outcome::Failed, "The term 'npm' is not recognized"));
        // DISM is done, a restart finishes it
        assert_eq!(end("{\"error\":null,\"ok\":false,\"code\":3010,\"at\":1}").outcome, Outcome::Done);
        assert_eq!(end("{\"error\":null,\"ok\":false,\"code\":-2147024891,\"at\":1}").why(), "exit code 0x80070005");
        // half a file is no result
        assert_eq!(end("{\"code\":").outcome, Outcome::Unknown);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_window_is_followed_to_its_last_word() {
        let d = temp("follow");
        for (n, j) in [("open", "{}"), ("0.start", "{\"at\":1}"), ("0.end", "{\"code\":0,\"at\":2}"), ("p4.before", "{\"kb\":2048}")] {
            put(&d, n, j);
        }
        let mut n = 0;
        let mut out = Vec::new();
        // the second command ends while it is watched; the window itself stays open
        follow(
            &d,
            &[0, 1],
            &[4],
            &|| Some(None),
            &FAST,
            |s| s.free.push((7, GB)),
            |s| {
                n += 1;
                if n == 1 {
                    put(&d, "1.start", "{\"at\":3}");
                    put(&d, "1.end", "{\"code\":1,\"at\":4}");
                    put(&d, "p4.after", "{\"kb\":1024}");
                    put(&d, "closed", "{}");
                }
                out.push(s);
            },
        );
        assert!(!out[0].over && outcomes(&out[0]) == [Outcome::Done, Outcome::Unknown] && out[0].free.is_empty());
        let last = out.last().unwrap();
        assert!(last.over);
        assert_eq!(outcomes(last), [Outcome::Done, Outcome::Failed]);
        assert_eq!((&last.places, &last.free), (&vec![(4, Some(2 << 20), Some(1 << 20))], &vec![(7, GB)]));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_size_still_being_measured_is_waited_for() {
        let d = temp("measuring");
        for (n, j) in [("open", "{}"), ("0.end", "{\"code\":0}"), ("1.end", "{\"code\":0}"), ("p4.before", "{\"kb\":2048}")] {
            put(&d, n, j);
        }
        // measured long after the commands ended; the last word never comes
        let t0 = Instant::now();
        let s = told(&d, || {
            if t0.elapsed() > FAST.close * 4 && !d.join("p4.after.json").exists() {
                put(&d, "p4.after", "{\"kb\":1024}");
            }
            Some(None)
        });
        let last = s.last().unwrap();
        assert!(last.over && last.places == [(4, Some(2 << 20), Some(1 << 20))]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn nothing_waits_forever() {
        // the window is closed while a command runs: unknown, at once
        let d = temp("closed");
        put(&d, "open", "{}");
        put(&d, "0.start", "{\"at\":1}");
        let t0 = Instant::now();
        let s = told(&d, || Some(Some(CLOSED_BY_HAND)));
        assert!(s.last().unwrap().over && t0.elapsed() < ms(50));
        assert_eq!(outcomes(s.last().unwrap()), [Outcome::Unknown; 2]);
        // even with an exit code of its own (another program ended it)
        assert_eq!(outcomes(told(&d, || Some(Some(1))).last().unwrap()), [Outcome::Unknown; 2]);
        // the distro did not start: its commands never ran
        let d2 = temp("never");
        let s = told(&d2, || Some(Some(u32::MAX))).pop().unwrap();
        assert_eq!((outcomes(&s), s.cmds[0].1.exit), (vec![Outcome::Failed; 2], Some(-1)));
        assert_eq!(outcomes(&told(&d2, || Some(Some(CLOSED_BY_HAND))).pop().unwrap()), [Outcome::Unknown; 2]);
        // the script never ran though its window is open (a policy blocks it)
        let s = told(&d2, || Some(None)).pop().unwrap();
        assert!(s.over && outcomes(&s) == [Outcome::Unknown; 2]);
        // no handle to see the window by, and nothing new
        assert!(told(&d, || None).pop().unwrap().over);
        for d in [d, d2] {
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}
