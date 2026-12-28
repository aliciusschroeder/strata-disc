//! Cleanup history: what each run removed, how much space it freed and how
//! long it took, how its commands ended and what they freed, kept as JSON
//! lines in the data folder; the totals, the text summary, the diagnostics
//! export and the saving of JSON files next to it.

use crate::state::{CleanEntry, CleanPlan, Dest, PlanKind, ScanState, VolKind};
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use strata_core::diag::Cause;
use strata_core::fmt;
use strata_core::helperlog;
use strata_core::insights::{DockerDf, Safety};

/// Runs kept in the history file, at most, and its size.
const KEEP_RUNS: usize = 300;
const KEEP_BYTES: usize = 4 << 20;
/// Errors kept per entry; the rest are only counted.
const KEEP_ERRORS: usize = 40;

/// What the diagnostics export holds, for its buttons.
pub const DIAG_TIP: &str = "Saves a JSON file for a bug report: how each drive was scanned and what could not be read, every cleanup in detail \
     (paths, sizes, errors, how its commands ended), the app version, Windows version, settings, and for WSL each distro's release, scan result and last \
     error output. User names are replaced unless turned off in Settings. No passwords, tokens or environment variables.";

/// Version of the diagnostics file's layout, for the tools that read it (files without one are older).
const SCHEMA: u32 = 1;

/// Fields that hold Strata's or Windows' own words, never a name: left alone
/// when names are replaced, or a user called "done" would garble them.
pub(crate) const OWN_WORDS: &[&str] = &[
    "app",
    "version",
    "os",
    "kind",
    "state",
    "status",
    "mode",
    "dest",
    "step",
    "scan_method",
    "fs",
    "theme",
    "color_mode",
    "wsl_cards",
    "not_read",
    "release",
    "ended_by",
    "helper_version",
    "outcome",
    "ticked",
    "safety",
    "insight",
];

/// A history snapshot that could not be saved.
#[derive(Clone, Debug, Serialize)]
pub struct SnapshotError {
    /// When (Unix seconds), and the tab it was of.
    pub at: i64,
    pub volume: String,
    #[serde(flatten)]
    pub cause: Cause,
}

/// One executed cleanup plan.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Run {
    /// Tells the run apart: how its commands ended arrives after it was
    /// written. Empty in runs of earlier versions.
    pub id: String,
    /// Start and end (Unix seconds) and how long it took.
    pub started: i64,
    pub ended: i64,
    pub ms: u64,
    pub title: String,
    /// "insights", "delete" or "command".
    pub kind: String,
    /// Windows files deleted outright instead of recycled.
    pub permanent: bool,
    pub cancelled: bool,
    /// Stopped because Strata was closed while it ran.
    pub closed: bool,
    pub elevated: bool,
    /// Simulated on the demo data (kept in memory only).
    pub demo: bool,
    pub version: String,
    pub volumes: Vec<VolRec>,
    /// The ticked entries.
    pub entries: Vec<EntryRec>,
    /// Entries left unticked in the dialog.
    pub unticked: usize,
    /// The commands, then the compactions.
    pub commands: Vec<CmdRec>,
    /// What the places they work on held before and after.
    pub places: Vec<PlaceRec>,
    /// Docker's figures around them, when Docker's data disk is among the places.
    pub docker: Option<DockerRec>,
    /// Distros whose disks were to be compacted, and those whose compaction started.
    pub compact_asked: Vec<String>,
    pub compacting: Vec<String>,
    /// Errors that belong to no entry (commands, compaction).
    pub errors: Vec<ErrRec>,
    /// Freed on Windows, moved to the Recycle Bin, freed inside WSL disks.
    pub freed: u64,
    pub recycled: u64,
    pub wsl: u64,
    /// Files and folders to delete, and how many were removed.
    pub items: usize,
    pub items_removed: usize,
}

/// A volume the run deleted on or its commands work on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VolRec {
    pub name: String,
    pub label: String,
    pub fs: String,
    pub root: String,
    pub total: u64,
    pub free_before: Option<u64>,
    pub free_after: Option<u64>,
    /// Free space right before the first command started and once the last one ended.
    pub commands_free_before: Option<u64>,
    pub commands_free_after: Option<u64>,
    /// Index of the volume in the app (not stored).
    #[serde(skip)]
    pub vol: usize,
    /// Free space can be asked from Windows (a drive, not demo data).
    #[serde(skip)]
    pub live: bool,
}

/// What became of one entry of the plan.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EntryRec {
    pub label: String,
    /// Insight the entry came from (empty for manual deletes).
    pub group: String,
    /// The insight's id and safety level, and the rule that found the item
    /// (empty for what the analysis finds by itself).
    pub insight: String,
    pub safety: Option<Safety>,
    pub rule: String,
    pub ticked: Option<Ticked>,
    pub path: String,
    pub distro: Option<String>,
    pub linux: Option<String>,
    /// "delete", "contents", "older than N days" or "command".
    pub mode: String,
    pub cmd: Option<String>,
    /// Its command's place in `Run::commands`.
    pub command: Option<usize>,
    pub admin: bool,
    pub danger: Option<String>,
    /// Bytes the dialog showed, and what actually went.
    pub planned: u64,
    pub bytes: u64,
    pub dest: Option<Dest>,
    /// Files and folders it came to, removed, already gone, and files in them as scanned.
    pub targets: usize,
    pub removed: usize,
    pub gone: usize,
    pub files: u64,
    /// When its first item started (ms into the run) and how long until its last was done.
    pub start_ms: u64,
    pub ms: u64,
    pub status: Status,
    /// Removed as part of this other entry (it lies inside it).
    pub within: Option<String>,
    pub errors: Vec<ErrRec>,
    /// Errors beyond the ones kept.
    pub more_errors: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Done,
    /// Some of it went, or it was stopped half-way.
    Partial,
    /// Nothing of it went.
    Failed,
    /// Not started (stopped before).
    NotRun,
    /// A command that was started; how it ended is not known (yet).
    Unknown,
}

/// Who ticked an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ticked {
    /// The analysis suggests it.
    Default,
    User,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ErrRec {
    pub path: String,
    pub msg: String,
    /// OS error code, when the message carries one.
    pub code: Option<i64>,
    /// The programs that hold it open.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub programs: Vec<String>,
}

impl ErrRec {
    pub fn new(path: &str, msg: &str) -> Self {
        ErrRec { path: path.to_string(), msg: msg.to_string(), code: code_of(msg), programs: Vec::new() }
    }

    /// The message, with the programs that hold the file.
    pub fn text(&self) -> String {
        match self.programs.as_slice() {
            [] => self.msg.clone(),
            p => format!("{} \u{2014} in use by {}", self.msg, p.join(", ")),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CmdRec {
    pub text: String,
    pub shell: String,
    pub admin: bool,
    /// Compacts this distro's disk (`text` is the disk file).
    pub compact: Option<String>,
    pub started: bool,
    #[serde(flatten)]
    pub state: CmdState,
}

/// How a command stands.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CmdState {
    pub outcome: Outcome,
    /// Exit code of the last program it ran.
    pub exit: Option<i64>,
    /// PowerShell's error, when it stopped at one.
    pub error: Option<String>,
    /// Start and end (Unix seconds).
    pub began: Option<i64>,
    pub ended: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Its window or Strata was closed before it ended, it cannot be followed
    /// (links), or it still runs.
    #[default]
    Unknown,
    Done,
    Failed,
}

impl CmdRec {
    /// Opens another app, which cannot be followed.
    pub fn link(&self) -> bool {
        self.shell == "url"
    }

    /// What it is, on one line.
    pub fn title(&self) -> String {
        const MAX: usize = 140;
        match &self.compact {
            Some(d) => format!("compact the {d} disk"),
            None if self.text.chars().count() > MAX => format!("{}\u{2026}", self.text.chars().take(MAX).collect::<String>()),
            None => self.text.clone(),
        }
    }
}

impl CmdState {
    /// "exit code 1", "exit code 0x80070005", else the error.
    pub fn why(&self) -> String {
        match (self.exit.filter(|&c| c != 0), &self.error) {
            (Some(c), _) if (0..=0xFFFF).contains(&c) => format!("exit code {c}"),
            (Some(c), _) => format!("exit code 0x{:08X}", c as u32),
            (None, Some(e)) => e.clone(),
            (None, None) => "an error in PowerShell".into(),
        }
    }
}

/// A place commands of the run work on. Several commands on one place share
/// what it lost: nobody can tell each one's part.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaceRec {
    pub path: String,
    pub name: String,
    /// Inside this distro: what it lost is free in the distro's disk, not on Windows.
    pub distro: Option<String>,
    /// A virtual disk file: it gives back to Windows what was freed inside before.
    pub disk: bool,
    /// Its commands (indexes in `Run::commands`).
    pub commands: Vec<usize>,
    /// Right before the first of them started, once the last one ended, and the difference.
    pub before: Option<u64>,
    pub after: Option<u64>,
    pub freed: Option<i64>,
    /// The volume in the app, its path inside the distro, whether it is Docker's data disk (not stored).
    #[serde(skip)]
    pub vol: usize,
    #[serde(skip)]
    pub linux: Option<String>,
    #[serde(skip)]
    pub docker: bool,
}

impl PlaceRec {
    /// Sets the size after the commands.
    pub fn set_after(&mut self, after: u64) {
        self.after = Some(after);
        self.freed = self.before.map(|b| b as i64 - after as i64);
    }
    /// Bytes it lost (none when it grew or was not measured).
    fn lost(&self) -> u64 {
        self.freed.map_or(0, |f| f.max(0) as u64)
    }
}

/// `docker system df` around the commands.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DockerRec {
    pub before: Option<DockerDf>,
    pub after: Option<DockerDf>,
}

impl DockerRec {
    /// Bytes freed inside Docker's data disk.
    pub fn freed(&self) -> u64 {
        match (&self.before, &self.after) {
            (Some(b), Some(a)) => b.total().saturating_sub(a.total()),
            _ => 0,
        }
    }
}

impl EntryRec {
    pub fn add_error(&mut self, e: ErrRec) {
        if self.errors.len() < KEEP_ERRORS {
            self.errors.push(e);
        } else {
            self.more_errors += 1;
        }
    }
    pub fn error_count(&self) -> usize {
        self.errors.len() + self.more_errors
    }
}

impl Run {
    /// Errors, the commands that failed among them.
    pub fn error_count(&self) -> usize {
        self.errors.len() + self.entries.iter().map(|e| e.error_count()).sum::<usize>() + self.commands.iter().filter(|c| c.state.outcome == Outcome::Failed).count()
    }
    /// Freed on Windows: deleted, or by its commands.
    pub fn freed_windows(&self) -> u64 {
        self.freed + self.places.iter().filter(|p| p.distro.is_none()).map(|p| p.lost()).sum::<u64>()
    }
    /// Freed inside WSL and Docker disks: deleted, or by its commands.
    pub fn freed_inside(&self) -> u64 {
        self.wsl + self.places.iter().filter(|p| p.distro.is_some()).map(|p| p.lost()).sum::<u64>() + self.docker.as_ref().map_or(0, |d| d.freed())
    }
    /// What the run cleaned. A disk compacted gives back what was freed inside
    /// it: that counts once.
    pub fn total(&self) -> u64 {
        let disks: u64 = self.places.iter().filter(|p| p.disk).map(|p| p.lost()).sum();
        self.freed_windows() - disks + self.recycled + self.freed_inside().max(disks)
    }

    /// Takes in what a window's result files say: how its commands ended, for
    /// their entries too, and what it measured.
    pub fn take(&mut self, seen: &crate::cmdrun::Seen) {
        for (i, st) in &seen.cmds {
            let Some(c) = self.commands.get_mut(*i) else { continue };
            c.state = st.clone();
            let status = match st.outcome {
                Outcome::Done => Status::Done,
                Outcome::Failed => Status::Failed,
                Outcome::Unknown => Status::Unknown,
            };
            for e in self.entries.iter_mut().filter(|e| e.command == Some(*i)) {
                e.status = status;
            }
        }
        for &(i, before, after) in &seen.places {
            let Some(p) = self.places.get_mut(i) else { continue };
            // (two windows may work on one place: the first one's before, the last one's after)
            p.before = p.before.or(before);
            if let Some(a) = after {
                p.set_after(a);
            }
        }
        if let (Some(d), Some(df)) = (self.docker.as_mut(), &seen.docker) {
            d.after = Some(df.clone());
        }
        for &(vol, free) in &seen.free {
            for v in self.volumes.iter_mut().filter(|v| v.vol == vol) {
                v.commands_free_after = Some(free);
            }
        }
    }
}

/// An id no other run has, also not one of another Strata.
pub fn new_id() -> String {
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    format!("{ms:x}-{:x}-{:x}", std::process::id(), SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

/// How a line about a run's commands is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Good,
    Bad,
}

/// Commands and places of a run something is still expected of.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Live {
    pub cmds: Vec<usize>,
    pub places: Vec<usize>,
}

/// What a run's commands did, line by line: how each ended, what the places
/// they work on held before and after, Docker's figures.
pub fn command_lines(r: &Run, live: &Live) -> Vec<(String, Tone)> {
    let mut out = Vec::new();
    for (i, c) in r.commands.iter().enumerate() {
        let t = c.title();
        out.push(match c.state.outcome {
            _ if !c.started => (format!("Not started: {t}"), Tone::Plain),
            _ if r.demo => (format!("Not run (demo): {t}"), Tone::Plain),
            Outcome::Done => {
                let secs = |s: i64| if s < 60 { format!(" in {} s", s.max(0)) } else { format!(" in {}", fmt::duration_ms(s as u64 * 1000)) };
                let took = c.state.began.zip(c.state.ended).map(|(a, b)| secs(b - a)).unwrap_or_default();
                (format!("Finished{took}: {t}"), Tone::Good)
            }
            Outcome::Failed => {
                let why = c.state.why();
                // the exit code first, then what PowerShell said
                let more = c.state.error.as_ref().filter(|e| **e != why).map(|e| format!(" \u{2014} {e}")).unwrap_or_default();
                (format!("Failed ({why}): {t}{more}"), Tone::Bad)
            }
            Outcome::Unknown if live.cmds.contains(&i) => (format!("{}: {t}", if c.state.began.is_some() { "Running" } else { "Waiting" }), Tone::Plain),
            Outcome::Unknown if c.link() => (format!("Opened: {t}"), Tone::Plain),
            Outcome::Unknown => (format!("Started, outcome unknown: {t}"), Tone::Plain),
        });
    }
    for (i, p) in r.places.iter().enumerate() {
        let at = p.distro.as_ref().map(|d| format!(" inside {d}")).unwrap_or_default();
        match (p.before, p.after) {
            (Some(b), Some(a)) => {
                let change = if a == b { format!("no change, {}", fmt::size(a)) } else { format!("{} → {} ({})", fmt::size(b), fmt::size(a), fmt::delta(a as i64 - b as i64)) };
                let shared = if p.commands.len() > 1 { format!(" · by {} commands together", p.commands.len()) } else { String::new() };
                let side = if p.disk && a < b { " given back to Windows" } else { "" };
                out.push((format!("{}{at}: {change}{side}{shared}", p.name), if a < b { Tone::Good } else { Tone::Plain }));
            }
            _ if live.places.contains(&i) => out.push((format!("{}{at}: being scanned again", p.name), Tone::Plain)),
            _ => {}
        }
    }
    if let Some(DockerRec { before: Some(b), after: Some(a) }) = &r.docker {
        let freed = b.total().saturating_sub(a.total());
        out.push((
            format!("Docker's reclaimable data: {} → {}, {} freed inside its disk", fmt::size(b.reclaimable()), fmt::size(a.reclaimable()), fmt::size(freed)),
            if freed > 0 { Tone::Good } else { Tone::Plain },
        ));
    }
    out
}

/// How a command entry of a run ended, for its row.
pub fn command_state(r: &Run, e: &EntryRec, live: &Live) -> String {
    let c = e.command.and_then(|i| Some((i, r.commands.get(i)?)));
    match (e.status, c) {
        (Status::Failed, Some((_, c))) if c.state.outcome == Outcome::Failed => {
            format!("failed · {}", if c.state.exit.is_some_and(|x| x != 0) { c.state.why() } else { "error".into() })
        }
        (Status::Failed, _) => "failed · command".into(),
        (Status::NotRun, _) => "not done · command".into(),
        (Status::Partial, _) => "partly · command".into(),
        (Status::Unknown, Some((i, c))) if live.cmds.contains(&i) => if c.state.began.is_some() { "command running" } else { "command waiting" }.into(),
        (Status::Unknown, Some((_, c))) if c.link() => "opened".into(),
        (Status::Unknown, _) => "command · outcome unknown".into(),
        (Status::Done, _) => "command".into(),
    }
}

/// Why an entry was in its cleanup: the insight, its safety level, the rule
/// that found it, and who ticked it. Empty for manual deletes and old runs.
pub fn entry_origin(e: &EntryRec) -> String {
    let mut out = Vec::new();
    if !e.insight.is_empty() {
        let level = e.safety.map(|s| format!(" · {}", s.label())).unwrap_or_default();
        out.push(format!("{} ({}){level}", if e.group.is_empty() { "Insight" } else { &e.group }, e.insight));
        if !e.rule.is_empty() {
            out.push(format!("Rule: {}", e.rule));
        }
        out.extend(e.ticked.map(|t| if t == Ticked::Default { "Suggested, ticked by default".to_string() } else { "Ticked by you".to_string() }));
    }
    out.join("\n")
}

/// The OS error code in a message: "… (os error 5)" or an HRESULT "0x80070005".
pub fn code_of(msg: &str) -> Option<i64> {
    if let Some(i) = msg.find("(os error ") {
        let rest = &msg[i + 10..];
        return rest[..rest.find(')')?].trim().parse().ok();
    }
    let i = msg.find("0x")?;
    let hex: String = msg[i + 2..].chars().take_while(|c| c.is_ascii_hexdigit()).collect();
    (hex.len() == 8).then(|| i64::from_str_radix(&hex, 16).ok()).flatten()
}

/// Lifetime totals over all runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Totals {
    pub runs: usize,
    pub freed: u64,
    pub recycled: u64,
    pub wsl: u64,
    pub items: usize,
    pub ms: u64,
    pub errors: usize,
    pub cancelled: usize,
}

pub fn totals(runs: &[Run]) -> Totals {
    let mut t = Totals { runs: runs.len(), ..Default::default() };
    for r in runs {
        t.freed += r.freed_windows();
        t.recycled += r.recycled;
        t.wsl += r.freed_inside();
        t.items += r.items_removed;
        t.ms += r.ms;
        t.errors += r.error_count();
        t.cancelled += r.cancelled as usize;
    }
    t
}

pub fn path() -> PathBuf {
    crate::platform::data_dir().join("cleanups.jsonl")
}

/// The lines of a history file: none when there is no file yet, an error
/// when it is there but cannot be read (it is then left alone). A damaged
/// byte costs its line, not the file.
fn read_lines(p: &Path) -> std::io::Result<Vec<String>> {
    match std::fs::read(p) {
        Ok(b) => Ok(String::from_utf8_lossy(&b).lines().filter(|l| !l.trim().is_empty()).map(String::from).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// The runs in a history file, oldest first; unreadable lines are skipped.
pub fn load(p: &Path) -> std::io::Result<Vec<Run>> {
    Ok(read_lines(p)?.iter().filter_map(|l| serde_json::from_str(l).ok()).collect())
}

/// Writes a run to the history file: over the one with its id (how its
/// commands ended arrives later), else at the end, dropping the oldest beyond
/// what is kept. A file that is there but cannot be read is not written over.
pub fn put(p: &Path, run: &Run) -> std::io::Result<()> {
    // one writer at a time, so two runs saved together both stay
    static WRITING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let _w = WRITING.lock();
    let line = serde_json::to_string(run).map_err(std::io::Error::other)?;
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    // and one Strata at a time
    let _lock = FileLock::take(&p.with_extension("jsonl.lock"))?;
    let mut lines = read_lines(p)?;
    match lines.iter_mut().rev().find(|l| has_id(l, &run.id)) {
        Some(l) => *l = line,
        None => lines.push(line),
    }
    trim(&mut lines, KEEP_RUNS, KEEP_BYTES);
    // a whole new file, so a crash never leaves half a history; named per
    // process and write, so two Strata windows never share one
    let tmp = p.with_extension(format!("jsonl.{}-{}.tmp", std::process::id(), SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let r = std::fs::write(&tmp, lines.join("\n") + "\n").and_then(|_| std::fs::rename(&tmp, p));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// Whether a history line is the run `id`.
fn has_id(line: &str, id: &str) -> bool {
    #[derive(Deserialize)]
    struct Id {
        #[serde(default)]
        id: String,
    }
    !id.is_empty() && line.contains(id) && serde_json::from_str::<Id>(line).is_ok_and(|x| x.id == id)
}

/// A lock file held while the history is read and written again, so two
/// Strata windows never write over each other's runs. One left behind by a
/// Strata that ended while writing is taken over after half a minute.
struct FileLock(PathBuf);

impl FileLock {
    fn take(p: &Path) -> std::io::Result<FileLock> {
        let t0 = std::time::Instant::now();
        loop {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(p) {
                Ok(_) => return Ok(FileLock(p.to_path_buf())),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(p).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().unwrap_or_default().as_secs() > 30);
                    if stale {
                        let _ = std::fs::remove_file(p);
                    } else if t0.elapsed().as_secs() >= 3 {
                        return Err(std::io::Error::other("another Strata is writing the history"));
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Drops the oldest lines until at most `runs` remain within `bytes`; the newest always stays.
pub fn trim(lines: &mut Vec<String>, runs: usize, bytes: usize) {
    let mut size: usize = lines.iter().map(|l| l.len() + 1).sum();
    let mut drop = 0;
    while lines.len() - drop > 1 && (lines.len() - drop > runs || size > bytes) {
        size -= lines[drop].len() + 1;
        drop += 1;
    }
    lines.drain(..drop);
}

/// The history as the app holds it, and the state of its dialog.
#[derive(Default)]
pub struct History {
    /// The dialog is shown.
    pub open: bool,
    /// Runs, oldest first; read from disk the first time they are needed.
    runs: Option<Vec<Run>>,
    /// Runs opened up in the dialog, by (start, duration).
    pub expanded: FxHashSet<(i64, u64)>,
    /// Demo mode: runs stay in memory, the file is never read or written.
    pub demo: bool,
    /// Why the history file could not be read or written, if it could not.
    pub error: std::sync::Arc<parking_lot::Mutex<Option<String>>>,
    /// Runs being written to the file.
    writing: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Takes them to the thread that writes, one after another: a run's later state never loses to an earlier one.
    writer: Option<std::sync::mpsc::Sender<Run>>,
    /// Opened from Settings: closing the dialog goes back there.
    pub from_settings: bool,
}

impl History {
    pub fn new(demo: bool) -> Self {
        History { demo, ..Default::default() }
    }

    pub fn runs(&mut self) -> &[Run] {
        if self.runs.is_none() {
            let runs = if self.demo { Ok(Vec::new()) } else { load(&path()) };
            self.runs = Some(runs.unwrap_or_else(|e| {
                *self.error.lock() = Some(format!("The history file could not be read ({e}); it is left as it is."));
                Vec::new()
            }));
        }
        self.runs.as_deref().unwrap_or_default()
    }

    /// The runs and the set of runs opened up, for the dialog.
    pub fn parts(&mut self) -> (&[Run], &mut FxHashSet<(i64, u64)>) {
        self.runs();
        (self.runs.as_deref().unwrap_or_default(), &mut self.expanded)
    }

    /// Opens the dialog, with the latest run opened up when `latest` is set.
    pub fn show(&mut self, latest: bool) {
        self.open = true;
        if let Some(r) = self.runs().last().filter(|_| latest).map(|r| (r.started, r.ms)) {
            self.expanded.insert(r);
        }
    }

    pub fn add(&mut self, run: Run) {
        self.runs();
        self.write(&run);
        if let Some(v) = self.runs.as_mut() {
            v.push(run);
            let extra = v.len().saturating_sub(KEEP_RUNS);
            v.drain(..extra);
        }
    }

    /// The run `id`, when it is among those kept.
    pub fn run(&self, id: &str) -> Option<&Run> {
        self.runs.as_ref()?.iter().rev().find(|r| !id.is_empty() && r.id == id)
    }

    /// Changes the run `id`, here and in the file (only when `f` changed something).
    pub fn update(&mut self, id: &str, f: impl FnOnce(&mut Run)) {
        let Some(r) = self.runs.as_mut().and_then(|v| v.iter_mut().rev().find(|r| !id.is_empty() && r.id == id)) else {
            return;
        };
        let was = r.clone();
        f(r);
        if *r != was {
            let r = r.clone();
            self.write(&r);
        }
    }

    fn write(&mut self, run: &Run) {
        if self.demo || run.demo {
            return;
        }
        let writer = self.writer.get_or_insert_with(|| {
            let (tx, rx) = std::sync::mpsc::channel::<Run>();
            let (error, writing) = (self.error.clone(), self.writing.clone());
            std::thread::spawn(move || {
                for r in rx {
                    if let Err(e) = put(&path(), &r) {
                        *error.lock() = Some(format!("The last cleanup could not be written to the history file ({e}); the file was left as it is."));
                    }
                    writing.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                }
            });
            tx
        });
        self.writing.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if writer.send(run.clone()).is_err() {
            self.writing.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

impl History {
    /// Waits until the runs being written are in the file, at most until `until`.
    pub fn flush(&self, until: std::time::Instant) {
        while self.writing.load(std::sync::atomic::Ordering::SeqCst) > 0 && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

/// The record of a run that broke off with an internal error.
pub fn failed(job: &crate::cleanup::Job, why: &str) -> Run {
    let mut run = job.log.clone();
    run.id = new_id();
    (run.started, run.ended) = (fmt::now_secs(), fmt::now_secs());
    (run.demo, run.permanent, run.version) = (job.demo, job.permanent, env!("CARGO_PKG_VERSION").into());
    run.errors.push(ErrRec::new("cleanup", why));
    run
}

impl crate::app::StrataApp {
    /// What the history record of `plan` starts from: its title, kind and volumes.
    pub(crate) fn run_log(&self, plan: &CleanPlan) -> Run {
        let on: Vec<&CleanEntry> = plan.entries.iter().filter(|e| e.on).collect();
        let title = match (plan.kind, on.len()) {
            (PlanKind::Delete, 1) => format!("Delete \u{201c}{}\u{201d}", on[0].label),
            (PlanKind::Delete, n) if n > 1 => format!("Delete {n} items"),
            _ => plan.title.clone(),
        };
        let mut vols: Vec<usize> = plan.snap.keys().copied().chain(self.command_places(plan).iter().map(|p| p.vol)).collect();
        vols.sort_unstable();
        vols.dedup();
        let volumes = vols
            .into_iter()
            .filter_map(|vi| {
                let v = self.vols.get(vi)?;
                let info = plan.snap.get(&vi).map(|s| &s.1.info).or(v.tree.as_ref().map(|t| &t.info))?;
                // a scanned folder reports the free space of its drive
                let b = v.root_path.as_bytes();
                let live = v.kind != VolKind::Demo && b.len() >= 2 && b[1] == b':';
                Some(VolRec {
                    name: v.name.clone(),
                    label: v.title.clone(),
                    fs: info.fs.clone(),
                    root: match (&v.drive, live) {
                        (Some(d), _) => d.root.clone(),
                        (None, true) => format!("{}\\", &v.root_path[..2]),
                        _ => v.root_path.clone(),
                    },
                    total: info.total_bytes,
                    free_before: (v.kind == VolKind::Demo).then_some(info.free_bytes),
                    vol: vi,
                    live,
                    ..Default::default()
                })
            })
            .collect();
        let kind = match plan.kind {
            PlanKind::Insights => "insights",
            PlanKind::Delete => "delete",
            PlanKind::Command => "command",
        };
        Run { title, kind: kind.into(), volumes, ..Default::default() }
    }

    /// The volumes as the diagnostics and reports list them, names and paths as they are.
    pub(crate) fn volumes_json(&self) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        for v in self.vols.iter().filter(|v| !v.hidden) {
            let info = v.tree.as_ref().map(|t| &t.info);
            let diag = info.map(|i| &i.diag);
            let tree = v.tree.as_deref().filter(|t| !t.is_empty());
            // the scan's state is its latest one's; the rest is of the tree shown, which a failed rescan keeps
            let (state, error) = v.scan.told();
            let phases = diag.map(|d| d.phases).unwrap_or_default();
            let mut vol = serde_json::json!({
                "name": v.name,
                "title": v.title,
                "kind": format!("{:?}", v.kind),
                "root": v.root_path,
                "fs": info.map(|i| i.fs.clone()),
                // a scanned folder has no size of its own: null, not 0
                "total": info.map(|i| i.total_bytes).filter(|&b| b > 0),
                "free": v.drive.as_ref().map(|d| d.free).or(info.filter(|i| i.total_bytes > 0).map(|i| i.free_bytes)),
                "state": state,
                "error": error,
                "scan_method": info.map(|i| format!("{:?}", i.method)),
                "fallback": diag.and_then(|d| d.fallback.as_ref()),
                "scanned": v.tree.is_some(),
                "scan_ms": info.map(|i| i.scan_ms),
                "phases_ms": {
                    "read": phases.read,
                    "parse": phases.parse,
                    "assemble": phases.assemble,
                    "analysis": v.analysis.as_ref().map(|a| a.ms),
                    "duplicates": v.dupes.as_ref().map(|d| d.stats.ms),
                },
                "files": tree.map(|t| t.node(t.root).files),
                "nodes": tree.map(|t| t.len()),
                "unreadable": info.map(|i| i.errors),
                "unreadable_folders": diag.map(|d| &d.unread),
                "mft": diag.and_then(|d| d.mft.as_ref()),
                "wsl": v.wsl.iter().map(|s| s.distro.name.clone()).collect::<Vec<_>>(),
                "wsl_scans": v.wsl.iter().map(|s| {
                    let (state, error) = s.state.told();
                    let info = self.wsl_trees.get(&s.distro.name).map(|t| &t.info);
                    serde_json::json!({
                        "distro": s.distro.name,
                        "state": state,
                        "error": error,
                        "scan_ms": info.map(|i| i.scan_ms),
                        "unreadable": info.map(|i| i.errors),
                        "unreadable_folders": info.map(|i| &i.diag.unread),
                    })
                }).collect::<Vec<_>>(),
            });
            // drives only: nothing to compare a folder or a disk image with
            if let Some((i, c)) = info.and_then(|i| Some((i, i.check.as_ref()?))) {
                vol["size_check"] = c.json(i);
            }
            out.push(vol);
        }
        out
    }

    /// The WSL distros for the diagnostics: those registered, then any other
    /// the helper was started in (one removed or added since they were listed).
    fn distros_json(&self, log: &std::collections::BTreeMap<String, helperlog::Distro>) -> Vec<serde_json::Value> {
        let state = |n: &str| self.wsl_state.get(n).unwrap_or(&ScanState::Idle);
        let listed = self.distros.iter().map(|d| distro_json(serde_json::json!(d), state(&d.name), log.get(&d.name)));
        let others = log.iter().filter(|(n, _)| !self.distros.iter().any(|d| d.name == **n));
        listed.chain(others.map(|(n, l)| distro_json(serde_json::json!({ "name": n, "listed": false }), state(n), Some(l)))).collect()
    }

    /// Shows a file just saved in Explorer, copies its path and says so.
    pub(crate) fn saved(&mut self, what: &str, p: PathBuf) {
        let p = p.to_string_lossy().into_owned();
        crate::platform::show_in_explorer(&p);
        self.ctx.copy_text(p.clone());
        self.toast(format!("{what} saved; path copied: {p}"), true);
    }

    /// Writes the diagnostics bundle, shows it in Explorer and copies its path.
    pub(crate) fn export_diagnostics(&mut self) {
        match save_json("strata-diagnostics", &self.diagnostics()) {
            Ok(p) => self.saved("Diagnostics", p),
            Err(e) => self.toast(format!("Could not save the diagnostics: {e}"), false),
        }
    }

    /// The diagnostics bundle, every cleanup included.
    fn diagnostics(&mut self) -> serde_json::Value {
        let offset = utc_offset();
        let now = fmt::now_secs();
        let log = helperlog::distros();
        let machine = helperlog::MACHINE.lock().clone();
        let mut anon = self.anon();
        for t in self.wsl_trees.values() {
            anon.seed(t);
        }
        for h in log.values().filter_map(|d| d.info.as_ref()).flat_map(|i| &i.1.homes) {
            if let Some(u) = h.strip_prefix("/home/") {
                anon.learn(u);
            }
        }
        // read first: it is what sets `history_error`
        let runs = self.cleanlog.runs();
        let (totals, runs) = (totals(runs), serde_json::json!(runs));
        let mut doc = serde_json::json!({
            "app": "Strata",
            "version": env!("CARGO_PKG_VERSION"),
            "schema": SCHEMA,
            "exported_at": now,
            "exported_local": when(now, offset),
            "utc_offset_min": offset,
            "anonymized": anon.on,
            "os": os_info(),
            "elevated": self.elevated,
            "demo": self.demo,
            "data_dir": crate::platform::data_dir(),
            "history_file": path(),
            "history_error": *self.cleanlog.error.lock(),
            "snapshot_error": *self.snapshot_error.lock(),
            "settings": &self.settings,
            // null: not asked, or no answer yet
            "wsl_version": machine.wsl,
            "docker_system_df": machine.docker,
            "wsl_distros": self.distros_json(&log),
            "volumes": self.volumes_json(),
            "totals": totals,
            "runs": runs,
        });
        // names are replaced in the finished document, so no field can be forgotten
        anon.json(&mut doc, OWN_WORDS);
        doc
    }
}

/// What the diagnostics say about a distro: `base` (how it is registered)
/// with its scan, what the helper told about it and the helper's calls.
fn distro_json(mut base: serde_json::Value, state: &ScanState, log: Option<&helperlog::Distro>) -> serde_json::Value {
    let (name, error, running_ms) = match state {
        ScanState::Idle => ("idle", None, None),
        ScanState::Scanning { started, .. } => ("scanning", None, Some(started.elapsed().as_millis() as u64)),
        ScanState::Done => ("done", None, None),
        ScanState::Failed(e) => ("failed", Some(e), None),
    };
    let info = log.and_then(|l| l.info.as_ref());
    base["scan"] = serde_json::json!({
        "state": name,
        "error": error,
        "running_ms": running_ms,
        // of the last scan that worked
        "scanned_at": info.map(|i| i.0),
        "scan_ms": info.map(|i| i.1.scan_ms),
        "files": info.map(|i| i.1.files),
        "nodes": info.map(|i| i.1.nodes),
        "unreadable_folders": info.map(|i| i.1.errors),
    });
    base["inside"] = info.map_or(serde_json::Value::Null, |(_, i)| {
        serde_json::json!({
            "release": i.os_name,
            "kernel": i.kernel,
            "fs": i.fs_type,
            "fs_source": i.fs_source,
            "total": i.total_bytes,
            "free": i.free_bytes,
            "available": i.avail_bytes,
            "used": i.used_bytes,
            "mounts": i.mounts,
            // their names are user names
            "homes": i.homes.len(),
            "docker": i.has_docker,
            "systemd": i.has_systemd,
            "fstrim_timer": i.fstrim_timer,
            "helper_version": i.helper_version,
        })
    });
    base["helper_calls"] = log.map_or(serde_json::Value::Null, |l| serde_json::json!({ "scan": l.scan, "rescan": l.rescan, "delete": l.delete, "hash": l.hash }));
    base
}

/// "2026-10-20 14:32" in local time (`offset`: minutes ahead of UTC).
pub fn when(secs: i64, offset: i64) -> String {
    let m = (secs / 60 + offset).max(0);
    format!("{} {:02}:{:02}", fmt::date(m as u32), m / 60 % 24, m % 60)
}

/// Minutes local time is ahead of UTC.
pub fn utc_offset() -> i64 {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
        let (l, u) = (GetLocalTime(), GetSystemTime());
        let mut d = (l.wHour as i64 * 60 + l.wMinute as i64) - (u.wHour as i64 * 60 + u.wMinute as i64);
        if l.wDay != u.wDay {
            d += if d < 0 { 1440 } else { -1440 };
        }
        d
    }
    #[cfg(not(windows))]
    {
        0
    }
}

pub fn dest_name(d: Option<Dest>) -> &'static str {
    match d {
        Some(Dest::Freed) => "freed",
        Some(Dest::Recycled) => "Recycle Bin",
        Some(Dest::InsideWsl) => "inside WSL",
        Some(Dest::Gone) => "already gone",
        None => "",
    }
}

/// Plain-text summary: lifetime totals, then the latest runs.
pub fn summary(runs: &[Run], offset: i64) -> String {
    let t = totals(runs);
    let mut s = format!(
        "Strata cleanup history: {} · {} freed, {} to the Recycle Bin, {} inside WSL · {} · {} in all\n",
        fmt::count_of(t.runs as u64, "run", "runs"),
        fmt::size(t.freed),
        fmt::size(t.recycled),
        fmt::size(t.wsl),
        fmt::count_of(t.items as u64, "item", "items"),
        fmt::duration_ms(t.ms)
    );
    for r in runs.iter().rev().take(30) {
        s.push_str(&format!(
            "\n{}  {}  {} · {} · {}",
            when(r.started, offset),
            r.title,
            fmt::size(r.total()),
            fmt::count_of(r.items_removed as u64, "item", "items"),
            fmt::duration_ms(r.ms)
        ));
        if r.cancelled {
            s.push_str(" · stopped");
        }
        let n = r.error_count();
        if n > 0 {
            s.push_str(&format!(" · {}", fmt::count_of(n as u64, "error", "errors")));
        }
        for e in &r.entries {
            s.push_str(&format!("\n    {}  {}  {}", e.label, fmt::size(e.bytes), dest_name(e.dest)));
            if let Some(x) = e.errors.first() {
                s.push_str(&format!("  ({})", x.text()));
            }
        }
        for (l, _) in command_lines(r, &Live::default()) {
            s.push_str(&format!("\n    {l}"));
        }
    }
    s.push('\n');
    s
}

/// Windows edition and build, from the registry.
pub fn os_info() -> serde_json::Value {
    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
        let key = HSTRING::from("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
        let s = |v: &str| -> Option<String> {
            let mut buf = vec![0u16; 256];
            let mut len = (buf.len() * 2) as u32;
            let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, &key, &HSTRING::from(v), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)) };
            r.is_ok().then(|| String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1).min(buf.len())]))
        };
        let (build, ubr) = crate::platform::os_build();
        serde_json::json!({
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "product": s("ProductName"),
            "windows": windows_major(build.as_deref()),
            "display_version": s("DisplayVersion"),
            "build": build,
            "ubr": ubr,
        })
    }
    #[cfg(not(windows))]
    {
        serde_json::json!({ "os": std::env::consts::OS, "arch": std::env::consts::ARCH })
    }
}

/// "11" or "10" from the build number: Windows 11 keeps "Windows 10" in its
/// product name.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_major(build: Option<&str>) -> Option<&'static str> {
    match build?.trim().parse::<u32>().ok()? {
        b if b >= 22000 => Some("11"),
        b if b >= 10240 => Some("10"),
        _ => None,
    }
}

/// Writes `v` as pretty JSON to a new file in the data folder,
/// `<prefix>-<local date and time>.json`; returns its path.
pub fn save_json(prefix: &str, v: &impl Serialize) -> Result<PathBuf, String> {
    save_text(prefix, &serde_json::to_string_pretty(v).map_err(|e| e.to_string())?)
}

/// `save_json` for JSON that is written out already.
pub fn save_text(prefix: &str, json: &str) -> Result<PathBuf, String> {
    save_text_in(&crate::platform::data_dir(), prefix, json, fmt::now_secs() + utc_offset() * 60)
}

/// `save_text` into `dir`, stamped with `local` (local time in Unix seconds).
fn save_text_in(dir: &Path, prefix: &str, json: &str, local: i64) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    // to the second, and numbered if that is taken: a file never replaces another
    let stamp = format!("{}-{:02}{:02}{:02}", fmt::date((local / 60).max(0) as u32), local / 3600 % 24, local / 60 % 60, local % 60);
    let p = (1..).map(|n| dir.join(if n == 1 { format!("{prefix}-{stamp}.json") } else { format!("{prefix}-{stamp}-{n}.json") })).find(|p| !p.exists()).unwrap_or_default();
    std::fs::write(&p, json).map_err(|e| e.to_string())?;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::StrataApp;

    fn run(started: i64, freed: u64, errors: usize) -> Run {
        let mut e = EntryRec {
            label: "npm cache".into(),
            path: "C:\\Users\\sam\\AppData\\Local\\npm-cache".into(),
            planned: freed,
            bytes: freed,
            dest: Some(Dest::Freed),
            ..Default::default()
        };
        for i in 0..errors {
            e.add_error(ErrRec::new(&format!("C:\\x\\{i}"), "Access is denied. (os error 5)"));
        }
        Run { started, ms: 1500, title: "Clean selected items".into(), kind: "insights".into(), freed, items: 3, items_removed: 2, entries: vec![e], ..Default::default() }
    }

    #[test]
    fn runs_survive_the_file() {
        let dir = std::env::temp_dir().join(format!("strata-cleanlog-{}", std::process::id()));
        let p = dir.join("cleanups.jsonl");
        let mut a = run(1_760_000_000, 3 << 30, 1);
        a.volumes.push(VolRec { name: "C:".into(), fs: "NTFS".into(), free_before: Some(10), free_after: Some(20), vol: 3, live: true, ..Default::default() });
        a.commands.push(CmdRec { text: "pnpm store prune".into(), shell: "wsl:Ubuntu".into(), started: true, ..Default::default() });
        a.entries[0].status = Status::Partial;
        let b = run(1_760_000_100, 5, 0);
        put(&p, &a).unwrap();
        put(&p, &b).unwrap();
        let back = load(&p).unwrap();
        // what is not stored comes back as default
        a.volumes[0].vol = 0;
        a.volumes[0].live = false;
        assert_eq!(back, vec![a, b]);
        assert_eq!(back[0].entries[0].errors[0].code, Some(5));
        // a damaged line costs that line only
        std::fs::write(&p, std::fs::read_to_string(&p).unwrap().replacen('{', "{oops", 1)).unwrap();
        assert_eq!(load(&p).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_file_is_never_wiped() {
        let dir = std::env::temp_dir().join(format!("strata-cleanlog-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("cleanups.jsonl");
        put(&p, &run(1, 10, 0)).unwrap();
        put(&p, &run(2, 20, 0)).unwrap();
        // a damaged byte (not UTF-8) in the first run: that line is lost, not the file
        let mut b = std::fs::read(&p).unwrap();
        b[0] = 0xFF;
        std::fs::write(&p, &b).unwrap();
        put(&p, &run(3, 30, 0)).unwrap();
        let back = load(&p).unwrap();
        assert_eq!(back.iter().map(|r| r.started).collect::<Vec<_>>(), vec![2, 3]);
        // a "file" that cannot be read is left as it is, and nothing is written
        let blocked = dir.join("blocked.jsonl");
        std::fs::create_dir_all(&blocked).unwrap();
        assert!(load(&blocked).is_err() && put(&blocked, &run(4, 40, 0)).is_err());
        assert!(blocked.is_dir());
        // no history yet: empty, and the first run starts it
        let fresh = dir.join("fresh.jsonl");
        assert!(load(&fresh).unwrap().is_empty());
        put(&fresh, &run(5, 50, 0)).unwrap();
        assert_eq!(load(&fresh).unwrap().len(), 1);
        assert!(std::fs::read_dir(&dir).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_history_lock_is_taken_one_at_a_time() {
        let dir = std::env::temp_dir().join(format!("strata-cleanlog-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("cleanups.jsonl.lock");
        let first = FileLock::take(&p).unwrap();
        let t0 = std::time::Instant::now();
        assert!(FileLock::take(&p).is_err() && t0.elapsed().as_secs() >= 3);
        drop(first);
        assert!(!p.exists());
        drop(FileLock::take(&p).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_oldest_runs_go_first() {
        let mut lines: Vec<String> = (0..10).map(|i| format!("{i:03}")).collect();
        trim(&mut lines, 4, 1 << 20);
        assert_eq!(lines, vec!["006", "007", "008", "009"]);
        // by size: 4 bytes a line with its newline
        trim(&mut lines, 100, 9);
        assert_eq!(lines, vec!["008", "009"]);
        // the newest stays even when it alone is too big
        let mut big = vec!["x".repeat(50), "y".repeat(50)];
        trim(&mut big, 100, 10);
        assert_eq!(big, vec!["y".repeat(50)]);
    }

    #[test]
    fn totals_add_up() {
        let mut c = run(3, 7, 0);
        c.cancelled = true;
        c.recycled = 100;
        c.wsl = 1000;
        c.errors.push(ErrRec::new("commands", "could not start PowerShell"));
        let t = totals(&[run(1, 10, 2), run(2, 20, 0), c.clone()]);
        assert_eq!(t, Totals { runs: 3, freed: 37, recycled: 100, wsl: 1000, items: 6, ms: 4500, errors: 3, cancelled: 1 });
        assert_eq!(c.total(), 1107);
        let mut e = EntryRec::default();
        for _ in 0..KEEP_ERRORS + 5 {
            e.add_error(ErrRec::new("p", "m"));
        }
        assert_eq!((e.errors.len(), e.error_count()), (KEEP_ERRORS, KEEP_ERRORS + 5));
    }

    #[test]
    fn results_reach_the_run_they_belong_to() {
        let dir = std::env::temp_dir().join(format!("strata-cleanlog-id-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("cleanups.jsonl");
        // a file of an earlier version: no ids, no outcomes, and it stays readable
        let old = r#"{"started":1,"ended":2,"ms":5,"title":"Clean selected items","kind":"insights","freed":10,"commands":[{"text":"npm cache clean","shell":"powershell","admin":false,"started":true}],"compact_asked":["Ubuntu"],"compacting":["Ubuntu"],"entries":[{"label":"npm","mode":"command","status":"done","errors":[{"path":"x","msg":"m","code":null}]}]}"#;
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&p, format!("{old}\n{old}\n")).unwrap();
        let back = load(&p).unwrap();
        assert_eq!((back.len(), back[0].commands[0].state.outcome, back[0].entries[0].status, back[0].total()), (2, Outcome::Unknown, Status::Done, 10));
        // two Strata windows, each with a run of its own whose results come later
        let (mut a, mut b) = (run(5, 1, 0), run(5, 2, 0));
        for r in [&mut a, &mut b] {
            r.id = new_id();
            r.commands = vec![CmdRec { text: "x".into(), shell: "powershell".into(), started: true, ..Default::default() }];
        }
        assert_ne!(a.id, b.id);
        put(&p, &a).unwrap();
        put(&p, &b).unwrap();
        a.commands[0].state = CmdState { outcome: Outcome::Failed, exit: Some(1), ..Default::default() };
        put(&p, &a).unwrap();
        b.commands[0].state = CmdState { outcome: Outcome::Done, exit: Some(0), ..Default::default() };
        put(&p, &b).unwrap();
        // runs without an id are never written over
        put(&p, &back[0]).unwrap();
        let now = load(&p).unwrap();
        assert_eq!(now.len(), 5);
        assert_eq!((&now[2], &now[3]), (&a, &b));
        // the export has it all
        let v = serde_json::to_value(&now[2]).unwrap();
        assert_eq!((&v["commands"][0]["outcome"], &v["commands"][0]["exit"]), (&"failed".into(), &1.into()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_run_tells_what_its_commands_freed() {
        const GB: u64 = 1 << 30;
        let df = |build: u64| DockerDf { build_cache: build, build_cache_reclaimable: build, ..Default::default() };
        let cmd =
            |text: &str, compact: Option<&str>| CmdRec { text: text.into(), shell: "powershell".into(), compact: compact.map(String::from), started: true, ..Default::default() };
        let mut r = Run {
            commands: vec![cmd("docker builder prune -f", None), cmd("C:\\d\\ext4.vhdx", Some("Ubuntu")), CmdRec { shell: "url".into(), ..cmd("steam://uninstall/1", None) }],
            places: vec![
                PlaceRec { path: "docker_data.vhdx".into(), name: "Docker".into(), disk: true, commands: vec![0], before: Some(60 * GB), docker: true, ..Default::default() },
                PlaceRec { path: "ext4.vhdx".into(), name: "Ubuntu disk".into(), disk: true, commands: vec![1], before: Some(30 * GB), ..Default::default() },
            ],
            docker: Some(DockerRec { before: Some(df(20 * GB)), after: None }),
            wsl: 3 * GB,
            ..Default::default()
        };
        r.entries = vec![EntryRec { command: Some(0), status: Status::Unknown, ..Default::default() }];
        let live = Live { cmds: vec![0, 1], places: vec![] };
        let text = |r: &Run, l: &Live| command_lines(r, l).into_iter().map(|x| x.0).collect::<Vec<_>>();
        assert_eq!(text(&r, &live), ["Waiting: docker builder prune -f", "Waiting: compact the Ubuntu disk", "Opened: steam://uninstall/1"]);
        assert_eq!(command_state(&r, &r.entries[0], &live), "command waiting");
        assert_eq!(text(&r, &Live::default())[0], "Started, outcome unknown: docker builder prune -f");
        let done = CmdState { outcome: Outcome::Done, exit: Some(0), began: Some(10), ended: Some(12), ..Default::default() };
        let failed = CmdState { outcome: Outcome::Failed, error: Some("Access is denied".into()), ..Default::default() };
        r.take(&crate::cmdrun::Seen { cmds: vec![(0, done), (1, failed)], docker: Some(df(0)), over: true, ..Default::default() });
        r.places[0].set_after(60 * GB);
        r.places[1].set_after(28 * GB);
        assert_eq!((r.entries[0].status, r.error_count()), (Status::Done, 1));
        // Docker's 20 GB and WSL's 3 GB are free inside the disks; Windows got 2 GB of them back
        assert_eq!((r.freed_windows(), r.freed_inside(), r.total()), (2 * GB, 23 * GB, 23 * GB));
        let t = text(&r, &Live::default());
        assert_eq!(t[0], "Finished in 2 s: docker builder prune -f");
        assert_eq!(t[1], "Failed (Access is denied): compact the Ubuntu disk");
        assert_eq!(t[3], "Docker: no change, 60.0 GB");
        assert_eq!(t[4], "Ubuntu disk: 30.0 GB → 28.0 GB (\u{2212}2.00 GB) given back to Windows");
        assert_eq!(t[5], "Docker's reclaimable data: 20.0 GB → 0 B, 20.0 GB freed inside its disk");
        assert_eq!(entry_origin(&r.entries[0]), "");
        let e = EntryRec { group: "uv cache".into(), insight: "uv".into(), safety: Some(Safety::Safe), rule: "cache/uv".into(), ticked: Some(Ticked::User), ..Default::default() };
        assert_eq!(entry_origin(&e), format!("uv cache (uv) · {}\nRule: cache/uv\nTicked by you", Safety::Safe.label()));
    }

    #[test]
    fn saved_files_never_replace_another() {
        let dir = std::env::temp_dir().join(format!("strata-cleanlog-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let v = serde_json::json!({ "runs": [] });
        // two saves in the same second: the second one is numbered
        let a = save_text_in(&dir, "strata-diagnostics", &v.to_string(), 1_760_000_007).unwrap();
        let b = save_text_in(&dir, "strata-diagnostics", &v.to_string(), 1_760_000_007).unwrap();
        let c = save_text_in(&dir, "strata-system-report", &v.to_string(), 1_760_000_007).unwrap();
        let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name(&a), "strata-diagnostics-2025-10-09-085327.json");
        assert_eq!(name(&b), "strata-diagnostics-2025-10-09-085327-2.json");
        assert_eq!(name(&c), "strata-system-report-2025-10-09-085327.json");
        let back: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&b).unwrap()).unwrap();
        assert_eq!(back, v);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_distro_is_told_with_its_scan_and_calls() {
        use helperlog::{Call, Calls, Distro};
        use strata_core::codec::HelperInfo;
        let base = || serde_json::json!({ "name": "Ubuntu", "version": 2 });
        let info = HelperInfo {
            os_name: "Ubuntu 24.04.3 LTS".into(),
            kernel: "6.6.87.2-microsoft-standard-WSL2".into(),
            fs_type: "ext4".into(),
            homes: vec!["/home/alec".into(), "/home/ubuntu".into(), "/root".into()],
            errors: 4,
            scan_ms: 2140,
            has_systemd: true,
            helper_version: "1.3.0".into(),
            ..Default::default()
        };
        let mut failed =
            Call { exit_code: Some(1), error: Some("it did not start".into()), stderr: vec!["mktemp: '/home/alec/x': Permission denied".into()], ..Default::default() };
        failed.paths = Some(7);
        let log = Distro { info: Some((1_760_000_000, info)), hash: Calls { count: 1, failed: 1, last: Some(failed), ..Default::default() }, ..Default::default() };
        let v = distro_json(base(), &ScanState::Failed("no response from WSL".into()), Some(&log));
        assert_eq!((v["name"].as_str(), v["version"].as_u64()), (Some("Ubuntu"), Some(2)));
        assert_eq!((v["scan"]["state"].as_str(), v["scan"]["error"].as_str()), (Some("failed"), Some("no response from WSL")));
        assert_eq!((v["scan"]["scan_ms"].as_u64(), v["scan"]["unreadable_folders"].as_u64()), (Some(2140), Some(4)));
        let i = &v["inside"];
        assert_eq!((i["release"].as_str(), i["kernel"].as_str()), (Some("Ubuntu 24.04.3 LTS"), Some("6.6.87.2-microsoft-standard-WSL2")));
        assert_eq!((i["fs"].as_str(), i["helper_version"].as_str(), i["homes"].as_u64()), (Some("ext4"), Some("1.3.0"), Some(3)));
        assert_eq!((i["systemd"].as_bool(), i["docker"].as_bool()), (Some(true), Some(false)));
        let h = &v["helper_calls"]["hash"];
        assert_eq!((h["failed"].as_u64(), h["last"]["exit_code"].as_i64(), h["last"]["hello"].as_bool()), (Some(1), Some(1), Some(false)));
        assert!(h["last"]["stderr"][0].as_str().unwrap().starts_with("mktemp: "));
        assert!(v["helper_calls"]["scan"]["last"].is_null());
        // never scanned: nothing is made up
        let v = distro_json(base(), &ScanState::Idle, None);
        assert_eq!(v["scan"]["state"], "idle");
        assert!(v["inside"].is_null() && v["helper_calls"].is_null() && v["scan"]["unreadable_folders"].is_null());
    }

    #[test]
    fn user_names_leave_the_whole_diagnostics() {
        use strata_core::inventory::Anon;
        let mut r = run(1, 2, 0);
        r.title = "Delete \u{201c}alec\u{201d}".into();
        r.commands.push(CmdRec { text: "rm -rf /home/alec/.cache".into(), shell: "wsl:Ubuntu".into(), ..Default::default() });
        r.entries[0].linux = Some("/home/alec/.cache".into());
        r.entries[0].add_error(ErrRec::new("\\\\wsl.localhost\\Ubuntu\\home\\alec\\.cache", "cannot open '/home/alec/.cache': Permission denied"));
        let mut v = serde_json::json!({
            // named before the text that gives the name away
            "wsl_distros": [{ "name": "Ubuntu", "helper_calls": { "delete": { "ended_by": "user", "stderr": ["chown: invalid user: 'kim'", "/home/kim/x: denied"] } }, "inside": { "release": "Ubuntu 24.04 LTS", "fs": "ext4" } }],
            "settings": { "excluded": ["D:\\Users\\Mia Berg\\x", "C:\\$Recycle.Bin\\S-1-5-21-1-2-3-1001"] },
            "os": { "product": "Windows 10 Pro" },
            "runs": [r],
        });
        let raw = v.clone();
        Anon::new(false).json(&mut v, OWN_WORDS);
        assert_eq!(v, raw);
        let mut anon = Anon::new(true);
        for u in ["sam", "ubuntu", "pro", "user", "done"] {
            anon.learn(u);
        }
        anon.json(&mut v, OWN_WORDS);
        let text = v.to_string();
        for leak in ["sam", "alec", "kim", "Mia", "Berg", "1-2-3-1001"] {
            assert!(!text.contains(leak), "{leak} in {text}");
        }
        // products are no users, and what is left is still the same file
        assert_eq!((v["wsl_distros"][0]["inside"]["release"].as_str(), v["os"]["product"].as_str()), (Some("Ubuntu 24.04 LTS"), Some("Windows 10 Pro")));
        assert_eq!(v["runs"][0]["entries"][0]["path"], "C:\\Users\\<user1>\\AppData\\Local\\npm-cache");
        assert_eq!(v["runs"][0]["entries"][0]["status"], "done");
        assert_eq!(v["wsl_distros"][0]["helper_calls"]["delete"]["ended_by"], "user");
    }

    #[test]
    fn windows_11_is_told_by_its_build() {
        assert_eq!(windows_major(Some("26200")), Some("11"));
        assert_eq!(windows_major(Some("22000")), Some("11"));
        assert_eq!(windows_major(Some("19045")), Some("10"));
        assert_eq!(windows_major(Some("9600")), None);
        assert_eq!(windows_major(Some("")), None);
        assert_eq!(windows_major(None), None);
    }

    #[test]
    fn error_codes_and_times() {
        assert_eq!(code_of("Access is denied. (os error 5)"), Some(5));
        assert_eq!(code_of("The process cannot access the file (0x80070020)"), Some(0x8007_0020));
        assert_eq!(code_of("not found; it was moved"), None);
        assert_eq!(when(1_760_000_000, 0), "2025-10-09 08:53");
        assert_eq!(when(1_760_000_000, 120), "2025-10-09 10:53");
        let s = summary(&[run(1_760_000_000, 3 << 30, 1)], 0);
        assert!(s.contains("1 run · 3.00 GB freed") && s.contains("2025-10-09 08:53  Clean selected items  3.00 GB · 2 items · 1.50 s · 1 error"), "{s}");
    }

    /// The demo with a drive tab per scan state, an exclusion, a WSL scan that
    /// failed, a cleanup with errors and a snapshot not saved, all naming people.
    fn app_with_trouble() -> StrataApp {
        use crate::platform::{Drive, DriveKind};
        use crate::state::{ScanState, Volume};
        use strata_core::diag::{Fallback, MftCounts, Phases, ScanDiag, Step, Unread};
        use strata_core::sizecheck::SizeCheck;
        use strata_core::tree::{flags, ScanMethod, TreeBuilder, TreeInfo, NONE};
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        let mut app = StrataApp::new(&cc, crate::app::Opts { demo: true, no_autoscan: true, ..Default::default() });
        app.settings = crate::state::Settings { excluded: vec!["C:\\Users\\sam\\Videos".into(), "E:\\Users\\Ann Lee".into()], ..Default::default() };
        let denied = |m: &str| Cause { code: Some(5), message: m.into() };
        let states = [
            ScanState::Idle,
            ScanState::Scanning { prog: Default::default(), started: std::time::Instant::now() },
            ScanState::Failed(format!("cannot read E:\\Users\\kim\\{SID}: gone")),
            ScanState::Done,
        ];
        for (letter, scan) in ['P', 'Q', 'R', 'S'].into_iter().zip(states) {
            let root = format!("{letter}:\\");
            let drive = Drive { letter, root: root.clone(), label: "Sam's disk".into(), fs: "NTFS".into(), total: 0, free: 0, kind: DriveKind::Fixed, serial: 0 };
            let mut v = Volume::new(format!("{letter}:"), drive.label.clone(), Some(drive), VolKind::Drive, root.clone());
            if matches!(scan, ScanState::Done) {
                let mut b = TreeBuilder::new(true);
                b.root = b.push(NONE, "S:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
                let diag = ScanDiag {
                    fallback: Some(Fallback { step: Step::OpenVolume, cause: denied("Access is denied. (os error 5)") }),
                    unread: vec![Unread { cause: denied("Access is denied. (os error 5)"), count: 7, examples: vec!["S:\\Users\\lee\\AppData".into()] }],
                    mft: Some(MftCounts { bad_fixups: 2, ..Default::default() }),
                    phases: Phases { read: Some(10), parse: None, assemble: Some(3) },
                };
                let check = Some(SizeCheck { before: None, after: None, counted: 0, orphans: None, shadow_copies: None, reserved: None, elevated: true });
                v.tree = Some(std::sync::Arc::new(b.finalize(TreeInfo { root_path: root, method: ScanMethod::Walk, errors: 7, diag, check, ..Default::default() })));
            }
            v.scan = scan;
            app.vols.push(v);
        }
        app.vols[0].wsl[0].state = ScanState::Failed("cannot stat /home/lee: denied".into());
        *app.snapshot_error.lock() = Some(SnapshotError { at: 1, volume: "sam".into(), cause: denied("sam: Access is denied. (os error 5)") });
        let mut r = run(1, 10, 2);
        r.title = "Delete \u{201c}Kim\u{201d}".into();
        r.kind = "delete".into();
        r.entries[0].errors.push(ErrRec::new("commands", &format!("no key {SID}_Classes for SAM")));
        r.commands.push(CmdRec { text: "rm -rf '/home/lee/.cache'".into(), shell: "wsl:sam-dev".into(), ..Default::default() });
        app.cleanlog.add(Run { demo: true, ..r });
        app
    }

    const SID: &str = "S-1-5-21-3623811015-3361044348-30300820-1013";

    /// The words of a text, lowercase.
    fn words(s: &str) -> FxHashSet<String> {
        s.to_lowercase().split(|c: char| !c.is_alphanumeric()).map(String::from).collect()
    }

    #[test]
    fn the_diagnostics_say_why_a_scan_failed_or_fell_back() {
        let mut app = app_with_trouble();
        app.settings.anonymize_reports = false;
        let d = app.diagnostics();
        assert_eq!((&d["schema"], &d["anonymized"]), (&SCHEMA.into(), &false.into()));
        let vols = d["volumes"].as_array().unwrap();
        let states: Vec<_> = vols.iter().map(|v| (v["name"].as_str().unwrap(), v["state"].as_str().unwrap(), v["scanned"].as_bool().unwrap())).collect();
        assert_eq!(states, [("C:", "done", true), ("P:", "idle", false), ("Q:", "scanning", false), ("R:", "failed", false), ("S:", "done", true)]);
        assert!(vols[1]["error"].is_null() && vols[1]["unreadable_folders"].is_null());
        assert_eq!(vols[3]["error"], format!("cannot read E:\\Users\\kim\\{SID}: gone"));
        let s = &vols[4];
        let msg = "Access is denied. (os error 5)";
        assert_eq!(s["fallback"], serde_json::json!({ "step": "open_volume", "code": 5, "message": msg }));
        assert_eq!(s["unreadable_folders"], serde_json::json!([{ "code": 5, "message": msg, "count": 7, "examples": ["S:\\Users\\lee\\AppData"] }]));
        assert_eq!((&s["unreadable"], &s["mft"]["bad_fixups"], &s["mft"]["bitmap_error"]), (&7.into(), &2.into(), &serde_json::Value::Null));
        assert_eq!(s["phases_ms"], serde_json::json!({ "read": 10, "parse": null, "assemble": 3, "analysis": null, "duplicates": null }));
        assert_eq!(vols[0]["wsl_scans"][0]["error"], "cannot stat /home/lee: denied");
        assert_eq!((&d["snapshot_error"]["code"], &d["snapshot_error"]["volume"]), (&5.into(), &"sam".into()));
        // off, everything is there as it is
        let all = words(&d.to_string());
        assert!(["sam", "kim", "lee", "ann", "1013"].iter().all(|n| all.contains(*n)));
    }

    #[test]
    fn the_diagnostics_name_no_one() {
        let mut app = app_with_trouble();
        assert!(app.settings.anonymize_reports);
        let d = app.diagnostics();
        assert_eq!(d["anonymized"], true);
        let all = words(&d.to_string());
        for n in ["sam", "kim", "lee", "ann", "3623811015", "1013"] {
            assert!(!all.contains(n), "{n} in {d:#}");
        }
        assert_eq!(d["settings"]["excluded"][0], "C:\\Users\\<user1>\\Videos");
        assert!(d["runs"][0]["entries"][0]["errors"][2]["msg"].as_str().unwrap().starts_with("no key <sid1>_Classes for <user1>"), "{:#}", d["runs"]);
        // what is no name stays
        assert_eq!((&d["runs"][0]["kind"], &d["volumes"][4]["fallback"]["step"]), (&"delete".into(), &"open_volume".into()));
        // a user named like a word of Strata's own texts does not garble them
        let not_read = |d: &serde_json::Value| d["volumes"][4]["size_check"]["not_read"].clone();
        let as_is = not_read(&d);
        assert!(as_is.to_string().contains("the system did not report it"), "{as_is}");
        app.settings.excluded.push("C:\\Users\\system\\x".into());
        let d = app.diagnostics();
        assert_eq!((&d["settings"]["excluded"][2], not_read(&d)), (&"C:\\Users\\<user5>\\x".into(), as_is));
        // nor does the system report's list of volumes
        let mut anon = app.anon();
        let r = app.system_json(&mut anon);
        let all = words(&r["volumes"].to_string());
        assert!(["sam", "kim", "lee", "1013"].iter().all(|n| !all.contains(*n)), "{r:#}");
    }
}
