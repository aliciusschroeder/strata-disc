//! Executes a confirmed cleanup plan.

use crate::cleanlog::{CmdRec, DockerRec, EntryRec, ErrRec, PlaceRec, Run, Status, Ticked};
use crate::cmdrun::{self, Window};
use crate::platform::{self, Deleted};
use crate::state::{CleanEntry, CleanReport, CompactOpt, Dest, Removed};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use strata_core::cmdscript::{self, Step};
use strata_core::dupstats::{Hashed, Stats};
use strata_core::insights::{self, Clean, Cmd};
use strata_core::tree::{flags, Tree};

struct Target {
    /// The plan entry it comes from.
    entry: usize,
    vol: usize,
    node: u32,
    path: String,
    bytes: u64,
    /// Files in it, as scanned.
    files: u64,
    linux: Option<(String, String)>,
    admin: bool,
    /// Deleted outright even when the plan recycles (another account's Recycle Bin).
    permanent: bool,
    /// Picked for its age: skipped if it changed after this time (minutes since 1970).
    unchanged_since: Option<u32>,
}

/// Stage of a running cleanup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Preparing,
    Deleting,
    Commands,
    Compacting,
    /// Sizing up the places the commands work on, right before they start.
    Measuring,
}

/// Live state of a running cleanup, shared by the worker and the dialog.
pub struct CleanProgress {
    phase: AtomicU8,
    /// Files and folders dealt with, and in all.
    pub items: AtomicU64,
    pub items_total: AtomicU64,
    /// Planned bytes of the items dealt with, and in all.
    pub bytes: AtomicU64,
    pub bytes_total: AtomicU64,
    /// Bytes deleted permanently: of the items finished or stopped, and what
    /// is already gone of those under way (an item's bytes spread evenly over
    /// its files).
    pub partial: AtomicU64,
    /// What the items dealt with and being dealt with add up to: the
    /// progress never shows more.
    ceiling: AtomicU64,
    /// The file or folder being deleted.
    pub current: parking_lot::Mutex<String>,
    /// Items being deleted permanently right now, the current one among them.
    pub under_way: AtomicU64,
    pub started: Instant,
    /// Set by the Cancel button: nothing new is started after it.
    pub cancel: AtomicBool,
}

impl Default for CleanProgress {
    fn default() -> Self {
        CleanProgress {
            phase: AtomicU8::new(Phase::Preparing as u8),
            items: AtomicU64::new(0),
            items_total: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            bytes_total: AtomicU64::new(0),
            partial: AtomicU64::new(0),
            ceiling: AtomicU64::new(0),
            current: Default::default(),
            under_way: AtomicU64::new(0),
            started: Instant::now(),
            cancel: AtomicBool::new(false),
        }
    }
}

impl CleanProgress {
    pub fn phase(&self) -> Phase {
        match self.phase.load(Ordering::Relaxed) {
            1 => Phase::Deleting,
            2 => Phase::Commands,
            3 => Phase::Compacting,
            4 => Phase::Measuring,
            _ => Phase::Preparing,
        }
    }
    fn set_phase(&self, p: Phase) {
        self.phase.store(p as u8, Ordering::Relaxed);
    }
    pub fn stopped(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    fn set_current(&self, s: &str) {
        let mut c = self.current.lock();
        c.clear();
        c.push_str(s);
    }
    /// Bytes dealt with, counting the files already gone inside the items being deleted.
    pub fn bytes_done(&self) -> u64 {
        let b = self.bytes.load(Ordering::Relaxed);
        (b + self.partial.load(Ordering::Relaxed)).min(self.ceiling.load(Ordering::Relaxed).max(b))
    }
    /// A batch of items worth `bytes` starts.
    fn begin(&self, bytes: u64) {
        self.ceiling.store(self.bytes.load(Ordering::Relaxed) + self.partial.load(Ordering::Relaxed) + bytes, Ordering::Relaxed);
    }
    /// One item is dealt with (removed, failed or kept).
    fn tick(&self, bytes: u64) {
        self.items.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
    }
    /// One item deleted permanently is dealt with, `had` of its `bytes`
    /// counted already: one step, so the bar never goes back.
    fn tick_rest(&self, bytes: u64, had: u64) {
        self.items.fetch_add(1, Ordering::Relaxed);
        self.partial.fetch_add(bytes.saturating_sub(had), Ordering::Relaxed);
    }
}

/// Files in one Recycle Bin batch: more go one folder at a time.
const BATCH_FILES: u64 = 2_000;

/// Everything a confirmed plan needs, taken from the app when it starts.
pub struct Job {
    pub entries: Vec<CleanEntry>,
    pub permanent: bool,
    pub compact: Vec<CompactOpt>,
    /// The trees the entries refer to (see CleanPlan::snap).
    pub snap: FxHashMap<usize, (u64, Arc<Tree>)>,
    pub keep: FxHashMap<usize, Arc<FxHashSet<u32>>>,
    /// Paths excluded from insights: a folder swept around them leaves them.
    pub excluded: Vec<String>,
    /// Disks of registered WSL distros and Docker Desktop: never deleted.
    pub disks: Vec<String>,
    pub user_sid: Option<String>,
    pub now: u32,
    pub demo: bool,
    pub progress: Arc<CleanProgress>,
    /// Places the plan's commands and compactions work on, measured around them.
    pub places: Vec<CmdPlace>,
    /// The history record as far as the app knows it (title, kind, volumes);
    /// the run fills in the rest.
    pub log: Run,
}

/// A place commands of a plan work on (see `StrataApp::command_places`).
#[derive(Clone, Debug, PartialEq)]
pub struct CmdPlace {
    pub vol: usize,
    /// Its path in the volume's tree, and inside its distro: (distro, Linux path).
    pub path: String,
    pub linux: Option<(String, String)>,
    pub name: String,
    /// A virtual disk file, and Docker Desktop's.
    pub disk: bool,
    pub docker: bool,
    pub by: Vec<By>,
}

/// What works on a place: a command by its text and shell, or the compaction of a distro's disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum By {
    Cmd(String, String),
    Compact(String),
}

/// Adds `n` to `out`, or, when something inside it must stay, everything
/// around that.
fn sweep(t: &Tree, n: u32, protect: &FxHashSet<u32>, around: &FxHashSet<u32>, out: &mut Vec<u32>) {
    if protect.contains(&n) || t.node(n).flags & (flags::DELETED | flags::VIRTUAL) != 0 {
        return;
    }
    if !around.contains(&n) {
        out.push(n);
        return;
    }
    for &c in t.children(n) {
        sweep(t, c, protect, around, out);
    }
}

/// The `$Recycle.Bin` folder at or above `n`, and the account folder (SID) in it.
fn recycle_bin_of(t: &Tree, n: u32, user_sid: Option<&str>) -> Option<(u32, Option<u32>)> {
    let is_bin = |x: u32| t.name(x).eq_ignore_ascii_case("$Recycle.Bin");
    if is_bin(n) {
        return Some((n, user_sid.and_then(|s| t.find_child_ci(n, s))));
    }
    let p = t.parent(n)?;
    if is_bin(p) {
        return Some((p, Some(n)));
    }
    None
}

/// The report and the history record being filled in.
struct Out {
    /// The run's id.
    id: String,
    rep: CleanReport,
    /// Per plan entry (unticked ones stay empty).
    log: Vec<EntryRec>,
    /// Errors that belong to no entry.
    errors: Vec<ErrRec>,
    cmds: Vec<CmdRec>,
    places: Vec<PlaceRec>,
    docker: Option<DockerRec>,
    /// Free space of the volumes the commands work on, right before the first one started.
    cmd_free: FxHashMap<usize, u64>,
    /// Lookups left of the programs that hold a file.
    lookups: u32,
    t0: Instant,
    /// When each entry was worked on (ms into the run, first to last).
    spans: Vec<Option<(u64, u64)>>,
    /// Freed on each volume.
    freed: FxHashMap<usize, u64>,
}

impl Out {
    /// An error about `path`, from plan entry `e` when there is one.
    fn err(&mut self, e: Option<usize>, path: &str, msg: String) {
        self.push_err(e, ErrRec::new(path, &msg));
    }
    fn push_err(&mut self, e: Option<usize>, rec: ErrRec) {
        self.rep.errors.push((rec.path.clone(), rec.text()));
        match e {
            Some(e) => self.log[e].add_error(rec),
            None => self.errors.push(rec),
        }
    }
    /// An error deleting target `t` on Windows: when something in it is in
    /// use, with the programs that hold it.
    fn delete_err(&mut self, t: &Target, msg: String) {
        let mut rec = ErrRec::new(&t.path, &msg);
        if self.lookups > 0 && maybe_in_use(rec.code, &msg) {
            self.lookups -= 1;
            rec.programs = platform::programs_using(&files_in_question(&t.path, &msg));
        }
        self.push_err(Some(t.entry), rec);
    }
    fn removed(&mut self, t: &Target, dest: Dest, bytes: u64) {
        match dest {
            Dest::Freed => {
                self.rep.freed += bytes;
                *self.freed.entry(t.vol).or_default() += bytes;
            }
            Dest::Recycled => self.rep.recycled += bytes,
            Dest::InsideWsl => self.rep.add_wsl(t.linux.as_ref().map(|l| l.0.as_str()).unwrap_or_default(), bytes),
            Dest::Gone => {}
        }
        let l = &mut self.log[t.entry];
        if dest == Dest::Gone {
            l.gone += 1;
        } else {
            l.removed += 1;
            l.bytes += bytes;
            l.dest = Some(dest);
        }
        self.rep.removed.push(Removed { vol: t.vol, node: t.node, path: t.path.clone(), dest });
    }
    /// The parts of `t` that went although it did not go as a whole.
    /// `freed` is what went, when known (inside WSL); else what the gone parts were worth.
    fn partly(&mut self, t: &Target, tree: &Tree, gone: Vec<u32>, freed: Option<u64>) {
        let dest = if t.linux.is_some() { Dest::InsideWsl } else { Dest::Freed };
        let b = freed.unwrap_or_else(|| gone.iter().map(|&c| tree.exclusive_alloc(c)).sum());
        match &t.linux {
            Some((d, _)) => self.rep.add_wsl(d, b),
            None => {
                self.rep.freed += b;
                *self.freed.entry(t.vol).or_default() += b;
            }
        }
        if b > 0 || !gone.is_empty() {
            let l = &mut self.log[t.entry];
            (l.bytes, l.dest) = (l.bytes + b, Some(dest));
        }
        for c in gone {
            self.rep.removed.push(Removed { vol: t.vol, node: c, path: tree.path(c), dest });
        }
    }
    /// Entry `e` was worked on from `from` until now.
    fn span(&mut self, e: usize, from: Instant) {
        self.span_to(e, from, Instant::now());
    }
    /// Entry `e` was worked on from `from` until `to`.
    fn span_to(&mut self, e: usize, from: Instant, to: Instant) {
        let (a, b) = (from.saturating_duration_since(self.t0).as_millis() as u64, to.saturating_duration_since(self.t0).as_millis() as u64);
        let s = self.spans[e].get_or_insert((a, b));
        *s = (s.0.min(a), s.1.max(b));
    }
}

/// Whether a delete that failed may have hit a file another program holds:
/// in use or locked, a program that runs (its file reports "access denied"),
/// or the shell saying only that something was in the way.
fn maybe_in_use(code: Option<i64>, msg: &str) -> bool {
    // as Windows error, or as an HRESULT made of one
    let win = code.map(|c| if c >> 16 == 0x8007 { c & 0xFFFF } else { c });
    matches!(win, Some(5 | 32 | 33)) || (code.is_none() && msg.contains("in use"))
}

/// The files to ask Windows about when deleting `path` failed with `msg`:
/// the one the message names below it, else `path` itself, or for a folder
/// the first files left in it (Windows tells the users of files only).
fn files_in_question(path: &str, msg: &str) -> Vec<String> {
    const MAX: usize = 400;
    let sep = std::path::MAIN_SEPARATOR;
    let named = msg.split_once(": ").map(|(rel, _)| format!("{}{sep}{rel}", path.trim_end_matches(sep))).filter(|p| platform::exists_exact(p));
    let start = named.unwrap_or_else(|| path.to_string());
    let mut out = Vec::new();
    let mut dirs = std::collections::VecDeque::from([start]);
    let mut looked = 0;
    while let Some(p) = dirs.pop_front() {
        // (a link is never followed)
        let Ok(m) = std::fs::symlink_metadata(platform::exact_path(&p)) else { continue };
        if m.is_file() {
            out.push(p);
        } else if m.is_dir() && looked < MAX {
            looked += 1;
            let names = std::fs::read_dir(platform::exact_path(&p)).into_iter().flatten().flatten();
            dirs.extend(names.take(MAX).map(|e| format!("{}{sep}{}", p.trim_end_matches(sep), e.file_name().to_string_lossy())));
        }
        if out.len() >= MAX {
            break;
        }
    }
    out
}

/// Runs a confirmed plan: deletions first, then commands, one terminal per
/// shell. When a WSL disk is compacted, the commands and the compaction run
/// in one window, in order, so nothing runs while WSL is shut down. Once
/// the job's progress is cancelled nothing new starts: no more deletions,
/// no commands, no compaction.
pub fn execute(job: &Job) -> CleanReport {
    let prog = &*job.progress;
    prog.set_phase(Phase::Preparing);
    let n = job.entries.len();
    let mut out = Out {
        id: crate::cleanlog::new_id(),
        rep: CleanReport::default(),
        log: vec![EntryRec::default(); n],
        errors: Vec::new(),
        cmds: Vec::new(),
        places: Vec::new(),
        docker: None,
        cmd_free: Default::default(),
        lookups: 20,
        t0: Instant::now(),
        spans: vec![None; n],
        freed: Default::default(),
    };
    let mut run = job.log.clone();
    run.id = out.id.clone();
    run.started = strata_core::fmt::now_secs();
    #[cfg(windows)]
    for v in run.volumes.iter_mut().filter(|v| v.live && !job.demo) {
        if let Some(i) = strata_core::win::volume_info(&v.root) {
            v.free_before = Some(i.free);
            if v.fs.is_empty() {
                (v.fs, v.total) = (i.fs, i.total);
            }
        }
    }
    for (&v, (g, _)) in &job.snap {
        out.rep.gens.insert(v, *g);
    }
    let elevated = platform::is_elevated();
    let sid = job.user_sid.as_deref();
    // what folders cleaned by age or contents go around: other insight items,
    // unticked entries, paths excluded from insights, what an item always
    // keeps and virtual disks; ticked entries are swept normally (an excluded
    // path deleted by hand still goes)
    let mut protect: FxHashMap<usize, FxHashSet<u32>> = FxHashMap::default();
    for (&v, k) in &job.keep {
        protect.entry(v).or_default().extend(k.iter().copied());
    }
    for (&v, (_, t)) in &job.snap {
        protect.entry(v).or_default().extend(job.excluded.iter().filter_map(|x| t.resolve(x)));
    }
    for e in job.entries.iter().filter(|e| !e.on && e.mode != Clean::Command) {
        protect.entry(e.vol).or_default().insert(e.node);
    }
    for e in job.entries.iter().filter(|e| e.on && e.mode != Clean::Command) {
        if let Some(p) = protect.get_mut(&e.vol) {
            p.remove(&e.node);
        }
    }
    for e in job.entries.iter().filter(|e| e.on && e.mode != Clean::Command) {
        protect.entry(e.vol).or_default().extend(e.keep.iter().copied());
    }
    let mut around: FxHashMap<usize, FxHashSet<u32>> = FxHashMap::default();
    for (&v, (_, t)) in &job.snap {
        let p = protect.entry(v).or_default();
        p.extend(t.grafts.iter().map(|g| g.container));
        p.extend(job.disks.iter().filter_map(|d| t.resolve(d)));
        p.retain(|&n| (n as usize) < t.nodes.len());
        let a = around.entry(v).or_default();
        for &n in p.iter() {
            for x in t.ancestors(n) {
                if !a.insert(x) {
                    break;
                }
            }
        }
    }
    let empty = FxHashSet::default();
    let mut targets: Vec<Target> = Vec::new();
    let mut cmds: Vec<Cmd> = Vec::new();
    // your own Recycle Bins, emptied through the shell like Explorer does: (entry, account folder)
    let mut bins: Vec<(usize, u32)> = Vec::new();
    // entries looked at before a stop
    let mut prepared = vec![false; job.entries.len()];
    for (ei, e) in job.entries.iter().enumerate().filter(|x| x.1.on) {
        if prog.stopped() {
            break;
        }
        prepared[ei] = true;
        match &e.mode {
            Clean::Command => {
                if let Some(c) = &e.cmd {
                    if !cmds.iter().any(|x| x.text == c.text && x.shell == c.shell) {
                        cmds.push(c.clone());
                    }
                }
                continue;
            }
            Clean::None => continue,
            _ => {}
        }
        let Some((_, t)) = job.snap.get(&e.vol) else {
            out.err(Some(ei), &e.path, "this drive is no longer open in Strata".into());
            continue;
        };
        if (e.node as usize) >= t.nodes.len() || t.node(e.node).flags & flags::DELETED != 0 {
            continue;
        }
        let prot = protect.get(&e.vol).unwrap_or(&empty);
        let arnd = around.get(&e.vol).unwrap_or(&empty);
        if prot.contains(&e.node) {
            out.err(Some(ei), &e.path, "the disk of a WSL distro or Docker Desktop is never deleted here; remove it from WSL or Docker".into());
            continue;
        }
        let mut nodes = Vec::new();
        let mut permanent = false;
        let mut admin = e.admin;
        let unchanged_since = match e.mode {
            Clean::OlderThan(d) => Some(job.now.saturating_sub(d * 1440)),
            _ => None,
        };
        let bin = if e.linux.is_none() { recycle_bin_of(t, e.node, sid) } else { None };
        match bin {
            // your own bin
            Some((_, Some(f))) if sid.is_some_and(|s| t.name(f).eq_ignore_ascii_case(s)) => {
                bins.push((ei, f));
                continue;
            }
            // another account's bin: its files are deleted directly (needs admin);
            // with our own account unknown it may be ours, so no admin is demanded
            Some((_, Some(f))) => {
                permanent = true;
                admin |= sid.is_some();
                for &c in t.children(f) {
                    sweep(t, c, prot, arnd, &mut nodes);
                }
            }
            Some((_, None)) => {
                out.err(Some(ei), &e.path, "your Recycle Bin on this drive is already empty".into());
                continue;
            }
            None => match e.mode {
                Clean::Delete => sweep(t, e.node, prot, arnd, &mut nodes),
                Clean::OlderThan(d) => {
                    for c in insights::older_than(t, e.node, d, job.now) {
                        sweep(t, c, prot, arnd, &mut nodes);
                    }
                }
                _ => {
                    for &c in t.children(e.node) {
                        sweep(t, c, prot, arnd, &mut nodes);
                    }
                }
            },
        }
        // anything already inside a Recycle Bin is not recycled again
        permanent |= e.linux.is_none() && e.path.to_ascii_lowercase().contains("\\$recycle.bin\\");
        for c in nodes {
            let linux = e.linux.as_ref().map(|(d, _)| (d.clone(), t.linux_path(c).unwrap_or_default()));
            let files = t.node(c).files as u64;
            targets.push(Target { entry: ei, vol: e.vol, node: c, path: t.path(c), bytes: t.exclusive_alloc(c), files, linux, admin, permanent, unchanged_since });
        }
    }
    // the same node through two entries, or one inside another: removed once,
    // and counted with the entry that names it
    let mut by_vol: FxHashMap<usize, FxHashSet<u32>> = FxHashMap::default();
    for tg in &targets {
        by_vol.entry(tg.vol).or_default().insert(tg.node);
    }
    let named: FxHashMap<(usize, u32), usize> = targets.iter().filter(|t| job.entries[t.entry].node == t.node).map(|t| ((t.vol, t.node), t.entry)).collect();
    let mut seen: FxHashSet<(usize, u32)> = FxHashSet::default();
    // entries removed as part of another one: (entry, the target it is inside)
    let mut inside: Vec<(usize, (usize, u32))> = Vec::new();
    targets.retain_mut(|tg| {
        let t = &job.snap[&tg.vol].1;
        let set = &by_vol[&tg.vol];
        if !seen.insert((tg.vol, tg.node)) {
            return false;
        }
        if let Some(a) = t.ancestors(tg.node).find(|a| set.contains(a)) {
            inside.push((tg.entry, (tg.vol, a)));
            return false;
        }
        if let Some(&e) = named.get(&(tg.vol, tg.node)) {
            tg.entry = e;
        }
        true
    });
    for t in &targets {
        out.log[t.entry].targets += 1;
        out.log[t.entry].files += t.files;
    }
    for &(ei, f) in &bins {
        out.log[ei].targets += 1;
        out.log[ei].files += job.snap[&job.entries[ei].vol].1.node(f).files as u64;
    }
    // compaction only for disks something was deleted inside of
    let wsl_deleted: FxHashSet<&str> = job.entries.iter().filter(|e| e.on && e.mode != Clean::Command).filter_map(|e| e.linux.as_ref().map(|l| l.0.as_str())).collect();
    let disks: Vec<(String, String)> = job.compact.iter().filter(|c| c.on && wsl_deleted.contains(c.distro.as_str())).map(|c| (c.distro.clone(), c.vhdx.clone())).collect();
    out.cmds = cmds.iter().map(|c| CmdRec { text: c.text.clone(), shell: c.shell.clone(), admin: c.admin, ..Default::default() }).collect();
    out.cmds.extend(disks.iter().map(|(d, vhdx)| CmdRec { text: vhdx.clone(), shell: "powershell".into(), admin: true, compact: Some(d.clone()), ..Default::default() }));
    let bin_of = |&(ei, f): &(usize, u32)| (&job.entries[ei], &job.snap[&job.entries[ei].vol].1, f);
    prog.items_total.store((targets.len() + bins.len()) as u64, Ordering::Relaxed);
    prog.bytes_total.store(targets.iter().map(|t| t.bytes).sum::<u64>() + bins.iter().map(|b| bin_of(b).1.exclusive_alloc(b.1)).sum::<u64>(), Ordering::Relaxed);
    prog.set_phase(Phase::Deleting);
    let mut done = vec![false; targets.len()];
    let (mut bins_done, mut bins_emptied) = (0, 0);
    for b in &bins {
        if prog.stopped() {
            break;
        }
        let (e, t, f) = bin_of(b);
        let root: String = e.path.chars().take(3).collect();
        let bytes = t.exclusive_alloc(f);
        let started = Instant::now();
        prog.set_current(&e.path);
        prog.begin(bytes);
        // the bin may have grown since the scan (files just recycled)
        let size = if job.demo { None } else { platform::recycle_bin_size(&root) };
        let ok = if job.demo { Ok(()) } else { platform::empty_recycle_bin(&root) };
        match ok {
            Ok(()) => {
                let size = size.unwrap_or(bytes);
                out.rep.freed += size;
                *out.freed.entry(e.vol).or_default() += size;
                let l = &mut out.log[b.0];
                (l.removed, l.bytes, l.dest) = (l.removed + 1, l.bytes + size, Some(Dest::Freed));
                bins_emptied += 1;
                for &c in t.children(f) {
                    out.rep.removed.push(Removed { vol: e.vol, node: c, path: t.path(c), dest: Dest::Freed });
                }
            }
            Err(err) => out.err(Some(b.0), &e.path, err),
        }
        out.span(b.0, started);
        prog.tick(bytes);
        bins_done += 1;
    }
    if job.demo {
        // nothing is deleted; paced so the progress can be followed (about two seconds). Permanent
        // deletes begin as the engine begins them: the next while less than rmtree::WINDOW files
        // are left of those under way, so small ones are shown together
        let pace = Duration::from_micros((2_000_000 / targets.len().max(1) as u64).min(300_000));
        let start = Instant::now();
        let permanent = |t: &Target| t.linux.is_none() && (job.permanent || t.permanent);
        // begun so far, when each began, and the files of those under way
        let (mut begun, mut began, mut left) = (0, vec![start; targets.len()], 0);
        for (i, t) in targets.iter().enumerate() {
            if prog.stopped() {
                break;
            }
            while begun < targets.len() && (begun == i || (permanent(t) && permanent(&targets[begun]) && left < strata_core::rmtree::WINDOW)) {
                began[begun] = Instant::now();
                left += targets[begun].files.max(1);
                begun += 1;
            }
            prog.under_way.store(if permanent(t) { (begun - i) as u64 } else { 0 }, Ordering::Relaxed);
            prog.set_current(&t.path);
            prog.begin(t.bytes);
            if let Some(wait) = (pace * (i as u32 + 1)).checked_sub(start.elapsed()) {
                std::thread::sleep(wait);
            }
            let dest = match &t.linux {
                Some(_) => Dest::InsideWsl,
                None if permanent(t) => Dest::Freed,
                None => Dest::Recycled,
            };
            out.removed(t, dest, t.bytes);
            out.span(t.entry, began[i]);
            prog.tick(t.bytes);
            left -= t.files.max(1);
            done[i] = true;
        }
        prog.under_way.store(0, Ordering::Relaxed);
        if !prog.stopped() {
            out.rep.commands = cmds.len();
            out.rep.compacting = disks.iter().map(|d| d.0.clone()).collect();
            for c in &mut out.cmds {
                c.started = true;
            }
        }
    } else {
        delete(job, &targets, &mut done, elevated, &mut out);
        if !prog.stopped() {
            out.places = place_recs(&job.places, &out.cmds);
            run_commands(job, &cmds, &disks, &mut out);
            // a place belongs to the commands that started (each stays where the windows know it)
            let started: Vec<bool> = out.cmds.iter().map(|c| c.started).collect();
            out.places.iter_mut().for_each(|p| p.commands.retain(|&c| started[c]));
        }
    }
    let stopped = prog.stopped();
    // what a stop left untouched or half done
    let mut pending = vec![0usize; job.entries.len()];
    for (t, _) in targets.iter().zip(&done).filter(|x| !*x.1) {
        pending[t.entry] += 1;
    }
    for b in &bins[bins_done..] {
        pending[b.0] += 1;
    }
    // an entry inside another one goes (or stays) with it
    let index: FxHashMap<(usize, u32), usize> = targets.iter().enumerate().map(|(i, t)| ((t.vol, t.node), i)).collect();
    for (e, at) in inside {
        if let Some(&i) = index.get(&at).filter(|_| out.log[e].targets == 0) {
            out.log[e].within = Some(job.entries[targets[i].entry].label.clone());
            pending[e] += !done[i] as usize;
        }
    }
    let mut rep = out.rep;
    for (ei, e) in job.entries.iter().enumerate().filter(|x| x.1.on) {
        let l = &mut out.log[ei];
        let is_cmd = e.mode == Clean::Command;
        // a command not started: stopped before it, or it failed to start
        l.command = e.cmd.as_ref().filter(|_| is_cmd).and_then(|c| out.cmds.iter().position(|x| x.compact.is_none() && x.text == c.text && x.shell == c.shell));
        let cmd_missed = is_cmd && !l.command.is_some_and(|c| out.cmds[c].started);
        let none_went = l.removed == 0 && l.bytes == 0;
        l.status = if !prepared[ei] || (cmd_missed && stopped) || (l.targets.max(l.within.is_some() as usize) > 0 && pending[ei] >= l.targets.max(1) && none_went) {
            Status::NotRun
        } else if pending[ei] > 0 {
            Status::Partial
        } else if cmd_missed || (none_went && l.error_count() > 0) {
            Status::Failed
        } else if l.error_count() > 0 || l.gone > 0 {
            Status::Partial
        } else if is_cmd && !job.demo {
            // how it ends comes later (see `Run::take`)
            Status::Unknown
        } else {
            Status::Done
        };
        if !prepared[ei] || pending[ei] > 0 || (cmd_missed && stopped) {
            rep.skipped.push(e.label.clone());
        }
        l.label = e.label.clone();
        l.group = e.group.clone();
        l.insight = e.origin.insight.clone();
        l.rule = e.origin.rule.clone();
        l.safety = e.origin.safety;
        l.ticked = Some(if e.origin.suggested { Ticked::Default } else { Ticked::User });
        l.path = e.path.clone();
        (l.distro, l.linux) = e.linux.clone().unzip();
        l.mode = match &e.mode {
            Clean::Delete => "delete".into(),
            Clean::Contents => "contents".into(),
            Clean::OlderThan(d) => format!("older than {d} days"),
            Clean::Command => "command".into(),
            Clean::None => "none".into(),
        };
        l.cmd = e.cmd.as_ref().map(|c| c.text.clone());
        l.admin = e.admin;
        l.danger = e.danger.clone();
        l.planned = e.bytes;
        (l.start_ms, l.ms) = out.spans[ei].map(|(a, b)| (a, b - a)).unwrap_or_default();
    }
    rep.items = targets.len() + bins.len();
    rep.items_done = done.iter().filter(|d| **d).count() + bins_done;
    let went: FxHashSet<(usize, u32)> = rep.removed.iter().filter(|r| r.dest != Dest::Gone).map(|r| (r.vol, r.node)).collect();
    rep.items_removed = targets.iter().filter(|t| went.contains(&(t.vol, t.node))).count() + bins_emptied;
    rep.cancelled = stopped && !rep.skipped.is_empty();
    rep.ms = prog.started.elapsed().as_millis() as u64;
    // the record for the cleanup history
    run.ended = strata_core::fmt::now_secs();
    run.ms = rep.ms;
    run.permanent = job.permanent;
    run.cancelled = rep.cancelled;
    run.elevated = elevated;
    run.demo = job.demo;
    run.version = env!("CARGO_PKG_VERSION").into();
    run.entries = job.entries.iter().zip(out.log).filter(|x| x.0.on).map(|x| x.1).collect();
    run.unticked = job.entries.iter().filter(|e| !e.on).count();
    run.commands = out.cmds;
    run.places = out.places;
    run.docker = out.docker;
    run.compact_asked = disks.into_iter().map(|d| d.0).collect();
    run.compacting = rep.compacting.clone();
    run.errors = out.errors;
    (run.freed, run.recycled, run.wsl) = (rep.freed, rep.recycled, rep.wsl.iter().map(|x| x.1).sum());
    (run.items, run.items_removed) = (rep.items, rep.items_removed);
    for v in &mut run.volumes {
        v.commands_free_before = out.cmd_free.get(&v.vol).copied();
        if job.demo {
            v.free_after = v.free_before.map(|f| f + out.freed.get(&v.vol).copied().unwrap_or(0));
        } else if v.live {
            #[cfg(windows)]
            {
                v.free_after = strata_core::win::volume_info(&v.root).map(|i| i.free);
            }
        }
    }
    rep.run = run;
    rep
}

/// Files and folders under `n` that are not on disk any more, listing at
/// most `cap` folders (one listing per folder, not a look per file; no
/// recursion, however deep the tree). Only what is surely gone counts: a
/// name the scan could not keep exactly (stored with U+FFFD) is taken as
/// still there.
fn gone_inside(t: &Tree, n: u32, mut cap: usize, out: &mut Vec<u32>) {
    let mut stack = vec![n];
    while let Some(d) = stack.pop() {
        if cap == 0 {
            return;
        }
        cap -= 1;
        let Ok(rd) = std::fs::read_dir(platform::exact_path(&t.path(d))) else { continue };
        let names: FxHashSet<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        for &c in t.children(d) {
            let node = t.node(c);
            if node.flags & (flags::DELETED | flags::VIRTUAL) != 0 {
                continue;
            }
            let name = t.name(c);
            if names.contains(name) {
                if node.is_dir() && node.child_count > 0 {
                    stack.push(c);
                }
            } else if !name.contains('\u{FFFD}') && !platform::exists_exact(&t.path(c)) {
                out.push(c);
            }
        }
    }
}

/// What a folder deleted in part inside WSL lost, from what it kept: every
/// file and folder below `n` except those on the way to something kept, and
/// all in a folder not looked into. Where a kept name cannot be found in the
/// tree (or was not kept exactly), all in the folder it is in counts as kept.
fn gone_except(t: &Tree, n: u32, left: &platform::RmLeft) -> Vec<u32> {
    let (mut on_way, mut whole) = (FxHashSet::default(), FxHashSet::default());
    for (p, untouched) in left.kept.iter().map(|p| (p, false)).chain(left.untouched.iter().map(|p| (p, true))) {
        let mut x = n;
        let mut found = true;
        for c in p.split('/').filter(|c| !c.is_empty()) {
            on_way.insert(x);
            match t.find_child_exact(x, c).filter(|_| !c.contains('\u{FFFD}')) {
                Some(y) => x = y,
                None => {
                    found = false;
                    break;
                }
            }
        }
        on_way.insert(x);
        if untouched || !found {
            whole.insert(x);
        }
    }
    let mut gone = Vec::new();
    let mut stack = vec![n];
    while let Some(x) = stack.pop() {
        if whole.contains(&x) {
            continue;
        }
        for &c in t.children(x) {
            if t.node(c).flags & (flags::DELETED | flags::VIRTUAL) != 0 {
                continue;
            }
            if on_way.contains(&c) {
                stack.push(c);
            } else {
                gone.push(c);
            }
        }
    }
    gone
}

/// Deletes the targets on Windows and inside WSL, marking each one dealt with.
fn delete(job: &Job, targets: &[Target], done: &mut [bool], elevated: bool, out: &mut Out) {
    let prog = &*job.progress;
    // WSL deletions grouped per distro
    let mut by_distro: FxHashMap<String, Vec<usize>> = FxHashMap::default();
    let mut win_perm: Vec<usize> = Vec::new();
    let mut win_bin: Vec<usize> = Vec::new();
    for (i, t) in targets.iter().enumerate() {
        match &t.linux {
            Some((_, lp)) if lp.is_empty() => {
                out.err(Some(t.entry), &t.path, "its path inside WSL is not known; kept".into());
                prog.tick(t.bytes);
                done[i] = true;
            }
            Some((d, _)) => by_distro.entry(d.clone()).or_default().push(i),
            None if t.admin && !elevated => {
                out.err(Some(t.entry), &t.path, "needs administrator rights (restart Strata as admin)".into());
                prog.tick(t.bytes);
                done[i] = true;
            }
            None if job.permanent || t.permanent => win_perm.push(i),
            None => win_bin.push(i),
        }
    }
    for (distro, list) in by_distro {
        if prog.stopped() {
            break;
        }
        // age picks are checked again inside the distro before they go
        let paths: Vec<(String, Option<i64>)> =
            list.iter().map(|&i| (targets[i].linux.as_ref().unwrap().1.clone(), targets[i].unchanged_since.map(|m| m as i64 * 60 + 59))).collect();
        prog.set_current(&targets[list[0]].path);
        prog.begin(list.iter().map(|&i| targets[i].bytes).sum());
        // the helper answers in order: the next path is the one being deleted
        let mut next = 0;
        let mut times = vec![Instant::now()];
        let res = platform::wsl_rm(&distro, &paths, &prog.cancel, &mut |_| {
            if let Some(&i) = list.get(next) {
                prog.tick(targets[i].bytes);
            }
            next += 1;
            times.push(Instant::now());
            if let Some(&i) = list.get(next) {
                prog.set_current(&targets[i].path);
            }
        });
        for (k, &i) in list.iter().enumerate() {
            let t = &targets[i];
            let lp = &t.linux.as_ref().unwrap().1;
            match res.iter().find(|(p, _)| p == lp).map(|x| &x.1) {
                // as the helper counted it: a tree of hard links (pnpm, Docker layers) frees nothing
                Some(a) if a.error.is_none() => out.removed(t, Dest::InsideWsl, a.freed),
                Some(a) => {
                    out.err(Some(t.entry), &t.path, a.error.clone().unwrap_or_default());
                    // a folder deleted in part: what went leaves the tree, what it freed counts
                    if let Some(left) = &a.left {
                        let tree = &job.snap[&t.vol].1;
                        let gone = if left.more { Vec::new() } else { gone_except(tree, t.node, left) };
                        out.partly(t, tree, gone, Some(a.freed));
                    }
                }
                // never handed over: stopped before
                None => continue,
            }
            out.span(t.entry, times.get(k).copied().unwrap_or(times[0]));
            done[i] = true;
        }
    }
    for (list, permanent) in [(win_perm, true), (win_bin, false)] {
        // permanent deletes are handed over together: the next begins as those under way near
        // their end, so small ones go together and a stop leaves few part-deleted; the Recycle Bin
        // goes in batches of about half a second: few calls, yet quick to stop; a stop waits for
        // the batch being recycled, so a folder with many files goes alone
        let (mut at, mut batch) = (0, 4);
        while at < list.len() && !prog.stopped() {
            let (mut end, mut files) = (at, 0);
            while end < list.len() && (permanent || (end - at < batch && (end == at || files + targets[list[end]].files.max(1) <= BATCH_FILES))) {
                files += targets[list[end]].files.max(1);
                end += 1;
            }
            let chunk = &list[at..end];
            at = end;
            let started = Instant::now();
            prog.set_current("");
            prog.begin(chunk.iter().map(|&i| targets[i].bytes).sum());
            let paths: Vec<String> = chunk.iter().map(|&i| targets[i].path.clone()).collect();
            // when each item was looked at once more and began, and when it ended and so was
            // ticked (permanent deletes go in turn and tick as they go)
            let begun: Vec<OnceLock<Instant>> = chunk.iter().map(|_| OnceLock::new()).collect();
            let ended: Vec<OnceLock<Instant>> = chunk.iter().map(|_| OnceLock::new()).collect();
            let mut res = if permanent {
                // an item's bytes spread evenly over its files: smooth, and right however its files share links
                let share: Vec<u64> = chunk.iter().map(|&i| targets[i].bytes / targets[i].files.max(1)).collect();
                let acc: Vec<AtomicU64> = chunk.iter().map(|_| AtomicU64::new(0)).collect();
                let files: Vec<u64> = chunk.iter().map(|&i| targets[i].files).collect();
                // found fine as it began, and so being deleted until it ends
                let going: Vec<AtomicBool> = chunk.iter().map(|_| AtomicBool::new(false)).collect();
                // the first item not ended, shown as the current one while it is being deleted
                let next = parking_lot::Mutex::new(0usize);
                platform::delete_permanent_ex(
                    &paths,
                    &files,
                    &prog.cancel,
                    // looked at once more right as it begins, however long the items before it took
                    &|k| {
                        let _ = begun[k].set(Instant::now());
                        let kept = check(&targets[chunk[k]]);
                        if kept.is_none() {
                            going[k].store(true, Ordering::Relaxed);
                            prog.under_way.fetch_add(1, Ordering::Relaxed);
                            if *next.lock() == k {
                                prog.set_current(&paths[k]);
                            }
                        }
                        kept
                    },
                    &|k| {
                        // never more than the item: it may hold more files than at the scan
                        let cap = targets[chunk[k]].bytes;
                        if let Ok(was) = acc[k].try_update(Ordering::Relaxed, Ordering::Relaxed, |a| (a < cap).then(|| (a + share[k]).min(cap))) {
                            prog.partial.fetch_add((was + share[k]).min(cap) - was, Ordering::Relaxed);
                        }
                    },
                    &|k, r| {
                        if going[k].load(Ordering::Relaxed) {
                            prog.under_way.fetch_sub(1, Ordering::Relaxed);
                        }
                        // a stopped one keeps what went of it, and is not dealt with
                        if !matches!(r, Deleted::NotStarted | Deleted::Stopped(_)) {
                            prog.tick_rest(targets[chunk[k]].bytes, acc[k].load(Ordering::Relaxed));
                        }
                        let _ = ended[k].set(Instant::now());
                        let mut n = next.lock();
                        while ended.get(*n).is_some_and(|e| e.get().is_some()) {
                            *n += 1;
                        }
                        // none while the next one is looked at, or once a stop leaves it alone
                        prog.set_current(if going.get(*n).is_some_and(|g| g.load(Ordering::Relaxed)) { &paths[*n] } else { "" });
                    },
                )
            } else {
                // looked at again, all at once (an age pick walks its folder), until a stop
                let kept: Vec<Option<Deleted>> =
                    platform::delete_pool().install(|| chunk.par_iter().map(|&i| if prog.stopped() { Some(Deleted::NotStarted) } else { check(&targets[i]) }).collect());
                let go: Vec<String> = paths.iter().zip(&kept).filter(|x| x.1.is_none()).map(|x| x.0.clone()).collect();
                if let Some(p) = go.first() {
                    prog.set_current(p);
                }
                let mut went = if go.is_empty() { Vec::new() } else { platform::recycle(&go) }.into_iter();
                kept.into_iter().map(|k| k.or_else(|| went.next()).unwrap_or(Deleted::Failed("no result from Windows".into()))).collect()
            };
            res.resize(chunk.len(), Deleted::Failed("no result from Windows".into()));
            // looked at by path, all at once: what went of an item deleted in part is found by a walk of
            // what is left of it, so several stopped together do not keep "Stopping…" up one after another
            let res: Vec<(Deleted, Option<Vec<u32>>)> = platform::delete_pool().install(|| {
                chunk
                    .par_iter()
                    .zip(res)
                    .map(|(&i, r)| {
                        let t = &targets[i];
                        let r = match r {
                            // went all the same (removed by someone else, or the error came after)
                            Deleted::Failed(_) if !platform::exists_exact(&t.path) => Deleted::Done,
                            r => r,
                        };
                        let walk = (permanent && matches!(r, Deleted::Failed(_) | Deleted::Stopped(_))).then(|| {
                            let mut gone = Vec::new();
                            gone_inside(&job.snap[&t.vol].1, t.node, 20_000, &mut gone);
                            gone
                        });
                        (r, walk)
                    })
                    .collect()
            });
            for (k, (&i, (r, walk))) in chunk.iter().zip(res).enumerate() {
                let t = &targets[i];
                let (from, to) = (begun[k].get().copied().unwrap_or(started), ended[k].get().copied());
                let (err, finished) = match r {
                    // stopped before it began
                    Deleted::NotStarted => continue,
                    Deleted::Done => (None, true),
                    // nothing (more) was deleted where the path leads now, or it was left alone
                    Deleted::Failed(e) | Deleted::Moved(e) | Deleted::Kept(e) => (Some(e), true),
                    Deleted::Gone => {
                        // a path that is not there is reported, never counted as cleaned
                        out.removed(t, Dest::Gone, 0);
                        (Some("not found; it was moved or deleted in the meantime".into()), true)
                    }
                    // stopped half-way: not done, and not an error unless a part failed
                    Deleted::Stopped(e) => (e, false),
                };
                match err {
                    None if finished => out.removed(t, if permanent { Dest::Freed } else { Dest::Recycled }, t.bytes),
                    e => {
                        if let Some(e) = e {
                            out.delete_err(t, e);
                        }
                        // what did go of a folder leaves the tree all the same
                        if let Some(gone) = walk {
                            out.partly(t, &job.snap[&t.vol].1, gone, None);
                        }
                    }
                }
                out.span_to(t.entry, from, to.unwrap_or_else(Instant::now));
                if finished {
                    // ticked once: as it ended (permanent), or here
                    if to.is_none() {
                        prog.tick(t.bytes);
                    }
                    done[i] = true;
                }
            }
            match started.elapsed().as_millis() {
                0..250 => batch = (batch * 2).min(256),
                1000.. => batch = (batch / 2).max(1),
                _ => {}
            }
        }
    }
}

/// Looks at a target once more just before it goes (by path, as the scan
/// saw it): None to go on, else what becomes of it instead.
fn check(t: &Target) -> Option<Deleted> {
    if t.path.contains('\u{FFFD}') {
        // a name the scan could not keep exactly: it cannot be reached by this path
        return Some(Deleted::Kept("its name has characters that cannot be passed on; delete it in Explorer".into()));
    }
    if !platform::exists_exact(&t.path) {
        return Some(Deleted::Gone);
    }
    // picked for being old, but written to since the scan: kept
    match t.unchanged_since.map(|m| platform::changed_after(&t.path, m, 200_000)) {
        None | Some(Ok(false)) => None,
        Some(Ok(true)) => Some(Deleted::Kept("changed since the scan, so it is no longer old; kept".into())),
        Some(Err(why)) => Some(Deleted::Kept(format!("{why}; kept"))),
    }
}

/// The places of `cmds` as the history keeps them.
fn place_recs(places: &[CmdPlace], cmds: &[CmdRec]) -> Vec<PlaceRec> {
    let of = |by: &By| {
        cmds.iter().position(|c| match by {
            By::Cmd(text, shell) => c.compact.is_none() && &c.text == text && &c.shell == shell,
            By::Compact(d) => c.compact.as_ref() == Some(d),
        })
    };
    let rec = |p: &CmdPlace| {
        let mut commands: Vec<usize> = p.by.iter().filter_map(of).collect();
        commands.sort_unstable();
        commands.dedup();
        let (distro, linux) = p.linux.clone().unzip();
        PlaceRec { path: p.path.clone(), name: p.name.clone(), distro, disk: p.disk, commands, vol: p.vol, linux, docker: p.docker, ..Default::default() }
    };
    places.iter().map(rec).filter(|p| !p.commands.is_empty()).collect()
}

/// Commands that run in one shell, in the order they came.
struct Group {
    shell: String,
    admin: bool,
    steps: Vec<Step>,
}

/// Starts the plan's commands and the compaction, until a stop. The places
/// they work on are measured right before (those inside WSL by the window).
fn run_commands(job: &Job, cmds: &[Cmd], disks: &[(String, String)], out: &mut Out) {
    let prog = &*job.progress;
    prog.set_phase(Phase::Commands);
    // links (steam://uninstall/…) open one by one; the app behind them asks itself
    for (i, c) in cmds.iter().enumerate().filter(|c| c.1.shell == "url") {
        if prog.stopped() {
            return;
        }
        match platform::open_link(&c.text) {
            Ok(()) => {
                out.rep.commands += 1;
                out.cmds[i].started = true;
            }
            Err(e) => out.err(None, &c.text, e),
        }
    }
    // compaction and anything else that shuts WSL down goes last
    let (late, early): (Vec<(usize, &Cmd)>, Vec<(usize, &Cmd)>) = cmds.iter().enumerate().filter(|c| c.1.shell != "url").partition(|c| c.1.text.contains("wsl --shutdown"));
    // commands grouped per shell (and elevation level)
    let mut groups: Vec<Group> = Vec::new();
    for (i, c) in &early {
        let step = (*i, c.text.clone());
        match groups.iter_mut().find(|g| g.shell == c.shell && g.admin == c.admin) {
            Some(g) => g.steps.push(step),
            None => groups.push(Group { shell: c.shell.clone(), admin: c.admin, steps: vec![step] }),
        }
    }
    let ps_steps = |steps: &[Step]| steps.iter().map(|(i, t)| cmdscript::ps_step(*i, "", t)).collect::<String>();
    let texts = |steps: &[Step]| steps.iter().map(|s| s.1.as_str()).collect::<Vec<_>>().join("; ");
    if disks.is_empty() && late.is_empty() {
        for (n, g) in groups.iter().enumerate() {
            let ids: Vec<usize> = g.steps.iter().map(|s| s.0).collect();
            let Some(mut w) = prepare(job, n, &ids, out) else { return };
            let r = w.dir.clone().and_then(|dir| {
                let at = dir.to_string_lossy().into_owned();
                let child = match g.shell.strip_prefix("wsl:") {
                    Some(d) => {
                        let places = linux_places(&out.places, d, &ids);
                        w.linux = places.iter().map(|p| p.0).collect();
                        let name = cmdrun::write_script(&dir, 0, &cmdscript::bash_script(&g.steps, &places, true))?;
                        platform::wsl_window(d, g.admin, &at, &name)?
                    }
                    None => platform::powershell_window(&cmdscript::ps_script(&at, &ps_steps(&g.steps)), g.admin)?,
                };
                Ok(w.opened(dir, child, ids.clone(), false))
            });
            match r {
                Ok(w) => {
                    out.rep.commands += ids.len();
                    ids.iter().for_each(|&i| out.cmds[i].started = true);
                    out.rep.windows.push(Arc::new(w));
                }
                Err(e) => out.err(None, &texts(&g.steps), e),
            }
            prog.set_phase(Phase::Commands);
        }
        return;
    }
    // WSL and Docker Desktop get shut down: everything runs in one window, in order,
    // so nothing is cut off and the disks are compacted after the space is freed
    let compact: Vec<usize> = (0..disks.len()).map(|k| cmds.len() + k).collect();
    let mut ids: Vec<usize> = early.iter().chain(&late).map(|c| c.0).chain(compact.iter().copied()).collect();
    let Some(mut w) = prepare(job, 0, &ids, out) else { return };
    let mut script = |dir: &std::path::Path, ids: &mut Vec<usize>, out: &mut Out| {
        let at = dir.to_string_lossy().into_owned();
        let mut ps = String::new();
        for (n, g) in groups.iter().enumerate() {
            let Some(d) = g.shell.strip_prefix("wsl:") else {
                ps.push_str(&ps_steps(&g.steps));
                continue;
            };
            let mine: Vec<usize> = g.steps.iter().map(|s| s.0).collect();
            let places = linux_places(&out.places, d, &mine);
            match cmdrun::write_script(dir, n, &cmdscript::bash_script(&g.steps, &places, false)) {
                Ok(name) => {
                    w.linux.extend(places.iter().map(|p| p.0));
                    ps.push_str(&cmdscript::ps_wsl(d, g.admin, &at, &name, &g.steps));
                }
                Err(e) => {
                    ids.retain(|i| !mine.contains(i));
                    out.err(None, &texts(&g.steps), e);
                }
            }
        }
        if w.docker {
            ps.push_str(cmdscript::PS_DOCKER);
        }
        ps.push_str(&ps_steps(&late.iter().map(|(i, c)| (*i, c.text.clone())).collect::<Vec<_>>()));
        if !disks.is_empty() {
            let names: Vec<&str> = disks.iter().map(|d| d.0.as_str()).collect();
            ps.push_str(&format!("Write-Host ''; Write-Host {} -ForegroundColor Cyan\n", insights::ps_single_quoted(&format!("> compacting {}", names.join(", ")))));
            ps.push_str(&format!("{}\n", insights::compact_prepare(disks)));
            for (&i, (d, vhdx)) in compact.iter().zip(disks) {
                ps.push_str(&cmdscript::ps_step(i, &format!("compact {d}"), &insights::compact_disk(vhdx)));
            }
        }
        cmdscript::ps_script(&at, &ps)
    };
    if !disks.is_empty() {
        prog.set_phase(Phase::Compacting);
    }
    let admin = !disks.is_empty() || cmds.iter().any(|c| c.admin);
    let r = w.dir.clone().and_then(|dir| {
        let ps = script(&dir, &mut ids, out);
        let child = platform::powershell_window(&ps, admin)?;
        Ok((dir, child))
    });
    match r {
        Ok((dir, child)) => {
            out.rep.commands += ids.iter().filter(|&&i| i < cmds.len()).count();
            out.rep.compacting = disks.iter().map(|d| d.0.clone()).collect();
            ids.iter().for_each(|&i| out.cmds[i].started = true);
            out.rep.windows.push(Arc::new(w.opened(dir, child, ids, true)));
        }
        Err(e) => out.err(None, if disks.is_empty() { "commands" } else { "compacting the WSL disk" }, e),
    }
}

/// What `prepare` found out for a window not open yet.
struct Prepared {
    dir: Result<std::path::PathBuf, String>,
    linux: Vec<usize>,
    docker: bool,
    drives: Vec<(usize, String)>,
}

impl Prepared {
    fn opened(&self, dir: std::path::PathBuf, child: platform::Child, cmds: Vec<usize>, shutdown: bool) -> Window {
        Window { dir, child, cmds, linux: self.linux.clone(), docker: self.docker, shutdown, drives: self.drives.clone() }
    }
}

/// Looks at everything commands `ids` work on right before their window `n`
/// opens: the size of their places on Windows not measured yet (another window
/// may work on them too), Docker's figures, the free space of the drives. None
/// when it was stopped meanwhile.
fn prepare(job: &Job, n: usize, ids: &[usize], out: &mut Out) -> Option<Prepared> {
    let prog = &*job.progress;
    if prog.stopped() {
        return None;
    }
    let mine = |p: &PlaceRec| p.commands.iter().any(|c| ids.contains(c));
    prog.set_phase(Phase::Measuring);
    let mut vols: Vec<usize> = out.places.iter().filter(|p| mine(p)).map(|p| p.vol).collect();
    vols.sort_unstable();
    vols.dedup();
    for &v in &vols {
        let todo: Vec<usize> =
            (0..out.places.len()).filter(|&i| out.places[i].vol == v && out.places[i].distro.is_none() && out.places[i].before.is_none() && mine(&out.places[i])).collect();
        let paths: Vec<String> = todo.iter().map(|&i| out.places[i].path.clone()).collect();
        for (i, size) in todo.into_iter().zip(sizes(&paths, &job.disks, prog)) {
            out.places[i].before = size;
        }
    }
    // Docker's figures around its own commands; a compaction alone changes nothing in them
    let docker =
        out.places.iter().any(|p| p.docker && p.commands.iter().any(|&c| ids.contains(&c) && out.cmds[c].compact.is_none() && !out.cmds[c].text.contains("wsl --shutdown")));
    if docker && out.docker.is_none() {
        out.docker = Some(DockerRec { before: platform::docker_df(), after: None });
    }
    let drives: Vec<(usize, String)> = job.log.volumes.iter().filter(|v| v.live && vols.contains(&v.vol)).map(|v| (v.vol, v.root.clone())).collect();
    for (v, root) in &drives {
        if let Some(s) = platform::disk_space(root) {
            out.cmd_free.entry(*v).or_insert(s.free);
        }
    }
    if prog.stopped() {
        return None;
    }
    prog.set_current("");
    prog.set_phase(Phase::Commands);
    Some(Prepared { dir: cmdrun::result_dir(&out.id, n), linux: Vec::new(), docker, drives })
}

/// Bytes `paths` (on one volume) take on disk now, as a rescan counts them: 0
/// for one that is gone, None for one that cannot be read or after a stop.
fn sizes(paths: &[String], disks: &[String], prog: &CleanProgress) -> Vec<Option<u64>> {
    let Some(first) = paths.first() else { return Vec::new() };
    prog.set_current(first);
    let inside: Vec<String> = disks.iter().filter(|d| paths.iter().any(|p| strata_core::walk::below(d, p, true).is_some())).cloned().collect();
    let walk = strata_core::walk::Progress::default();
    let fresh = std::thread::scope(|s| {
        let h = s.spawn(|| platform::rescan_paths(paths, &inside, &walk));
        while !h.is_finished() {
            if prog.stopped() {
                walk.cancel.store(true, Ordering::Relaxed);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        h.join().ok()
    });
    let Some(t) = fresh.filter(|_| !prog.stopped()) else { return vec![None; paths.len()] };
    paths
        .iter()
        .map(|p| match t.find_child_exact(t.root, p) {
            Some(c) => (t.node(c).flags & flags::ERROR == 0).then(|| t.node(c).alloc),
            None => Some(0),
        })
        .collect()
}

/// The places inside distro `d` commands `ids` work on: (index, Linux path).
/// One whose name the scan could not keep exactly is left out.
fn linux_places(places: &[PlaceRec], d: &str, ids: &[usize]) -> Vec<(usize, String)> {
    let here = |p: &PlaceRec| p.distro.as_deref() == Some(d) && p.commands.iter().any(|c| ids.contains(c));
    places.iter().enumerate().filter(|(_, p)| here(p)).filter_map(|(i, p)| Some((i, p.linux.clone().filter(|l| !l.is_empty() && !l.contains('\u{FFFD}'))?))).collect()
}

/// Sampled then full hashing (within a read budget) of size-matched files,
/// on Windows directly and inside WSL through the helper.
type HashKey = (String, u64, u32, bool);

/// Content hashes keyed by (path, size, mtime, full) so rescans and new
/// analysis passes do not read the same files again. Persisted between runs.
static HASHES: parking_lot::Mutex<Option<FxHashMap<HashKey, String>>> = parking_lot::Mutex::new(None);

fn hash_cache_path() -> std::path::PathBuf {
    platform::data_dir().join("hashes.lz4")
}

fn with_cache<R>(f: impl FnOnce(&mut FxHashMap<HashKey, String>) -> R) -> R {
    let mut g = HASHES.lock();
    let m = g.get_or_insert_with(|| {
        std::fs::read(hash_cache_path())
            .ok()
            .and_then(|b| lz4_flex::decompress_size_prepended(&b).ok())
            .and_then(|b| serde_json::from_slice::<Vec<(HashKey, String)>>(&b).ok())
            .map(|v| v.into_iter().collect())
            .unwrap_or_default()
    });
    f(m)
}

/// What the session keeps beside `HASHES`. Sample hashes of files under
/// `SMALL_FILE`, which folder checks read by the thousand: cheap to read
/// again, so kept for the session only and the cache on disk stays small
/// (same key as `HASHES`).
#[derive(Default)]
struct Session {
    small: FxHashMap<HashKey, String>,
    /// `HASHES` keys used or added this session (by their hash): what an overfull cache keeps.
    touched: FxHashSet<u64>,
    /// `HASHES` changed since it was read or saved.
    dirty: bool,
}
static SESSION: parking_lot::Mutex<Option<Session>> = parking_lot::Mutex::new(None);
const SMALL_FILE: u64 = 1 << 20;

fn key_id(k: &HashKey) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    k.hash(&mut h);
    h.finish()
}

/// Both caches: (persisted, this session's).
fn with_caches<R>(f: impl FnOnce(&mut FxHashMap<HashKey, String>, &mut Session) -> R) -> R {
    with_cache(|m| {
        let mut s = SESSION.lock();
        f(m, s.get_or_insert_with(Session::default))
    })
}

/// Writes `HASHES` when it changed. Keys of files changed or gone pile up: an
/// overfull cache keeps what this session used, not nothing.
fn save_hash_cache() {
    with_caches(|m, s| {
        // tests never write the user's cache
        if !s.dirty || cfg!(test) {
            return;
        }
        s.dirty = false;
        if m.len() > 200_000 {
            m.retain(|k, _| s.touched.contains(&key_id(k)));
        }
        let v: Vec<(&HashKey, &String)> = m.iter().collect();
        if let Ok(js) = serde_json::to_vec(&v) {
            let p = hash_cache_path();
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(p, lz4_flex::compress_prepend_size(&js));
        }
    });
}

/// Content id of a hash's hex digits (the first 128 bits; a sample hash has just those).
fn hash_id(hex: &str) -> Option<u128> {
    u128::from_str_radix(hex.get(..32)?, 16).ok()
}

/// Bytes read in full at most to confirm the matches of one search.
pub const READ_BUDGET: u64 = 24 << 30;

/// Duplicate files among the size groups and duplicate folders among the
/// folder candidates (`dupes::folder_groups`): (files, folders). Every file
/// involved gets a sampled hash; the most wasteful matches get full hashes
/// within a read budget of `budget` bytes, files first, folders from what is
/// left. `stats` counts what was read and what was not.
pub fn find_duplicates(
    t: &Tree,
    groups: &[Vec<u32>],
    folders: &[Vec<u32>],
    budget: u64,
    cancel: &AtomicBool,
    stats: &mut Stats,
) -> (Vec<strata_core::dupes::DupGroup>, Vec<strata_core::dupes::DupGroup>) {
    use strata_core::dupes::{confirm_folders, folder_files, DupGroup};
    let stop = || cancel.load(Ordering::Relaxed);
    let hash_nodes = |nodes: &[u32], full: bool, stats: &mut Stats| -> FxHashMap<u32, String> {
        let mut out = FxHashMap::default();
        let mut local: Vec<(u32, String)> = Vec::new();
        let mut linux: FxHashMap<String, Vec<(u32, String)>> = FxHashMap::default();
        let key = |n: u32, p: &str| -> HashKey { (p.to_string(), t.node(n).size, t.node(n).mtime, full) };
        let small = |n: u32| !full && t.node(n).size < SMALL_FILE;
        with_caches(|m, s| {
            for &n in nodes {
                let p = t.path(n);
                let k = key(n, &p);
                let hit = if small(n) {
                    s.small.get(&k).cloned()
                } else {
                    let h = m.get(&k).cloned();
                    if h.is_some() {
                        s.touched.insert(key_id(&k));
                    }
                    h
                };
                if let Some(h) = hit {
                    stats.hashed(t, n, full, Hashed::Cached);
                    out.insert(n, h);
                    continue;
                }
                match t.graft_of(n) {
                    Some(g) => linux.entry(g.distro.clone()).or_default().push((n, t.linux_path(n).unwrap_or_default())),
                    None => local.push((n, p)),
                }
            }
        });
        let mut fresh: Vec<(u32, String)> = Vec::new();
        let paths: Vec<String> = local.iter().map(|x| x.1.clone()).collect();
        for ((n, _), h) in local.iter().zip(platform::hash_local(&paths, full, cancel)) {
            if let Some(h) = h {
                fresh.push((*n, h));
            }
        }
        for (distro, list) in linux {
            if stop() {
                break;
            }
            let paths: Vec<String> = list.iter().map(|x| x.1.clone()).collect();
            for ((n, _), h) in list.iter().zip(platform::wsl_hash(&distro, &paths, full)) {
                if let Some(h) = h {
                    fresh.push((*n, h));
                }
            }
        }
        with_caches(|m, s| {
            if s.small.len() > 300_000 {
                s.small.clear();
            }
            for (n, h) in fresh {
                stats.hashed(t, n, full, Hashed::Read);
                let k = key(n, &t.path(n));
                if small(n) {
                    s.small.insert(k, h.clone());
                } else {
                    s.touched.insert(key_id(&k));
                    s.dirty = true;
                    m.insert(k, h.clone());
                }
                out.insert(n, h);
            }
        });
        for &n in nodes.iter().filter(|&n| !out.contains_key(n)) {
            stats.hashed(t, n, full, Hashed::Unreadable);
        }
        out
    };
    // and every file below the folder candidates, for their content check
    let extra = folder_files(t, groups, folders);
    let all: Vec<u32> = groups.iter().flatten().chain(&extra).copied().collect();
    let partial = hash_nodes(&all, false, stats);
    stats.sampled(t, groups, &extra, |n| partial.contains_key(&n));
    let mut cands: Vec<Vec<u32>> = Vec::new();
    for g in groups {
        let mut by: FxHashMap<&str, Vec<u32>> = FxHashMap::default();
        for n in g {
            if let Some(h) = partial.get(n) {
                by.entry(h.as_str()).or_default().push(*n);
            }
        }
        cands.extend(by.into_values().filter(|v| v.len() >= 2));
    }
    cands.sort_by_key(|g| std::cmp::Reverse(t.node(g[0]).size * (g.len() as u64 - 1)));
    if stop() {
        return (Vec::new(), Vec::new());
    }
    // full hashes for the most wasteful groups within a read budget, in one batch
    // (one helper start per distro instead of one per group)
    stats.figures.read_budget.limit = budget;
    let mut left = budget;
    let mut chosen: Vec<Vec<u32>> = Vec::new();
    let mut files = Vec::new();
    for g in cands {
        let cost = t.node(g[0]).size * g.len() as u64;
        if cost <= left {
            left -= cost;
            chosen.push(g);
        } else {
            stats.figures.read_budget.unverified_groups.add(1, cost);
            files.push(DupGroup { size: t.node(g[0]).size, nodes: g, verified: false });
        }
    }
    let all: Vec<u32> = chosen.iter().flatten().copied().collect();
    let mut full = hash_nodes(&all, true, stats);
    for g in chosen {
        let mut by: FxHashMap<&str, Vec<u32>> = FxHashMap::default();
        for n in &g {
            if let Some(h) = full.get(n) {
                by.entry(h.as_str()).or_default().push(*n);
            }
        }
        for v in by.into_values().filter(|v| v.len() >= 2) {
            files.push(DupGroup { size: t.node(v[0]).size, nodes: v, verified: true });
        }
    }
    if stop() {
        save_hash_cache();
        return (Vec::new(), Vec::new());
    }
    // folders by sampled content; a sample of a small file is all of it
    let whole = |n: u32| t.node(n).size <= 3 * strata_core::hash::SAMPLE as u64;
    let sample = |n: u32| partial.get(&n).and_then(|h| hash_id(h)).map(|id| (id, whole(n)));
    let mut dirs: Vec<DupGroup> = Vec::new();
    // likely copies and the files of theirs not read in full yet
    let mut pending: Vec<(DupGroup, Vec<u32>)> = Vec::new();
    for g in confirm_folders(t, folders, sample) {
        if g.verified {
            dirs.push(g);
            continue;
        }
        let mut missing = Vec::new();
        for &m in &g.nodes {
            t.for_each_in(m, |c, nd| {
                if !nd.is_dir() && nd.child_count == 0 && !whole(c) && !full.contains_key(&c) {
                    missing.push(c);
                }
            });
        }
        pending.push((g, missing));
    }
    // full reads for the most wasteful within what the files left of the budget; the files
    // of a group nested in one picked before are read (and paid for) once
    pending.sort_by_key(|(g, _)| std::cmp::Reverse(t.node(g.nodes[0]).alloc * (g.nodes.len() as u64 - 1)));
    let mut read: Vec<u32> = Vec::new();
    let mut queued: FxHashSet<u32> = FxHashSet::default();
    let picked: Vec<bool> = pending
        .iter()
        .map(|(_, missing)| {
            let new: Vec<u32> = missing.iter().copied().filter(|n| !queued.contains(n)).collect();
            let cost: u64 = new.iter().map(|&n| t.node(n).size).sum();
            let fits = cost <= left;
            if fits {
                left -= cost;
                queued.extend(&new);
                read.extend(new);
            } else {
                stats.figures.read_budget.unverified_groups.add(1, cost);
            }
            fits
        })
        .collect();
    stats.figures.read_budget.used = budget - left;
    if !read.is_empty() && !stop() {
        full.extend(hash_nodes(&read, true, stats));
    }
    let content = |n: u32| if whole(n) { sample(n) } else { full.get(&n).and_then(|h| hash_id(h)).map(|id| (id, true)) };
    for ((g, missing), picked) in pending.into_iter().zip(picked) {
        // a file that could not be read leaves the match as it was
        if picked && missing.iter().all(|n| full.contains_key(n)) {
            dirs.extend(confirm_folders(t, &[g.nodes], content));
        } else {
            dirs.push(g);
        }
    }
    save_hash_cache();
    if stop() {
        return (Vec::new(), Vec::new());
    }
    (files, dirs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use strata_core::tree::{TreeBuilder, TreeInfo, NONE};

    const NOW: u32 = 100_000_000;
    const DAY: u32 = 1440;

    fn entry(t: &Tree, path: &str, mode: Clean, on: bool) -> CleanEntry {
        let n = t.resolve(path).unwrap();
        CleanEntry {
            vol: 0,
            node: n,
            path: t.path(n),
            linux: None,
            bytes: t.exclusive_alloc(n),
            label: path.into(),
            mode,
            cmd: None,
            admin: false,
            group: String::new(),
            origin: Default::default(),
            on,
            danger: None,
            keep: Vec::new(),
            dup: None,
        }
    }

    fn job(t: &Arc<Tree>, entries: Vec<CleanEntry>, keep: &[u32], permanent: bool, sid: Option<&str>) -> Job {
        let mut snap = FxHashMap::default();
        snap.insert(0, (1u64, t.clone()));
        let mut k = FxHashMap::default();
        k.insert(0, Arc::new(keep.iter().copied().collect::<FxHashSet<u32>>()));
        Job {
            entries,
            permanent,
            compact: vec![],
            snap,
            keep: k,
            excluded: vec![],
            disks: vec![],
            user_sid: sid.map(String::from),
            now: NOW,
            demo: true,
            progress: Default::default(),
            log: Run::default(),
            places: vec![],
        }
    }

    fn removed(rep: &CleanReport) -> Vec<String> {
        let mut v: Vec<String> = rep.removed.iter().map(|r| r.path.clone()).collect();
        v.sort();
        v
    }

    #[test]
    fn age_cleanup_goes_around_other_items() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let temp = b.push(root, "Temp", flags::DIR, 0, 0, 0);
        b.push(temp, "old.tmp", 0, 1000, 4096, NOW - 30 * DAY);
        b.push(temp, "new.tmp", 0, 1000, 4096, NOW - DAY);
        for d in ["gradio", "keepme", "listed-elsewhere"] {
            let x = b.push(temp, d, flags::DIR, 0, 0, 0);
            b.push(x, "f.bin", 0, 8192, 8192, NOW - 20 * DAY);
        }
        let t = Arc::new(b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() }));
        let entries = vec![
            entry(&t, "Temp", Clean::OlderThan(7), true),
            // ticked on its own as well: removed once, counted once
            entry(&t, "Temp\\gradio", Clean::Delete, true),
            // unticked: stays, although it is old
            entry(&t, "Temp\\keepme", Clean::Delete, false),
        ];
        let elsewhere = t.resolve("Temp\\listed-elsewhere").unwrap();
        let rep = execute(&job(&t, entries, &[elsewhere], true, None));
        assert_eq!(removed(&rep), vec!["C:\\Temp\\gradio".to_string(), "C:\\Temp\\old.tmp".to_string()]);
        assert_eq!(rep.freed, 4096 + 8192);
        assert_eq!(rep.gens.get(&0), Some(&1));
    }

    /// C:\\ProgramData\\…\\Packages with _Instances and a payload, and C:\\Temp
    /// with a file and a folder to exclude.
    fn vs_tree() -> Arc<Tree> {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let mut p = root;
        for c in ["ProgramData", "Microsoft", "VisualStudio", "Packages"] {
            p = b.push(p, c, flags::DIR, 0, 0, 0);
        }
        let inst = b.push(p, "_Instances", flags::DIR, 0, 0, 0);
        b.push(inst, "state.json", 0, 1000, 4096, NOW);
        let pay = b.push(p, "Foo,version=1", flags::DIR, 0, 0, 0);
        b.push(pay, "payload.vsix", 0, 8000, 8192, NOW);
        let temp = b.push(root, "Temp", flags::DIR, 0, 0, 0);
        b.push(temp, "junk.tmp", 0, 1000, 4096, NOW);
        let keep = b.push(temp, "keepme", flags::DIR, 0, 0, 0);
        b.push(keep, "f.bin", 0, 8192, 8192, NOW);
        Arc::new(b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() }))
    }

    #[test]
    fn what_an_item_keeps_stays() {
        let t = vs_tree();
        let pk = "ProgramData\\Microsoft\\VisualStudio\\Packages";
        let inst = t.resolve(&format!("{pk}\\_Instances")).unwrap();
        // kept by the item itself, and still kept when it is also excluded from insights
        for excluded in [vec![], vec![t.path(inst)]] {
            let mut e = entry(&t, pk, Clean::Delete, true);
            e.keep = vec![inst];
            let mut j = job(&t, vec![e], &[], true, None);
            j.excluded = excluded;
            let rep = execute(&j);
            assert_eq!(removed(&rep), vec![format!("C:\\{pk}\\Foo,version=1")]);
            assert_eq!(rep.freed, 8192);
        }
        // a file kept in a folder whose contents go (the trace a running client still writes)
        let mut e = entry(&t, "Temp", Clean::Contents, true);
        e.keep = vec![t.resolve("Temp\\junk.tmp").unwrap()];
        let rep = execute(&job(&t, vec![e], &[], true, None));
        assert_eq!((removed(&rep), rep.freed), (vec!["C:\\Temp\\keepme".to_string()], 8192));
    }

    #[test]
    fn excluded_folders_inside_a_swept_folder_stay() {
        let t = vs_tree();
        let mut j = job(&t, vec![entry(&t, "Temp", Clean::Contents, true)], &[], true, None);
        j.excluded = vec!["c:\\temp\\keepme".into()];
        assert_eq!(removed(&execute(&j)), vec!["C:\\Temp\\junk.tmp".to_string()]);
        // an excluded folder deleted by hand still goes, also inside another excluded one
        let mut j = job(&t, vec![entry(&t, "Temp\\keepme", Clean::Delete, true)], &[], true, None);
        j.excluded = vec!["C:\\Temp\\keepme".into(), "C:\\Temp".into()];
        assert_eq!(removed(&execute(&j)), vec!["C:\\Temp\\keepme".to_string()]);
    }

    #[test]
    fn recycle_bins_are_per_account() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let bin = b.push(root, "$Recycle.Bin", flags::DIR, 0, 0, 0);
        let me = b.push(bin, "S-1-5-21-1-2-3-1001", flags::DIR, 0, 0, 0);
        b.push(me, "$R1.bin", 0, 4096, 4096, NOW);
        let other = b.push(bin, "S-1-5-21-1-2-3-1002", flags::DIR, 0, 0, 0);
        b.push(other, "$R2.bin", 0, 8192, 8192, NOW);
        let t = Arc::new(b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() }));
        let entries = vec![entry(&t, "$Recycle.Bin\\S-1-5-21-1-2-3-1001", Clean::Contents, true), entry(&t, "$Recycle.Bin\\S-1-5-21-1-2-3-1002", Clean::Contents, true)];
        // the plan recycles, but nothing from a Recycle Bin goes back into one
        let rep = execute(&job(&t, entries, &[], false, Some("S-1-5-21-1-2-3-1001")));
        assert_eq!(rep.recycled, 0);
        assert_eq!(rep.freed, 4096 + 8192);
        assert_eq!(removed(&rep), vec!["C:\\$Recycle.Bin\\S-1-5-21-1-2-3-1001\\$R1.bin".to_string(), "C:\\$Recycle.Bin\\S-1-5-21-1-2-3-1002\\$R2.bin".to_string()]);
    }

    #[test]
    fn wsl_disks_are_never_swept() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let d = b.push(root, "Distros", flags::DIR, 0, 0, 0);
        b.push(d, "ext4.vhdx", 0, 1 << 30, 1 << 30, NOW - 400 * DAY);
        b.push(d, "notes.txt", 0, 100, 4096, NOW - 400 * DAY);
        let t = Arc::new(b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() }));
        let mut j = job(&t, vec![entry(&t, "Distros", Clean::Delete, true)], &[], true, None);
        j.disks = vec!["C:\\Distros\\ext4.vhdx".into()];
        let rep = execute(&j);
        assert_eq!(removed(&rep), vec!["C:\\Distros\\notes.txt".to_string()]);
    }

    #[test]
    fn every_entry_is_recorded() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let temp = b.push(root, "Temp", flags::DIR, 0, 0, 0);
        b.push(temp, "old.tmp", 0, 1000, 4096, NOW - 30 * DAY);
        let g = b.push(temp, "gradio", flags::DIR, 0, 0, 0);
        b.push(g, "f.bin", 0, 8192, 8192, NOW - 20 * DAY);
        let w = b.push(root, "Work", flags::DIR, 0, 0, 0);
        let nm = b.push(w, "node_modules", flags::DIR, 0, 0, 0);
        b.push(nm, "a.js", 0, 100, 4096, NOW);
        let t = Arc::new(b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() }));
        let mut cmd = entry(&t, "Temp", Clean::Command, true);
        cmd.cmd = Some(Cmd { text: "pnpm store prune".into(), shell: "powershell".into(), admin: false });
        let entries = vec![
            entry(&t, "Temp", Clean::OlderThan(7), true),
            // picked by age through Temp as well: counted here, where it is named
            entry(&t, "Temp\\gradio", Clean::Delete, true),
            entry(&t, "Work", Clean::Delete, true),
            // inside Work: goes with it
            entry(&t, "Work\\node_modules", Clean::Delete, true),
            entry(&t, "Work", Clean::Delete, false),
            cmd,
        ];
        let mut j = job(&t, entries, &[], true, None);
        j.log = Run { title: "Clean selected items".into(), kind: "insights".into(), ..Default::default() };
        let rep = execute(&j);
        let r = &rep.run;
        assert_eq!((r.title.as_str(), r.unticked, r.entries.len(), r.cancelled, r.demo), ("Clean selected items", 1, 5, false, true));
        assert_eq!((r.items, r.items_removed, r.freed), (3, 3, 4096 + 8192 + 4096));
        let e = |i: usize| (r.entries[i].targets, r.entries[i].removed, r.entries[i].bytes, r.entries[i].status, r.entries[i].dest);
        assert_eq!(e(0), (1, 1, 4096, Status::Done, Some(Dest::Freed)));
        assert_eq!(e(1), (1, 1, 8192, Status::Done, Some(Dest::Freed)));
        assert_eq!(e(2), (1, 1, 4096, Status::Done, Some(Dest::Freed)));
        assert_eq!(e(3), (0, 0, 0, Status::Done, None));
        assert_eq!(r.entries[3].within.as_deref(), Some("Work"));
        assert_eq!((r.entries[0].mode.as_str(), r.entries[0].files), ("older than 7 days", 1));
        assert_eq!(r.entries[4].mode, "command");
        assert_eq!(r.commands, vec![CmdRec { text: "pnpm store prune".into(), shell: "powershell".into(), started: true, ..Default::default() }]);
        assert!(r.started > 0 && r.ended >= r.started && r.version == env!("CARGO_PKG_VERSION"));
        // stopped before the start: nothing went, every entry says so
        let j2 = job(&t, j.entries.clone(), &[], true, None);
        j2.progress.cancel.store(true, Ordering::Relaxed);
        let r2 = execute(&j2).run;
        assert!(r2.cancelled && r2.entries.iter().all(|e| e.status == Status::NotRun) && r2.commands.iter().all(|c| !c.started));
    }

    #[test]
    fn what_holds_a_file_is_looked_for_where_it_can_be() {
        assert!(maybe_in_use(Some(32), "") && maybe_in_use(Some(5), "") && maybe_in_use(Some(0x80070020), ""));
        assert!(maybe_in_use(None, "not removed (in use, or cancelled)"));
        assert!(!maybe_in_use(Some(2), "") && !maybe_in_use(None, "the path is too long"));
        let d = std::env::temp_dir().join(format!("strata-inuse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("a.txt"), "a").unwrap();
        std::fs::write(d.join("sub").join("b.txt"), "b").unwrap();
        let p = |x: &str| d.join(x).to_string_lossy().into_owned();
        let root = d.to_string_lossy().into_owned();
        let sub = format!("sub{}b.txt", std::path::MAIN_SEPARATOR);
        // the file the message names, else every file in the folder, or the file itself
        assert_eq!(files_in_question(&root, &format!("{sub}: The process cannot access the file (os error 32)")), [p(&sub)]);
        let mut all = files_in_question(&root, "Access is denied. (os error 5)");
        all.sort();
        assert_eq!(all, [p("a.txt"), p(&sub)]);
        assert_eq!(files_in_question(&p("a.txt"), "Access is denied. (os error 5)"), [p("a.txt")]);
        assert!(files_in_question(&p("gone"), "x").is_empty());
        // whoever holds them (nobody, or not known), asking is harmless
        let _ = platform::programs_using(&all);
        let _ = std::fs::remove_dir_all(&d);
        let rec = ErrRec { programs: vec!["Code".into(), "node".into()], ..ErrRec::new("x", "in use (os error 32)") };
        assert_eq!(rec.text(), "in use (os error 32) \u{2014} in use by Code, node");
    }

    #[test]
    fn places_belong_to_the_commands_of_the_run() {
        let c = |text: &str, compact: Option<&str>| CmdRec { text: text.into(), shell: "wsl:U".into(), compact: compact.map(String::from), ..Default::default() };
        let cmds = [c("a", None), c("b", None), c("C:\\x.vhdx", Some("U"))];
        let p = |path: &str, linux: Option<&str>, by: Vec<By>| CmdPlace {
            vol: 0,
            path: path.into(),
            linux: linux.map(|l| ("U".to_string(), l.to_string())),
            name: path.into(),
            disk: false,
            docker: false,
            by,
        };
        let cmd = |t: &str| By::Cmd(t.into(), "wsl:U".into());
        let places = place_recs(
            &[
                p("1", Some("/a"), vec![cmd("b"), cmd("a")]),
                p("2", None, vec![By::Compact("U".into())]),
                p("3", None, vec![cmd("other")]),
                p("4", Some("/bad\u{FFFD}"), vec![cmd("a")]),
            ],
            &cmds,
        );
        assert_eq!(places.iter().map(|p| (p.path.as_str(), p.commands.clone())).collect::<Vec<_>>(), [("1", vec![0, 1]), ("2", vec![2]), ("4", vec![0])]);
        // measured by the script: those of its distro and commands, whose names are known exactly
        assert_eq!(linux_places(&places, "U", &[1]), [(0, "/a".to_string())]);
        assert_eq!(linux_places(&places, "U", &[0]), [(0, "/a".to_string())]);
        assert!(linux_places(&places, "V", &[0]).is_empty() && linux_places(&places, "U", &[2]).is_empty());
    }

    #[test]
    fn a_partial_wsl_delete_drops_what_went() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "/", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let nm = b.push(root, "node_modules", flags::DIR, 0, 0, 0);
        for p in ["a", "b", "c"] {
            let d = b.push(nm, p, flags::DIR, 0, 0, 0);
            b.push(d, "index.js", 0, 100, 4096, NOW);
            b.push(d, "lib.js", 0, 100, 4096, NOW);
        }
        let mnt = b.push(nm, "mnt", flags::DIR, 0, 0, 0);
        b.push(mnt, "x", 0, 100, 4096, NOW);
        let t = b.finalize(TreeInfo { root_path: "/".into(), ..Default::default() });
        let nm = t.resolve_from(t.root, &["node_modules"]).unwrap();
        let name = |v: Vec<u32>| {
            let mut v: Vec<String> = v.iter().map(|&n| t.path(n).replace('\\', "/").trim_start_matches('/').to_string()).collect();
            v.sort();
            v
        };
        // b/lib.js could not go (so neither could b and the folder itself); mnt was not looked into
        let left = platform::RmLeft { kept: vec!["".into(), "b".into(), "b/lib.js".into()], untouched: vec!["mnt".into()], more: false };
        assert_eq!(name(gone_except(&t, nm, &left)), vec!["node_modules/a", "node_modules/b/index.js", "node_modules/c"]);
        // a kept name the tree does not know (made since the scan): its folder stays whole
        let left = platform::RmLeft { kept: vec!["".into(), "b/new.js".into()], untouched: vec![], more: false };
        assert_eq!(name(gone_except(&t, nm, &left)), vec!["node_modules/a", "node_modules/c", "node_modules/mnt"]);
        // nothing looked into: nothing gone
        let left = platform::RmLeft { kept: vec![], untouched: vec!["".into()], more: false };
        assert!(gone_except(&t, nm, &left).is_empty());
    }

    fn temp_tree(n: usize) -> Arc<Tree> {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let temp = b.push(root, "Temp", flags::DIR, 0, 0, 0);
        for i in 0..n {
            b.push(temp, &format!("f{i}.tmp"), 0, 4096, 4096, NOW - 30 * DAY);
        }
        Arc::new(b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() }))
    }

    #[test]
    fn a_stop_before_the_start_removes_nothing() {
        let t = temp_tree(3);
        let mut cmd = entry(&t, "Temp", Clean::Command, true);
        cmd.cmd = Some(Cmd { text: "echo hi".into(), shell: "powershell".into(), admin: false });
        cmd.label = "a command".into();
        let j = job(&t, vec![entry(&t, "Temp\\f0.tmp", Clean::Delete, true), cmd], &[], true, None);
        j.progress.cancel.store(true, Ordering::Relaxed);
        let rep = execute(&j);
        assert!(rep.removed.is_empty() && rep.cancelled && rep.commands == 0);
        assert_eq!(rep.skipped, vec!["Temp\\f0.tmp".to_string(), "a command".to_string()]);
    }

    #[test]
    fn a_stop_midway_keeps_the_rest_and_reports_what_went() {
        let t = temp_tree(4);
        let entries: Vec<CleanEntry> = (0..4).map(|i| entry(&t, &format!("Temp\\f{i}.tmp"), Clean::Delete, true)).collect();
        let j = job(&t, entries, &[], true, None);
        let p = j.progress.clone();
        // stop while the second item is on its way (demo items take 300 ms each)
        let w = std::thread::spawn(move || {
            while !p.current.lock().ends_with("f1.tmp") {
                std::thread::sleep(Duration::from_millis(2));
            }
            p.cancel.store(true, Ordering::Relaxed);
        });
        let rep = execute(&j);
        w.join().unwrap();
        assert_eq!(removed(&rep), vec!["C:\\Temp\\f0.tmp".to_string(), "C:\\Temp\\f1.tmp".to_string()]);
        assert!(rep.cancelled);
        assert_eq!((rep.items, rep.items_done, rep.items_removed), (4, 2, 2));
        assert_eq!(rep.skipped, vec!["Temp\\f2.tmp".to_string(), "Temp\\f3.tmp".to_string()]);
        assert_eq!(rep.freed, 2 * 4096);
        assert_eq!(j.progress.bytes_done(), 2 * 4096);
    }

    /// Deletes permanently, with nothing to report on the way.
    #[cfg(windows)]
    fn del(paths: &[String]) -> Vec<Deleted> {
        platform::delete_permanent_ex(paths, &[], &AtomicBool::new(false), &|_| None, &|_| {}, &|_, _| {})
    }

    /// Makes `at` a junction to the folder `to` (Windows needs no rights for
    /// that, unlike a symbolic link); false where it cannot be made.
    #[cfg(windows)]
    fn junction(at: &std::path::Path, to: &std::path::Path) -> bool {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::IO::DeviceIoControl;
        if std::fs::create_dir(at).is_err() {
            return false;
        }
        let wide = |s: String| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let (target, print) = (wide(format!("\\??\\{}", to.display())), wide(to.display().to_string()));
        // REPARSE_DATA_BUFFER of IO_REPARSE_TAG_MOUNT_POINT: tag, data length, reserved, the
        // offsets and lengths of the target and the name shown, then both, ending in NUL
        let u16s = |v: &[usize]| v.iter().flat_map(|&x| (x as u16).to_le_bytes()).collect::<Vec<u8>>();
        let mut buf = 0xA000_0003u32.to_le_bytes().to_vec();
        buf.extend(u16s(&[8 + target.len() + print.len() + 4, 0, 0, target.len(), target.len() + 2, print.len()]));
        buf.extend(target.iter().chain(&[0, 0]).chain(&print).chain(&[0, 0]));
        let Ok(f) = std::fs::OpenOptions::new().write(true).custom_flags(0x0200_0000 | 0x0020_0000).open(at) else {
            return false;
        };
        let mut got = 0u32;
        // FSCTL_SET_REPARSE_POINT
        let ok = unsafe { DeviceIoControl(HANDLE(f.as_raw_handle()), 0x0009_00A4, Some(buf.as_ptr() as _), buf.len() as u32, None, 0, Some(&mut got), None) };
        drop(f);
        if ok.is_err() {
            let _ = std::fs::remove_dir(at);
        }
        ok.is_ok()
    }

    /// Stopped before it starts, a permanent delete leaves the folder alone;
    /// otherwise every file is reported as it goes, and the folder once, at
    /// the end.
    #[cfg(windows)]
    #[test]
    fn permanent_deletes_stop_and_count() {
        let base = std::env::temp_dir().join(format!("strata-stop-{}", std::process::id()));
        std::fs::create_dir_all(base.join("a\\b")).unwrap();
        std::fs::write(base.join("a\\b\\x.bin"), vec![1u8; 5000]).unwrap();
        std::fs::write(base.join("a\\y.bin"), vec![1u8; 3000]).unwrap();
        let p = base.join("a").to_string_lossy().into_owned();
        let files = std::sync::atomic::AtomicUsize::new(0);
        let ends = parking_lot::Mutex::new(Vec::new());
        let on_file = |i: usize| {
            files.fetch_add(1 + i * 1000, Ordering::Relaxed);
        };
        let on_done = |i: usize, r: &Deleted| ends.lock().push((i, r.clone()));
        assert_eq!(platform::delete_permanent_ex(std::slice::from_ref(&p), &[2], &AtomicBool::new(true), &|_| None, &on_file, &on_done), vec![Deleted::NotStarted]);
        assert!(base.join("a\\b\\x.bin").exists());
        assert_eq!(files.load(Ordering::Relaxed), 0);
        assert_eq!(std::mem::take(&mut *ends.lock()), vec![(0, Deleted::NotStarted)]);
        assert_eq!(platform::delete_permanent_ex(std::slice::from_ref(&p), &[2], &AtomicBool::new(false), &|_| None, &on_file, &on_done), vec![Deleted::Done]);
        assert!(!base.join("a").exists());
        assert_eq!(files.load(Ordering::Relaxed), 2);
        assert_eq!(*ends.lock(), vec![(0, Deleted::Done)]);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A path the last look as it begins leaves alone is not touched; one
    /// not there then is gone, not failed.
    #[cfg(windows)]
    #[test]
    fn a_last_look_leaves_paths_alone() {
        let base = std::env::temp_dir().join(format!("strata-look-{}", std::process::id()));
        std::fs::create_dir_all(base.join("a")).unwrap();
        std::fs::write(base.join("a\\x.bin"), [1u8; 100]).unwrap();
        let paths = [base.join("a"), base.join("missing")].map(|p| p.to_string_lossy().into_owned());
        let kept = |i: usize| (i == 0).then(|| Deleted::Kept("changed".into()));
        let res = platform::delete_permanent_ex(&paths, &[], &AtomicBool::new(false), &kept, &|_| {}, &|_, _| {});
        assert_eq!(res, vec![Deleted::Kept("changed".into()), Deleted::Gone]);
        assert!(base.join("a\\x.bin").exists());
        assert_eq!(del(&paths), vec![Deleted::Done, Deleted::Gone]);
        assert!(!base.join("a").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A link inside a folder being deleted goes as a link, at any depth:
    /// what it points to stays. A read-only file goes, also deep inside; one
    /// with another hard link goes only where Windows can delete it without
    /// touching attributes, and the other name stays read-only either way.
    #[cfg(windows)]
    #[test]
    fn deletes_never_follow_links_or_change_survivors() {
        let base = std::env::temp_dir().join(format!("strata-links2-{}", std::process::id()));
        let writable = |p: &std::path::Path| {
            if let Ok(m) = std::fs::metadata(p) {
                let mut perm = m.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perm.set_readonly(false);
                let _ = std::fs::set_permissions(p, perm);
            }
        };
        let (t, outside) = (base.join("t"), base.join("outside"));
        writable(&outside.join("other-name.txt"));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(t.join("sub\\deeper")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("precious.txt"), b"keep").unwrap();
        std::fs::write(t.join("sub\\f.txt"), b"f").unwrap();
        let ro = |p: &std::path::Path| {
            std::fs::write(p, b"ro").unwrap();
            let mut perm = std::fs::metadata(p).unwrap().permissions();
            perm.set_readonly(true);
            std::fs::set_permissions(p, perm).unwrap();
        };
        ro(&t.join("ro1.txt"));
        ro(&t.join("ro2.txt"));
        ro(&t.join("sub\\deeper\\ro3.txt"));
        let linked = std::fs::hard_link(t.join("ro2.txt"), outside.join("other-name.txt")).is_ok();
        // symbolic links need rights or developer mode, junctions none (wine 9 makes neither);
        // without them the rest is still checked
        let _ = std::os::windows::fs::symlink_dir(&outside, t.join("link"));
        let _ = std::os::windows::fs::symlink_dir(&outside, t.join("sub\\deeper\\link"));
        junction(&t.join("sub\\deeper\\junction"), &outside);
        let res = del(&[t.to_string_lossy().into_owned()]);
        assert!(outside.join("precious.txt").exists(), "a link was followed");
        assert!(!t.join("ro1.txt").exists() && !t.join("sub").exists(), "{res:?}");
        if linked {
            assert!(std::fs::metadata(outside.join("other-name.txt")).unwrap().permissions().readonly());
            // kept where it could not go without touching the shared file
            assert!(res == vec![Deleted::Done] || t.join("ro2.txt").exists(), "{res:?}");
        } else {
            assert_eq!(res, vec![Deleted::Done]);
        }
        writable(&outside.join("other-name.txt"));
        writable(&t.join("ro2.txt"));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A folder on the way swapped for a link after the scan: the path leads
    /// elsewhere now, and nothing there is deleted, neither a folder emptied
    /// nor a file.
    #[cfg(windows)]
    #[test]
    fn a_path_redirected_since_the_scan_is_refused() {
        let base = std::env::temp_dir().join(format!("strata-redirect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for d in ["cache\\Program Files", "elsewhere\\Program Files"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        std::fs::write(base.join("cache\\Program Files\\junk.bin"), b"junk").unwrap();
        std::fs::write(base.join("cache\\notes.txt"), b"junk").unwrap();
        std::fs::write(base.join("elsewhere\\Program Files\\precious.exe"), b"keep").unwrap();
        std::fs::write(base.join("elsewhere\\notes.txt"), b"keep").unwrap();
        // as scanned
        let folder = base.join("cache\\Program Files").to_string_lossy().into_owned();
        let file = base.join("cache\\notes.txt").to_string_lossy().into_owned();
        // then: the cache folder moved away, a link to elsewhere in its place
        std::fs::rename(base.join("cache"), base.join("cache-away")).unwrap();
        // (a relative target: wine turns it into a working link)
        if std::os::windows::fs::symlink_dir("elsewhere", base.join("cache")).is_err() || !base.join("cache\\notes.txt").exists() {
            eprintln!("no folder links here; skipped");
            let _ = std::fs::remove_dir_all(&base);
            return;
        }
        let res = del(&[folder, file]);
        assert!(matches!(res[0], Deleted::Moved(_)) && matches!(res[1], Deleted::Moved(_)), "{res:?}");
        assert!(base.join("elsewhere\\Program Files\\precious.exe").exists() && base.join("elsewhere\\notes.txt").exists());
        // the real thing, where it really is now, still goes
        let moved = base.join("cache-away\\Program Files").to_string_lossy().into_owned();
        assert_eq!(del(&[moved]), vec![Deleted::Done]);
        let _ = std::fs::remove_dir(base.join("cache"));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The 8.3 form of a path that exists; None where the drive keeps no short names.
    #[cfg(windows)]
    fn short_form(p: &std::path::Path) -> Option<String> {
        use windows::Win32::Storage::FileSystem::GetShortPathNameW;
        let long = windows::core::HSTRING::from(p.as_os_str());
        let mut buf = vec![0u16; 1024];
        let n = unsafe { GetShortPathNameW(&long, Some(&mut buf)) } as usize;
        let s = String::from_utf16_lossy(&buf[..n]);
        // (the folders above may have short names of their own)
        let last = |s: &str| s.rsplit('\\').next().unwrap_or_default().to_lowercase();
        (n > 0 && last(&s) != last(&p.to_string_lossy())).then_some(s)
    }

    /// A path given with 8.3 short names (as %TEMP% often is) is the same
    /// place, not a moved one. A link reached by its short name is still a link.
    #[cfg(windows)]
    #[test]
    fn short_names_are_the_same_place() {
        let base = std::env::temp_dir().join(format!("strata-short-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (real, link) = (base.join("a long folder name"), base.join("linked long folder name"));
        std::fs::create_dir_all(real.join("sub")).unwrap();
        for f in ["one.bin", "sub\\two.bin", "precious.txt"] {
            std::fs::write(real.join(f), b"x").unwrap();
        }
        let Some(short) = short_form(&real) else {
            eprintln!("no short names here; skipped");
            let _ = std::fs::remove_dir_all(&base);
            return;
        };
        assert_eq!(del(&[format!("{short}\\one.bin"), format!("{short}\\sub")]), vec![Deleted::Done, Deleted::Done]);
        assert!(!real.join("one.bin").exists() && !real.join("sub").exists());
        // (wine 9 makes no junctions)
        if junction(&link, &real) {
            let short = short_form(&link).unwrap();
            let res = del(&[format!("{short}\\precious.txt")]);
            assert!(matches!(res[0], Deleted::Moved(_)), "{res:?}");
            assert!(real.join("precious.txt").exists(), "a link was followed");
        }
        assert_eq!(del(&[short]), vec![Deleted::Done]);
        assert!(!real.exists());
        let _ = std::fs::remove_dir(&link);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A folder above the one being emptied renamed meanwhile (NTFS refuses
    /// that, wine allows it) and a decoy put at the old path: everything goes
    /// through the open folders, so the decoy is never touched.
    #[cfg(windows)]
    #[test]
    fn a_folder_moved_while_emptied_is_still_the_one_deleted() {
        let base = std::env::temp_dir().join(format!("strata-moving-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let t = base.join("up").join("t");
        std::fs::create_dir_all(t.join("sub")).unwrap();
        for i in 0..64 {
            std::fs::write(t.join(format!("f{i:02}")), b"x").unwrap();
            std::fs::write(t.join(format!("sub\\g{i:02}")), b"x").unwrap();
        }
        let (tried, moved) = (AtomicBool::new(false), AtomicBool::new(false));
        let (up, away) = (base.join("up"), base.join("away"));
        let once = |_: usize| {
            if !tried.swap(true, Ordering::SeqCst) && std::fs::rename(&up, &away).is_ok() {
                moved.store(true, Ordering::SeqCst);
                let _ = std::fs::create_dir_all(&t).and_then(|_| std::fs::write(t.join("precious.txt"), b"keep"));
            }
        };
        let res = platform::delete_permanent_ex(&[t.to_string_lossy().into_owned()], &[], &AtomicBool::new(false), &|_| None, &once, &|_, _| {});
        assert!(tried.load(Ordering::SeqCst));
        if moved.load(Ordering::SeqCst) {
            assert!(t.join("precious.txt").exists(), "the decoy was touched: {res:?}");
            // wine finds names in the moved folder by its old path: what is left there is not
            // found any more, and the result may even be Done
            assert!(matches!(res[0], Deleted::Done | Deleted::Moved(_) | Deleted::Failed(_)), "{res:?}");
        } else {
            assert_eq!(res, vec![Deleted::Done]);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A folder with one file that cannot go: most of it is freed, so it is
    /// partly done, not failed; the tree loses what went.
    #[cfg(windows)]
    #[test]
    fn a_locked_file_makes_a_folder_partial() {
        use std::os::windows::fs::OpenOptionsExt;
        let base = std::env::temp_dir().join(format!("strata-lock-{}", std::process::id()));
        let nm = base.join("nm");
        for d in ["a", "b", "c"] {
            std::fs::create_dir_all(nm.join(d)).unwrap();
            std::fs::write(nm.join(d).join("f.js"), vec![1u8; 50_000]).unwrap();
        }
        let prog = strata_core::walk::Progress::default();
        let t = Arc::new(platform::scan_folder(&base.to_string_lossy(), &prog).unwrap());
        let n = t.resolve_from(t.root, &["nm"]).unwrap();
        // open without delete sharing: it cannot be deleted while this is held
        let lock = std::fs::OpenOptions::new().read(true).share_mode(0x1).open(nm.join("b\\f.js")).unwrap();
        let e = CleanEntry {
            vol: 0,
            node: n,
            path: t.path(n),
            linux: None,
            bytes: t.exclusive_alloc(n),
            label: "nm".into(),
            mode: Clean::Delete,
            cmd: None,
            admin: false,
            group: String::new(),
            origin: Default::default(),
            on: true,
            danger: None,
            keep: Vec::new(),
            dup: None,
        };
        let mut j = job(&t, vec![e], &[], true, None);
        j.demo = false;
        let rep = execute(&j);
        drop(lock);
        let r = &rep.run.entries[0];
        assert_eq!(r.status, Status::Partial, "{:?}", rep.errors);
        assert!(r.bytes >= 100_000 && r.error_count() == 1, "{r:?}");
        assert!(!nm.join("a").exists() && nm.join("b\\f.js").exists());
        // the two folders that went leave the tree, the rest stays
        assert_eq!(rep.removed.len(), 2, "{:?}", rep.removed);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A wide and deep folder goes whole: every folder is emptied on a task
    /// of its own, a folder of 600 files is split between threads, a path
    /// runs past 300 characters, and names that a path would change
    /// ("aux.js", "report.") go exactly.
    #[cfg(windows)]
    #[test]
    fn a_wide_deep_tree_goes_whole() {
        let base = std::env::temp_dir().join(format!("strata-wide-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let nm = base.join("nm");
        let mut files = 0;
        let mut put = |p: std::path::PathBuf| {
            std::fs::write(platform::exact_path(&p.to_string_lossy()), b"x").unwrap();
            files += 1;
        };
        // 5, 4, 3, 2 and 1 subfolders a level down: 325 folders, 5 deep, 8 files in each
        let mut level = vec![nm.clone()];
        for (depth, n) in [5, 4, 3, 2, 1, 0].into_iter().enumerate() {
            let mut below = Vec::new();
            for d in &level {
                std::fs::create_dir_all(d).unwrap();
                for f in 0..8 {
                    put(d.join(format!("f{depth}-{f}.js")));
                }
                below.extend((0..n).map(|k| d.join(format!("d{k}"))));
            }
            level = below;
        }
        std::fs::create_dir_all(nm.join("big")).unwrap();
        for f in 0..600 {
            put(nm.join(format!("big\\{f}.js")));
        }
        let long = (0..6).fold(nm.join("d0"), |p, i| p.join(format!("{i}-a-folder-name-long-enough-to-pass-the-old-limit-soon")));
        assert!(long.to_string_lossy().len() > 300);
        std::fs::create_dir_all(platform::exact_path(&long.to_string_lossy())).unwrap();
        put(long.join("deep.js"));
        put(nm.join("d1\\d2\\aux.js"));
        put(nm.join("d1\\d2\\report."));
        let count = std::sync::atomic::AtomicUsize::new(0);
        let res = platform::delete_permanent_ex(
            &[nm.to_string_lossy().into_owned()],
            &[],
            &AtomicBool::new(false),
            &|_| None,
            &|_| {
                count.fetch_add(1, Ordering::Relaxed);
            },
            &|_, _| {},
        );
        assert_eq!(res, vec![Deleted::Done]);
        assert!(!platform::exists_exact(&nm.to_string_lossy()));
        assert_eq!(count.load(Ordering::Relaxed), files);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A file that cannot go deep inside: the error names its place below
    /// the folder, it and the folders around it stay, the rest goes.
    #[cfg(windows)]
    #[test]
    fn a_locked_file_deep_inside_names_its_place() {
        use std::os::windows::fs::OpenOptionsExt;
        let base = std::env::temp_dir().join(format!("strata-lockdeep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let nm = base.join("nm");
        for d in ["a", "b\\c"] {
            std::fs::create_dir_all(nm.join(d)).unwrap();
        }
        for f in ["a\\x.js", "b\\c\\f.js", "b\\c\\g.js", "b\\h.js"] {
            std::fs::write(nm.join(f), b"x").unwrap();
        }
        // open without delete sharing: it cannot be deleted while this is held
        let lock = std::fs::OpenOptions::new().read(true).share_mode(0x1).open(nm.join("b\\c\\f.js")).unwrap();
        let res = del(&[nm.to_string_lossy().into_owned()]);
        drop(lock);
        match &res[0] {
            Deleted::Failed(e) => assert!(e.starts_with("b\\c\\f.js: "), "{e}"),
            r => panic!("{r:?}"),
        }
        assert!(!nm.join("a").exists() && nm.join("b\\c\\f.js").exists());
        assert!(!nm.join("b\\c\\g.js").exists() && !nm.join("b\\h.js").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A folder inside that another program holds open without delete
    /// sharing (a shell standing in it): what is in it still goes, it stays,
    /// and the error says why.
    #[cfg(windows)]
    #[test]
    fn a_folder_held_open_elsewhere_is_still_emptied() {
        use std::os::windows::fs::OpenOptionsExt;
        let base = std::env::temp_dir().join(format!("strata-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let nm = base.join("nm");
        for d in ["a", "b\\c"] {
            std::fs::create_dir_all(nm.join(d)).unwrap();
        }
        for f in ["a\\x.js", "b\\y.js", "b\\c\\z.js"] {
            std::fs::write(nm.join(f), b"x").unwrap();
        }
        // FILE_LIST_DIRECTORY, read and write sharing, FILE_FLAG_BACKUP_SEMANTICS
        let held = std::fs::OpenOptions::new().access_mode(0x1).share_mode(0x1 | 0x2).custom_flags(0x0200_0000).open(nm.join("b")).unwrap();
        let res = del(&[nm.to_string_lossy().into_owned()]);
        drop(held);
        match &res[0] {
            Deleted::Failed(e) => assert!(e.starts_with("b: ") && e.contains("(os error 32)"), "{e}"),
            r => panic!("{r:?}"),
        }
        assert!(!nm.join("a").exists() && nm.join("b").exists());
        assert_eq!(std::fs::read_dir(nm.join("b")).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Two small items of a plan go together; each is counted once, the
    /// progress ends at the total, and each item's time is its own.
    #[cfg(windows)]
    #[test]
    fn several_items_go_at_once() {
        let base = std::env::temp_dir().join(format!("strata-several-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for d in ["one", "two"] {
            std::fs::create_dir_all(base.join(d).join("sub")).unwrap();
            for f in 0..20 {
                std::fs::write(base.join(d).join(format!("{f}.bin")), vec![1u8; 4096]).unwrap();
                std::fs::write(base.join(d).join(format!("sub\\{f}.bin")), vec![1u8; 4096]).unwrap();
            }
        }
        let prog = strata_core::walk::Progress::default();
        let t = Arc::new(platform::scan_folder(&base.to_string_lossy(), &prog).unwrap());
        let entries = ["one", "two"].iter().map(|d| entry(&t, &base.join(d).to_string_lossy(), Clean::Delete, true)).collect();
        let mut j = job(&t, entries, &[], true, None);
        j.demo = false;
        let rep = execute(&j);
        assert!(!base.join("one").exists() && !base.join("two").exists());
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        assert_eq!((rep.items, rep.items_done, rep.items_removed), (2, 2, 2));
        assert_eq!(j.progress.items.load(Ordering::Relaxed), 2);
        assert_eq!(j.progress.bytes_done(), j.progress.bytes_total.load(Ordering::Relaxed));
        assert_eq!(j.progress.under_way.load(Ordering::Relaxed), 0);
        assert!(rep.run.entries.iter().all(|e| e.status == Status::Done && e.ms <= rep.ms), "{:?}", rep.run.entries);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A stop while big items are deleted: the one under way stops part-way
    /// and is not counted as dealt with, those not begun stay whole, and the
    /// progress never goes back.
    #[cfg(windows)]
    #[test]
    fn a_stop_amid_big_items_keeps_those_not_begun() {
        let base = std::env::temp_dir().join(format!("strata-stopbig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let names = ["a", "b", "c"];
        for d in names {
            for s in 0..25 {
                let sub = base.join(d).join(format!("s{s}"));
                std::fs::create_dir_all(&sub).unwrap();
                for f in 0..100 {
                    std::fs::write(sub.join(format!("{f}.js")), [1u8; 4096]).unwrap();
                }
            }
        }
        let prog = strata_core::walk::Progress::default();
        let t = Arc::new(platform::scan_folder(&base.to_string_lossy(), &prog).unwrap());
        let entries = names.iter().map(|d| entry(&t, &base.join(d).to_string_lossy(), Clean::Delete, true)).collect();
        let mut j = job(&t, entries, &[], true, None);
        j.demo = false;
        let (p, over) = (j.progress.clone(), AtomicBool::new(false));
        let (rep, (back, shown)) = std::thread::scope(|sc| {
            // stops once something is gone, and watches the progress all along
            let watch = sc.spawn(|| {
                let (mut last, mut back, mut shown) = (0, 0, FxHashSet::default());
                while !over.load(Ordering::SeqCst) {
                    if p.partial.load(Ordering::Relaxed) > 0 {
                        p.cancel.store(true, Ordering::Relaxed);
                    }
                    let b = p.bytes_done();
                    back += usize::from(b < last);
                    last = last.max(b);
                    shown.insert(p.current.lock().clone());
                    std::thread::yield_now();
                }
                (back, shown)
            });
            let rep = execute(&j);
            over.store(true, Ordering::SeqCst);
            (rep, watch.join().unwrap())
        });
        assert_eq!(back, 0, "the progress went back");
        // the one never begun is never named as being deleted, and nothing is once all stopped
        assert!(!shown.iter().any(|s| s.ends_with("\\c")), "{shown:?}");
        assert!(j.progress.current.lock().is_empty());
        assert!(rep.cancelled);
        let status: Vec<Status> = rep.run.entries.iter().map(|e| e.status).collect();
        assert_eq!((status[0], status[2]), (Status::Partial, Status::NotRun), "{:?}", rep.run.entries);
        assert!(matches!(status[1], Status::Partial | Status::NotRun), "{status:?}");
        assert!(rep.items_done < rep.items && j.progress.items.load(Ordering::Relaxed) == 0, "{} of {}", rep.items_done, rep.items);
        assert_eq!(j.progress.under_way.load(Ordering::Relaxed), 0);
        // the last one never began: all of it is still there
        let left = |d: &str| (0..25).map(|s| std::fs::read_dir(base.join(d).join(format!("s{s}"))).map_or(0, |r| r.count())).sum::<usize>();
        assert_eq!(left("c"), 2500);
        assert!(left("a") < 2500);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Items are looked at once more as each begins, not as the plan starts:
    /// an age pick written to while a big item ahead of it is deleted stays,
    /// and an item removed meanwhile is reported as not found, never freed.
    #[cfg(windows)]
    #[test]
    fn items_are_looked_at_as_they_begin() {
        let base = std::env::temp_dir().join(format!("strata-late-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // ahead of the others: they begin only once 4,000 of its files are gone
        for s in 0..60 {
            let sub = base.join("big").join(format!("s{s}"));
            std::fs::create_dir_all(&sub).unwrap();
            for f in 0..100 {
                std::fs::write(sub.join(format!("{f}.js")), [1u8; 64]).unwrap();
            }
        }
        let (tmp, vanish) = (base.join("Temp"), base.join("vanish"));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::create_dir_all(&vanish).unwrap();
        std::fs::write(vanish.join("x.bin"), vec![1u8; 9000]).unwrap();
        let month_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 86400);
        for n in ["old.log", "rewritten.log"] {
            let f = std::fs::File::create(tmp.join(n)).unwrap();
            f.set_len(8192).unwrap();
            f.set_modified(month_ago).unwrap();
        }
        let prog = strata_core::walk::Progress::default();
        let t = Arc::new(platform::scan_folder(&base.to_string_lossy(), &prog).unwrap());
        let node = |p: &[&str]| t.resolve_from(t.root, p).unwrap();
        let (big, old, gone) = (node(&["big"]), node(&["Temp", "old.log"]), node(&["vanish"]));
        let e = |n: u32, mode: Clean| CleanEntry { mode, ..entry(&t, &t.path(n), Clean::Delete, true) };
        let mut j = job(&t, vec![e(big, Clean::Delete), e(node(&["Temp"]), Clean::OlderThan(7)), e(gone, Clean::Delete)], &[], true, None);
        j.demo = false;
        j.now = strata_core::fmt::now_minutes();
        let (p, over, acted) = (j.progress.clone(), AtomicBool::new(false), AtomicBool::new(false));
        let (rep, shown) = std::thread::scope(|sc| {
            // once the big one is under way: one pick is written to, one item removed
            let watch = sc.spawn(|| {
                let mut shown = FxHashSet::default();
                while !over.load(Ordering::SeqCst) {
                    if !acted.load(Ordering::SeqCst) && p.partial.load(Ordering::Relaxed) > 0 {
                        std::fs::write(tmp.join("rewritten.log"), b"fresh").unwrap();
                        std::fs::remove_dir_all(&vanish).unwrap();
                        acted.store(true, Ordering::SeqCst);
                    }
                    shown.insert(p.current.lock().clone());
                    std::thread::yield_now();
                }
                shown
            });
            let rep = execute(&j);
            over.store(true, Ordering::SeqCst);
            (rep, watch.join().unwrap())
        });
        assert!(acted.into_inner());
        assert!(!base.join("big").exists() && !tmp.join("old.log").exists());
        assert!(tmp.join("rewritten.log").exists());
        assert_eq!(rep.errors.len(), 2, "{:?}", rep.errors);
        assert!(rep.errors.iter().any(|e| e.0.ends_with("rewritten.log") && e.1.contains("no longer old")), "{:?}", rep.errors);
        assert!(rep.errors.iter().any(|e| e.0 == t.path(gone) && e.1.starts_with("not found")), "{:?}", rep.errors);
        assert!(rep.removed.iter().any(|r| r.node == gone && r.dest == Dest::Gone));
        assert_eq!(rep.freed, t.exclusive_alloc(big) + t.exclusive_alloc(old));
        // what was left alone is never named as being deleted
        assert!(!shown.iter().any(|s| s.ends_with("rewritten.log") || s.ends_with("vanish")), "{shown:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The demo begins permanent items as the engine does, small ones
    /// together and named with how many more go along; the Recycle Bin one
    /// at a time.
    #[test]
    fn the_demo_shows_small_items_together() {
        let t = temp_tree(3);
        let entries: Vec<CleanEntry> = (0..3).map(|i| entry(&t, &format!("Temp\\f{i}.tmp"), Clean::Delete, true)).collect();
        for permanent in [true, false] {
            let j = job(&t, entries.clone(), &[], permanent, None);
            let (p, over) = (j.progress.clone(), AtomicBool::new(false));
            let seen = std::thread::scope(|sc| {
                let watch = sc.spawn(|| {
                    let mut seen: Vec<(String, u64)> = Vec::new();
                    while !over.load(Ordering::SeqCst) {
                        let now = (p.current.lock().clone(), p.under_way.load(Ordering::Relaxed));
                        if seen.last() != Some(&now) {
                            seen.push(now);
                        }
                        std::thread::yield_now();
                    }
                    seen
                });
                execute(&j);
                over.store(true, Ordering::SeqCst);
                watch.join().unwrap()
            });
            let shown = |i: usize, n: u64| seen.contains(&(format!("C:\\Temp\\f{i}.tmp"), n));
            if permanent {
                assert!(shown(0, 3) && shown(1, 2) && shown(2, 1), "{seen:?}");
            } else {
                assert!(shown(0, 0) && shown(1, 0) && shown(2, 0) && seen.iter().all(|s| s.1 == 0), "{seen:?}");
            }
            assert_eq!(j.progress.under_way.load(Ordering::Relaxed), 0);
        }
    }

    /// A folder deleted half-way: what is gone from it is found.
    #[cfg(windows)]
    #[test]
    fn what_went_of_a_folder_is_found() {
        let base = std::env::temp_dir().join(format!("strata-part-{}", std::process::id()));
        for d in ["nm\\a", "nm\\b"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        for f in ["nm\\a\\1.js", "nm\\a\\2.js", "nm\\b\\3.js"] {
            std::fs::write(base.join(f), vec![1u8; 5000]).unwrap();
        }
        let prog = strata_core::walk::Progress::default();
        let t = platform::scan_folder(&base.to_string_lossy(), &prog).unwrap();
        let nm = t.resolve_from(t.root, &["nm"]).unwrap();
        std::fs::remove_dir_all(base.join("nm\\b")).unwrap();
        std::fs::remove_file(base.join("nm\\a\\2.js")).unwrap();
        let mut gone = Vec::new();
        gone_inside(&t, nm, 100, &mut gone);
        let mut names: Vec<String> = gone.iter().map(|&n| t.name(n).to_string()).collect();
        names.sort();
        assert_eq!(names, vec!["2.js".to_string(), "b".to_string()]);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Real files, a real folder scan: only what was reviewed goes, next to a
    /// decoy whose path starts like the scanned folder.
    #[cfg(windows)]
    #[test]
    fn folder_scan_deletes_exactly_the_reviewed_paths() {
        let base = std::env::temp_dir().join(format!("strata-e2e-{}", std::process::id()));
        let root = base.join("proj");
        let decoy = base.join("projweb").join("node_modules");
        for d in [root.join("web").join("node_modules").join("pkg"), root.join("keep"), decoy.clone()] {
            std::fs::create_dir_all(&d).unwrap();
        }
        std::fs::write(root.join("web").join("node_modules").join("pkg").join("a.js"), vec![1u8; 300_000]).unwrap();
        std::fs::write(root.join("keep").join("b.txt"), vec![2u8; 50_000]).unwrap();
        std::fs::write(root.join("gone.txt"), vec![3u8; 10_000]).unwrap();
        std::fs::write(decoy.join("c.js"), vec![4u8; 20_000]).unwrap();
        let prog = strata_core::walk::Progress::default();
        let t = Arc::new(platform::scan_folder(&root.to_string_lossy(), &prog).unwrap());
        let nm = t.resolve_from(t.root, &["web", "node_modules"]).unwrap();
        assert_eq!(t.path(nm), root.join("web").join("node_modules").to_string_lossy());
        let gone = t.resolve_from(t.root, &["gone.txt"]).unwrap();
        // removed behind Strata's back after the scan
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        let e = |n: u32| CleanEntry {
            vol: 0,
            node: n,
            path: t.path(n),
            linux: None,
            bytes: t.exclusive_alloc(n),
            label: t.name(n).into(),
            mode: Clean::Delete,
            cmd: None,
            admin: false,
            group: String::new(),
            origin: Default::default(),
            on: true,
            danger: None,
            keep: Vec::new(),
            dup: None,
        };
        let mut j = job(&t, vec![e(nm), e(gone)], &[], true, None);
        j.demo = false;
        let rep = execute(&j);
        assert!(!root.join("web").join("node_modules").exists());
        assert!(root.join("keep").join("b.txt").exists());
        assert!(decoy.join("c.js").exists());
        assert!(rep.freed >= 300_000, "{}", rep.freed);
        assert!(rep.freed < 400_000, "missing file must not count: {}", rep.freed);
        assert_eq!(rep.errors.len(), 1, "{:?}", rep.errors);
        assert!(rep.removed.iter().any(|r| r.node == gone && r.dest == Dest::Gone));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Folders `names` under a new temp folder `tag`, each with a small file and
    /// `sub` holding a 600 KiB file and a note; `D` differs in one byte of the big
    /// file that no sample reads. Scanned as a tree.
    #[cfg(windows)]
    fn dup_dirs(tag: &str, names: &[&str]) -> (std::path::PathBuf, Tree) {
        let base = std::env::temp_dir().join(format!("strata-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let big: Vec<u8> = (0..600 * 1024u32).map(|i| (i % 251) as u8).collect();
        for d in names {
            let sub = base.join(d).join("sub");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(base.join(d).join("small.txt"), b"the same small file").unwrap();
            std::fs::write(sub.join("note.txt"), b"a note").unwrap();
            let mut b = big.clone();
            if *d == "D" {
                // between the first sample (64 KiB) and the middle one
                b[100_000] ^= 1;
            }
            std::fs::write(sub.join("big.bin"), &b).unwrap();
        }
        let prog = strata_core::walk::Progress::default();
        let t = platform::scan_folder(&base.to_string_lossy(), &prog).unwrap();
        (base, t)
    }

    /// Folders alike by names, sizes and samples count once a full read of
    /// their large files agrees; a difference no sample reads splits them, a
    /// file that cannot be read keeps them out, and one that fails only its
    /// full read leaves them as likely copies.
    #[cfg(windows)]
    #[test]
    fn duplicate_folders_are_confirmed_by_their_content() {
        use strata_core::dupes::{folder_groups, DupGroup};
        let stop = AtomicBool::new(false);
        let find = |t: &Tree| find_duplicates(t, &[], &folder_groups(t, 1, 100_000), READ_BUDGET, &stop, &mut Stats::default());
        let sorted = |g: &DupGroup| {
            let mut v = g.nodes.clone();
            v.sort_unstable();
            v
        };
        // A and B alike, D only by its samples
        let (base, t) = dup_dirs("dupdirs", &["A", "B", "D"]);
        let n = |p: &[&str]| t.resolve_from(t.root, p).unwrap();
        assert_eq!(folder_groups(&t, 1, 100_000).len(), 2, "the folders and their sub folders");
        let (files, dirs) = find(&t);
        assert!(files.is_empty());
        let mut got: Vec<(Vec<u32>, bool)> = dirs.iter().map(|g| (sorted(g), g.verified)).collect();
        got.sort();
        let mut want = vec![(vec![n(&["A"]), n(&["B"])], true), (vec![n(&["A", "sub"]), n(&["B", "sub"])], true)];
        want.iter_mut().for_each(|w| w.0.sort_unstable());
        want.sort();
        assert_eq!(got, want);
        let _ = std::fs::remove_dir_all(&base);
        // a file gone after the scan: no sample, no comparison
        let (base, t) = dup_dirs("dupgone", &["A", "B"]);
        std::fs::remove_file(base.join("B").join("sub").join("big.bin")).unwrap();
        assert!(find(&t).1.is_empty());
        let _ = std::fs::remove_dir_all(&base);
        // its sample known (cached) but its full read failing: likely copies, not confirmed
        let (base, t) = dup_dirs("duplikely", &["A", "B"]);
        let bb = t.resolve_from(t.root, &["B", "sub", "big.bin"]).unwrap();
        let sample = strata_core::hash::partial(&base.join("B").join("sub").join("big.bin")).unwrap();
        with_caches(|_, s| s.small.insert((t.path(bb), t.node(bb).size, t.node(bb).mtime, false), format!("{sample:032x}")));
        std::fs::remove_file(base.join("B").join("sub").join("big.bin")).unwrap();
        let (a, b) = (t.resolve_from(t.root, &["A"]).unwrap(), t.resolve_from(t.root, &["B"]).unwrap());
        let dirs = find(&t).1;
        let top = dirs.iter().find(|g| g.nodes.contains(&a)).expect("a likely match");
        assert!(top.nodes.contains(&b) && !top.verified, "{dirs:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The search says what it read, what it could not read and what the read
    /// budget left unconfirmed.
    #[cfg(windows)]
    #[test]
    fn a_search_counts_what_it_read() {
        use strata_core::dupes::{folder_groups_counted, index, size_groups_counted};
        use strata_core::dupstats::{Found, Reason, Tally};
        const BIG: u64 = 600 * 1024;
        let find = |t: &Tree, budget: u64| {
            let mut s = Stats::default();
            let groups = size_groups_counted(t, BIG, 6000, &mut s);
            let folders = folder_groups_counted(t, 1, 100_000, &mut s);
            let (files, dirs) = find_duplicates(t, &groups, &folders, budget, &AtomicBool::new(false), &mut s);
            s.found(&index(t, &files, &dirs));
            let mut sum = s.figures.files.left_out.total();
            sum.add(s.figures.files.compared.count, s.figures.files.compared.logical);
            assert_eq!(s.figures.files.considered, sum);
            // every file compared or unreadable had its sample taken, on one side or the other
            let sampled: u64 = s.figures.samples.iter().map(|r| r.cached.count + r.read.count).sum();
            assert_eq!(s.figures.files.compared.count, sampled);
            s
        };
        let big = |count: u64| Tally { count, logical: count * BIG };
        // all read: the big file twice, and the four small ones with their folders
        let (base, t) = dup_dirs("dupstats", &["A", "B"]);
        let g = find(&t, 2 * BIG).figures;
        assert_eq!((g.samples.len(), g.samples[0].place.as_str(), g.samples[0].read.count, g.samples[0].cached.count), (1, "Windows", 6, 0));
        assert_eq!((g.full_reads[0].read, g.read_budget.used, g.read_budget.unverified_groups.count), (big(2), 2 * BIG, 0));
        assert_eq!((g.confirmed.sets, g.likely), (1, Found::default()));
        // one byte short: the file, the folders and their sub folders stay likely
        let g = find(&t, 2 * BIG - 1).figures;
        assert_eq!((g.samples[0].read.count, g.samples[0].cached.count), (0, 6));
        assert_eq!((g.full_reads.len(), g.read_budget.used, g.read_budget.unverified_groups), (0, 0, Tally { count: 3, logical: 6 * BIG }));
        assert_eq!((g.confirmed, g.likely.sets), (Found::default(), 1));
        let _ = std::fs::remove_dir_all(&base);
        // a file gone after the scan
        let (base, t) = dup_dirs("dupstatsgone", &["A", "B"]);
        std::fs::remove_file(base.join("B").join("sub").join("big.bin")).unwrap();
        let s = find(&t, READ_BUDGET);
        assert_eq!((s.figures.samples[0].unreadable, s.figures.files.left_out.get(Reason::Unreadable)), (big(1), big(1)));
        assert_eq!(s.within(&t, t.resolve_from(t.root, &["B"]).unwrap()).left_out.get(Reason::Unreadable), big(1));
        assert_eq!(s.within(&t, t.resolve_from(t.root, &["A"]).unwrap()).left_out.total(), Tally::default());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Neighbouring files are separate files, not hard links of each other.
    #[cfg(windows)]
    #[test]
    fn folder_scan_counts_every_file_once() {
        let base = std::env::temp_dir().join(format!("strata-links-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        for i in 0..12 {
            std::fs::write(base.join(format!("f{i}.bin")), vec![i as u8; 8192]).unwrap();
        }
        let prog = strata_core::walk::Progress::default();
        let t = platform::scan_folder(&base.to_string_lossy(), &prog).unwrap();
        assert_eq!(t.node(t.root).files, 12);
        assert!(t.used() >= 12 * 8192, "{}", t.used());
        assert!(t.nodes.iter().all(|n| n.flags & flags::LINK_DUP == 0));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// "report." and "report" are different files; deleting one leaves the other.
    #[cfg(windows)]
    #[test]
    fn trailing_dot_names_are_deleted_exactly() {
        let base = std::env::temp_dir().join(format!("strata-dots-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let plain = base.join("report");
        let dotted = format!("{}\\report.", base.to_string_lossy());
        std::fs::write(&plain, vec![1u8; 9000]).unwrap();
        std::fs::write(platform::exact_path(&dotted), vec![2u8; 9000]).unwrap();
        let res = platform::delete_permanent(std::slice::from_ref(&dotted));
        assert_eq!(res, vec![None]);
        assert!(plain.exists(), "the sibling without the dot must stay");
        assert!(!platform::exists_exact(&dotted));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A file picked for being old but rewritten before the cleanup runs stays.
    #[cfg(windows)]
    #[test]
    fn age_picks_are_checked_again_before_deleting() {
        let base = std::env::temp_dir().join(format!("strata-age-{}", std::process::id()));
        let tmp = base.join("Temp");
        std::fs::create_dir_all(&tmp).unwrap();
        let month_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 86400);
        std::fs::create_dir_all(tmp.join("cache\\a\\b")).unwrap();
        for n in ["old.log", "rewritten.log", "cache\\a\\b\\old.bin"] {
            let f = std::fs::File::create(tmp.join(n)).unwrap();
            f.set_len(8192).unwrap();
            f.set_modified(month_ago).unwrap();
        }
        let set_dir_time = |d: &std::path::Path| {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_WRITE_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS
            let f = std::fs::OpenOptions::new().access_mode(0x100).custom_flags(0x0200_0000).open(d).unwrap();
            f.set_modified(month_ago).unwrap();
        };
        for d in ["cache\\a\\b", "cache\\a", "cache"] {
            set_dir_time(&tmp.join(d));
        }
        let prog = strata_core::walk::Progress::default();
        let t = Arc::new(platform::scan_folder(&base.to_string_lossy(), &prog).unwrap());
        let temp = t.resolve_from(t.root, &["Temp"]).unwrap();
        assert!(strata_core::insights::older_than(&t, temp, 7, strata_core::fmt::now_minutes()).len() == 3, "the old folder is one pick");
        // written to after the scan, also three folders down in an old folder
        std::fs::write(tmp.join("rewritten.log"), b"fresh").unwrap();
        std::fs::write(tmp.join("cache\\a\\b\\new.bin"), b"fresh").unwrap();
        set_dir_time(&tmp.join("cache\\a\\b"));
        let e = CleanEntry {
            vol: 0,
            node: temp,
            path: t.path(temp),
            linux: None,
            bytes: 16384,
            label: "Temp".into(),
            mode: Clean::OlderThan(7),
            cmd: None,
            admin: false,
            group: String::new(),
            origin: Default::default(),
            on: true,
            danger: None,
            keep: Vec::new(),
            dup: None,
        };
        let mut j = job(&t, vec![e], &[], true, None);
        j.demo = false;
        j.now = strata_core::fmt::now_minutes();
        let rep = execute(&j);
        assert!(!tmp.join("old.log").exists());
        assert!(tmp.join("rewritten.log").exists());
        assert!(tmp.join("cache\\a\\b\\new.bin").exists());
        assert_eq!(rep.errors.len(), 2, "{:?}", rep.errors);
        let _ = std::fs::remove_dir_all(&base);
    }
}
