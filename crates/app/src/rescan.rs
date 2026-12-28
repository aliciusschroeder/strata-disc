//! Rescanning some places of a volume (Shift+F5, "Rescan" in the menus, an
//! insight card's places, the offer after a cleanup's commands): what to scan
//! again, the scans on a worker, and the toast saying what changed. The tree
//! takes the result through `Mutation::Splice` (see `Tree::splice`).

use crate::app::{Act, Msg, StrataApp};
use crate::icons::{self, Icon};
use crate::platform;
use crate::state::{CleanEntry, CleanPlan, CleanReport, Mutation, RescanJob, RescanPart, VolKind};
use crate::theme::{font_semi, mix, with_alpha};
use egui::{pos2, vec2, Color32, CornerRadius, Rect, Sense, Stroke, Ui};
use rustc_hash::FxHashSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;
use strata_core::fmt;
use strata_core::insights::{Analysis, Clean, Cmd, DockerDf};
use strata_core::tree::{flags, Spliced, Tree};
use strata_core::walk::Progress;

/// Hover text of the rescan offered once a cleanup's commands ran.
pub(crate) const AFTER_TIP: &str = "Scan these places again to see what was freed; Strata could not tell by itself when the command finished";

/// What a rescan of some nodes comes down to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RescanTargets {
    /// The root was among them: the whole volume is scanned again.
    pub root: bool,
    /// Distros whose "/" was among them: looked inside again.
    pub look_inside: Vec<String>,
    /// Places on the Windows side, by path.
    pub windows: Vec<String>,
    /// Places inside each distro: (distro, [(path in the tree, Linux path)]).
    pub linux: Vec<(String, Vec<(String, String)>)>,
}

impl RescanTargets {
    /// Places scanned again by a rescan (not counting distros looked inside).
    pub fn count(&self) -> usize {
        self.windows.len() + self.linux.iter().map(|d| d.1.len()).sum::<usize>()
    }

    /// Every place by its path in the tree.
    fn paths(&self) -> Vec<String> {
        self.windows.iter().cloned().chain(self.linux.iter().flat_map(|d| d.1.iter().map(|p| p.0.clone()))).collect()
    }
}

/// The node a rescan of `n` scans again: the disk file for what lies next to
/// a grafted filesystem (its unused space), `n` itself when it can be put
/// back by its path, else none (the root and a graft's "/" are the caller's).
pub(crate) fn rescan_target(t: &Tree, n: u32) -> Option<u32> {
    if n as usize >= t.len() {
        return None;
    }
    let n = if t.node(n).flags & flags::VIRTUAL != 0 { t.parent(n).filter(|&p| t.node(p).flags & flags::CONTAINER != 0)? } else { n };
    t.rescannable(n).then_some(n)
}

/// Sorts `nodes` into what to scan again. A place inside another is left out,
/// Windows places against Windows places and Linux ones against those of the
/// same distro: a disk file is read again alone, its interior apart. A distro
/// looked inside again takes all of its places.
pub(crate) fn rescan_targets(t: &Tree, nodes: &[u32]) -> RescanTargets {
    let mut out = RescanTargets::default();
    let mut picked: Vec<u32> = Vec::new();
    for &n in nodes {
        if n as usize >= t.len() {
            continue;
        }
        if n == t.root {
            out.root = true;
        } else if let Some(g) = t.grafts.iter().find(|g| g.fs_root == n) {
            if !out.look_inside.contains(&g.distro) {
                out.look_inside.push(g.distro.clone());
            }
        } else if let Some(x) = rescan_target(t, n) {
            picked.push(x);
        }
    }
    // outer places first
    picked.sort_by_key(|&n| (t.depth(n), n));
    picked.dedup();
    let mut kept: FxHashSet<u32> = FxHashSet::default();
    for n in picked {
        let distro = t.graft_of(n).map(|g| g.distro.clone());
        if distro.as_ref().is_some_and(|d| out.look_inside.contains(d)) {
            continue;
        }
        // the walk up from a Linux place ends below its disk file
        let linux = distro.is_some();
        if t.ancestors(n).take_while(|&a| !linux || t.node(a).flags & flags::CONTAINER == 0).any(|a| kept.contains(&a)) {
            continue;
        }
        kept.insert(n);
        match distro {
            None => out.windows.push(t.path(n)),
            Some(d) => {
                let place = (t.path(n), t.linux_path(n).unwrap_or_default());
                match out.linux.iter_mut().find(|x| x.0 == d) {
                    Some(x) => x.1.push(place),
                    None => out.linux.push((d, vec![place])),
                }
            }
        }
    }
    out
}

/// The places a card's rescan link takes: the items `idx[ii]` of card `ii`
/// (by its places, see `place_of`), and apart, those of the cards cut from
/// the same one for the other sides (Windows, each distro; `Insight::distro`),
/// with where they are ("on Windows", "in WSL", "elsewhere").
pub(crate) fn card_places(t: &Tree, a: &Analysis, ii: usize, idx: &[Vec<u32>]) -> (Vec<u32>, Vec<u32>, &'static str) {
    let base = |id: &str| id.split_once("@wsl:").map_or(id, |x| x.0).to_string();
    let places = |jj: usize| -> Vec<u32> {
        let ins = &a.insights[jj];
        let nodes = idx.get(jj).into_iter().flatten().map(|&i| ins.items[i as usize].node);
        nodes.filter(|&n| (n as usize) < t.len() && (t.node(n).flags & flags::VIRTUAL == 0 || t.node(n).flags & flags::SLACK != 0)).collect()
    };
    let mut own = places(ii);
    own.sort_unstable();
    own.dedup();
    let me = base(&a.insights[ii].id);
    let sibs: Vec<usize> = (0..a.insights.len()).filter(|&jj| jj != ii && a.insights[jj].id != a.insights[ii].id && base(&a.insights[jj].id) == me).collect();
    let mut more: Vec<u32> = sibs.iter().flat_map(|&jj| places(jj)).filter(|n| own.binary_search(n).is_err()).collect();
    more.sort_unstable();
    more.dedup();
    let side = if sibs.iter().all(|&jj| a.insights[jj].distro.is_none()) {
        "on Windows"
    } else if sibs.iter().all(|&jj| a.insights[jj].distro.is_some()) {
        "in WSL"
    } else {
        "elsewhere"
    };
    (own, more, side)
}

/// The label and hover text of a card's rescan link (see `card_places`).
pub(crate) fn card_link(own: usize, more: usize, side: &str) -> (String, String) {
    let label = match own {
        1 => "Rescan this location".to_string(),
        n => format!("Rescan these {n} locations"),
    };
    match more {
        0 => {
            let what = if own == 1 { "this place" } else { "these places" };
            (label, format!("Scan {what} again to see what a command or cleanup changed"))
        }
        m => (format!("{label} (+{m} {side})"), format!("Scan these places again, and the card's places {side}, to see what a command or cleanup changed")),
    }
}

/// The node a rescan of `n` takes: the disk file for what lies next to a
/// grafted filesystem (its unused space), else `n`.
fn place_of(t: &Tree, n: u32) -> u32 {
    match t.parent(n) {
        Some(p) if t.node(n).flags & flags::VIRTUAL != 0 && t.node(p).flags & flags::CONTAINER != 0 => p,
        _ => n,
    }
}

/// Paths of `nodes` for `Act::RescanItems` (see `place_of`).
pub(crate) fn paths_of(t: &Tree, nodes: &[u32]) -> Vec<String> {
    nodes.iter().filter(|&&n| (n as usize) < t.len()).map(|&n| t.path(place_of(t, n))).collect()
}

/// The paths of the item nodes `nodes` a command run in `shell` works on: the
/// ones inside its distro for a WSL shell, else the ones on the Windows side.
pub(crate) fn cmd_places(t: &Tree, nodes: impl IntoIterator<Item = u32>, shell: &str) -> Vec<String> {
    let linux = shell == "wsl" || shell.starts_with("wsl:");
    let distro = shell.strip_prefix("wsl:").filter(|d| !d.is_empty());
    let mut picked: Vec<u32> = nodes
        .into_iter()
        .filter(|&n| (n as usize) < t.len())
        .map(|n| place_of(t, n))
        .filter(|&n| match t.graft_of(n) {
            Some(g) => linux && distro.is_none_or(|d| d == g.distro),
            None => !linux,
        })
        .collect();
    picked.sort_unstable();
    picked.dedup();
    paths_of(t, &picked)
}

/// The path a rescan of `path` takes in `t`, None when `t` has no such place.
/// What lies next to a grafted filesystem ("ext4.vhdx › Unused space…", as
/// `Tree::path` names it) stands for its disk file.
pub(crate) fn rescan_place(t: &Tree, path: &str) -> Option<String> {
    let n = t.resolve(path).or_else(|| t.resolve(path.rsplit_once(" \u{203a} ")?.0))?;
    paths_of(t, &[n]).pop()
}

/// How a rescan offer names the place at `path` of `t`: a WSL disk by its
/// distro, a folder as one ("the pkgs folder"), a file by its name.
pub(crate) fn place_name(t: Option<&Tree>, path: &str) -> String {
    let Some((t, n)) = t.and_then(|t| Some((t, t.resolve(path)?))) else {
        return path.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or(path).to_string();
    };
    if let Some(g) = t.grafts.iter().find(|g| g.container == n) {
        format!("the {} disk", g.distro)
    } else if t.node(n).is_dir() {
        format!("the {} folder", t.name(n))
    } else {
        t.name(n).to_string()
    }
}

/// The commands of `plan` (each once, as a run takes them) whose effect a
/// rescan of the demo shows (see `strata_core::demo::shows`).
pub(crate) fn demo_shown(plan: &CleanPlan) -> usize {
    let mut cmds: Vec<&Cmd> = Vec::new();
    for c in plan.entries.iter().filter(|e| e.on && e.mode == Clean::Command).filter_map(|e| e.cmd.as_ref()) {
        if !cmds.iter().any(|x| x.text == c.text && x.shell == c.shell) {
            cmds.push(c);
        }
    }
    cmds.iter().filter(|c| strata_core::demo::shows(&c.text)).count()
}

/// What a rescan changed at one place: its name, the distro whose disk holds
/// it (None on the Windows side), and the figures.
pub(crate) type Effect = (String, Option<String>, Spliced);

/// The toast after a rescan: what the places held before and hold now, and
/// whether all went well. What places inside a WSL disk let go of stays in
/// the disk file until it is compacted: the drive has not got it back. With
/// Docker's data disk among them, `docker` is (its name, what Docker could
/// reclaim before, now): a prune frees space inside the disk, not the file.
pub(crate) fn rescan_summary(effects: &[Effect], docker: Option<&(String, u64, u64)>) -> (String, bool) {
    let delta = |b: u64, a: u64| fmt::delta(a as i64 - b as i64);
    let (before, after) = effects.iter().fold((0u64, 0u64), |s, e| (s.0 + e.2.before, s.1 + e.2.after));
    let gone = effects.iter().filter(|e| e.2.gone).count();
    let mut text = match effects {
        [(name, _, s)] if s.gone => format!("{name} is gone ({})", delta(s.before, 0)),
        [(name, _, s)] if s.before == s.after => format!("{name}: no change · {}", fmt::size(s.after)),
        [(name, _, s)] => format!("{name}: {} → {} ({})", fmt::size(s.before), fmt::size(s.after), delta(s.before, s.after)),
        _ if before == after && gone == 0 => format!("{} locations: no change · {}", effects.len(), fmt::size(after)),
        _ => format!("{} locations: {} → {} ({})", effects.len(), fmt::size(before), fmt::size(after), delta(before, after)),
    };
    if effects.len() > 1 && gone > 0 {
        text.push_str(&format!(" · {gone} gone"));
    }
    // the changes inside WSL disks
    let changed: Vec<&Effect> = effects.iter().filter(|e| e.2.before != e.2.after || e.2.gone).collect();
    let mut distros: Vec<&str> = changed.iter().filter_map(|e| e.1.as_deref()).collect();
    distros.sort_unstable();
    distros.dedup();
    if !distros.is_empty() {
        let (disk, it) = match distros.as_slice() {
            [d] => (format!("the {d} disk"), "it is"),
            _ => ("the WSL disks".to_string(), "they are"),
        };
        let freed: i64 = changed.iter().filter(|e| e.1.is_some()).map(|e| e.2.before as i64 - e.2.after as i64).sum();
        if changed.iter().all(|e| e.1.is_some()) {
            let until = if freed > 0 { format!(" until {it} compacted") } else { String::new() };
            text.push_str(&format!(" · inside {disk}{until}"));
        } else if freed > 0 {
            text.push_str(&format!(" · {} of it inside {disk} until {it} compacted", fmt::size(freed as u64)));
        }
    }
    if let Some((disk, was, now)) = docker.filter(|d| d.1 != d.2) {
        text.push_str(&format!(" · Docker's reclaimable data {} → {}", fmt::size(*was), fmt::size(*now)));
        let shrank = effects.iter().any(|e| e.1.is_none() && &e.0 == disk && e.2.after < e.2.before);
        if now < was && !shrank {
            text.push_str(", freed inside its disk until it is compacted");
        }
    }
    let linked: u64 = effects.iter().map(|e| e.2.linked).sum();
    if linked > 0 {
        text.push_str(&format!(" · {} still on disk through hard links elsewhere", fmt::size(linked)));
    }
    let unread: u64 = effects.iter().map(|e| e.2.unread as u64).sum();
    if unread > 0 {
        text.push_str(&format!(" · {} could not be read (sizes from the last scan)", fmt::count_of(unread, "folder", "folders")));
    }
    (text, unread == 0)
}

/// The places of one fresh tree, found by name (`names`: path in the tree,
/// name in `fresh`); one that could not be read goes to `errors`.
fn part(fresh: Tree, names: Vec<(String, String)>, wsl: Option<(String, u64, u64)>, errors: &mut Vec<(String, String)>) -> Option<RescanPart> {
    let mut places = Vec::new();
    for (path, name) in names {
        match fresh.find_child_exact(fresh.root, &name) {
            Some(c) if fresh.node(c).flags & flags::ERROR != 0 => errors.push((path, "it cannot be read".into())),
            c => places.push((path, c)),
        }
    }
    (!places.is_empty()).then(|| RescanPart { fresh: Arc::new(fresh), places, wsl })
}

/// Scans the places of `tg` again (on a worker): the fresh trees, the places
/// that could not be read (path, why), and the drive's (total, free) after.
/// `disks` are the virtual disks a folder may hold (see `platform::rescan_paths`).
fn scan_again(tg: &RescanTargets, disks: &[String], prog: &Progress, drive: Option<&str>) -> (Vec<RescanPart>, Vec<(String, String)>, Option<(u64, u64)>) {
    let mut parts = Vec::new();
    let mut errors = Vec::new();
    if !tg.windows.is_empty() {
        let fresh = platform::rescan_paths(&tg.windows, disks, prog);
        parts.extend(part(fresh, tg.windows.iter().map(|p| (p.clone(), p.clone())).collect(), None, &mut errors));
    }
    for (d, places) in &tg.linux {
        let linux: Vec<String> = places.iter().map(|p| p.1.clone()).collect();
        match platform::wsl_rescan(d, &linux, prog) {
            Ok((fresh, info)) => {
                let fs = (d.clone(), info.total_bytes.saturating_sub(info.free_bytes), info.total_bytes);
                parts.extend(part(fresh, places.clone(), Some(fs), &mut errors));
            }
            Err(e) => errors.extend(places.iter().map(|p| (p.0.clone(), e.clone()))),
        }
    }
    let drive = drive.and_then(platform::disk_space).map(|s| (s.total, s.free));
    (parts, errors, drive)
}

/// The demo as a rescan finds it (see `strata_core::demo::rescan`).
fn scan_demo(t: &Tree, tg: &RescanTargets) -> Vec<RescanPart> {
    // long enough to see that something runs
    std::thread::sleep(std::time::Duration::from_millis(400));
    let paths = tg.paths();
    let fresh = strata_core::demo::rescan(t, &paths);
    let places = paths
        .into_iter()
        .map(|p| {
            let c = fresh.find_child_exact(fresh.root, &p);
            (p, c)
        })
        .collect();
    vec![RescanPart { fresh: Arc::new(fresh), places, wsl: None }]
}

impl StrataApp {
    /// Scans `paths` of volume `vi` again, and only them, then puts what it
    /// finds in place of what the tree had. The root rescans the volume, a
    /// distro's "/" looks inside the distro again.
    pub(crate) fn rescan_items(&mut self, vi: usize, paths: Vec<String>) {
        let Some(t) = self.vols.get(vi).and_then(|v| v.tree.clone()) else {
            return;
        };
        let name = self.vols[vi].name.clone();
        if self.vols[vi].scan.busy() {
            self.toast(format!("{name} is being scanned; that covers this too"), false);
            return;
        }
        if self.vols[vi].rescan.is_some() {
            self.toast(format!("A rescan of {name} is still running"), false);
            return;
        }
        // what it reads could be deleted before it lands, and the splice would bring it back
        if self.cleaning(vi) {
            self.toast(format!("A cleanup on {name} is running; rescan once it has finished"), false);
            return;
        }
        let nodes: Vec<u32> = paths.iter().filter_map(|p| t.resolve(p)).collect();
        let tg = rescan_targets(&t, &nodes);
        if tg.root {
            self.rescan_volume(vi);
            return;
        }
        for d in &tg.look_inside {
            self.start_wsl_scan(d.clone());
        }
        let count = tg.count();
        if count == 0 {
            if tg.look_inside.is_empty() {
                self.toast(format!("Nothing there can be rescanned; F5 rescans the whole {}", self.vols[vi].kind.noun()), false);
            }
            return;
        }
        self.rescan_seq += 1;
        let id = self.rescan_seq;
        let prog = Arc::new(Progress::default());
        // Docker's figures follow its data disk
        let docker = self.protected_disks().into_iter().find(|(disk, what)| what.starts_with("Docker") && tg.windows.iter().any(|p| p.eq_ignore_ascii_case(disk)));
        let docker = docker.and_then(|d| t.resolve(&d.0)).map(|n| t.name(n).to_string());
        let read_df = docker.is_some() && !self.demo;
        self.vols[vi].rescan = Some(RescanJob { id, count, prog: prog.clone(), started: Instant::now(), docker, measure: None });
        self.vols[vi].rescan_docker = None;
        self.vols[vi].rescan_told = false;
        let demo = self.demo;
        let drive = self.vols[vi].drive.as_ref().map(|d| d.root.clone());
        // WSL's and Docker's disks inside the folders, read on their own
        let inside = |d: &String| tg.windows.iter().any(|p| strata_core::walk::below(d, p, !t.info.linux).is_some());
        let mut disks: Vec<String> = self.protected_disks().into_iter().map(|d| d.0).chain(t.grafts.iter().map(|g| t.path(g.container))).filter(inside).collect();
        disks.sort_unstable();
        disks.dedup();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let spawned = std::thread::Builder::new().name(format!("rescan-{vi}")).spawn(move || {
            // Docker's figures alongside the walk, for the toast to tell what a prune freed inside its disk
            let df = read_df.then(|| std::thread::spawn(platform::docker_df));
            let work = || {
                let _job = crate::crash::job(format!("rescan of {}", tg.paths().join(", ")));
                if demo {
                    (scan_demo(&t, &tg), Vec::new(), None)
                } else {
                    scan_again(&tg, &disks, &prog, drive.as_deref())
                }
            };
            // a rescan that fails still answers, so the volume is free for the next one
            let (parts, errors, drive) = crate::crash::caught(work).unwrap_or_else(|why| (Vec::new(), vec![(tg.paths().into_iter().next().unwrap_or_default(), why)], None));
            let df = df.and_then(|h| h.join().ok().flatten());
            let _ = tx.send(Msg::Rescanned(vi, id, parts, errors, drive, df));
            ctx.request_repaint();
        });
        if let Err(e) = spawned {
            self.vols[vi].rescan = None;
            self.toast(format!("Could not rescan: {e}"), false);
        }
    }

    /// A cleanup is deleting on volume `vi` (commands run in their own terminal).
    pub(crate) fn cleaning(&self, vi: usize) -> bool {
        self.plan.as_ref().is_some_and(|p| p.running && p.entries.iter().any(|e| e.on && e.vol == vi && e.mode != Clean::Command))
    }

    /// Stops the rescan of volume `vi`; what it would find is not taken.
    /// Returns what it was to measure for a cleanup.
    pub(crate) fn cancel_rescan(&mut self, vi: usize) -> Option<crate::follow::Measure> {
        let r = self.vols.get_mut(vi)?.rescan.take()?;
        r.prog.cancel.store(true, Ordering::Relaxed);
        self.settle(vi);
        r.measure
    }

    /// Shift+F5: the items picked, else the one selected, else the folder the
    /// treemap shows.
    pub(crate) fn rescan_selection(&mut self) {
        let Some(t) = self.tree() else {
            return;
        };
        let v = &self.vols[self.cur].view;
        let nodes: Vec<u32> = if !v.multi.is_empty() {
            v.multi.iter().copied().collect()
        } else if let Some(s) = v.selected {
            vec![s]
        } else if v.location != t.root {
            vec![v.location]
        } else {
            Vec::new()
        };
        if nodes.is_empty() {
            self.toast("Select what to rescan; F5 rescans the whole drive".into(), false);
        } else {
            self.acts.push(Act::RescanItems(self.cur, paths_of(&t, &nodes)));
        }
    }

    /// A rescan's answer: what it found goes to the volume's tree, on the
    /// mutation worker like any other change; `df` is what `docker system df`
    /// said with it when Docker's data disk was among the places.
    pub(crate) fn rescanned(&mut self, vi: usize, id: u64, parts: Vec<RescanPart>, errors: Vec<(String, String)>, drive: Option<(u64, u64)>, df: Option<DockerDf>) {
        let v = &mut self.vols[vi];
        if v.rescan.as_ref().is_none_or(|r| r.id != id) {
            return;
        }
        let job = v.rescan.take();
        let measure = job.as_ref().and_then(|r| r.measure.clone());
        // the demo's as `docker system df` would say after its cleaning commands
        let df = job.and_then(|r| r.docker).zip(if self.demo { self.docker.as_ref().map(strata_core::demo::docker_pruned) } else { df });
        if let Some((disk, df)) = df {
            if let Some(was) = &self.docker {
                // told with the splice's effect
                self.vols[vi].rescan_docker = (!parts.is_empty()).then(|| (disk, was.reclaimable(), df.reclaimable()));
            }
            if self.demo {
                for d in self.vols.iter_mut().filter(|d| d.kind == VolKind::Demo) {
                    d.env.docker = Some(df.clone());
                }
            }
            self.docker = Some(df);
            // the analysis after the splice picks it up, the other volumes' run now
            for i in 0..self.vols.len() {
                if (i != vi || parts.is_empty()) && self.vols[i].tree.is_some() {
                    self.run_analysis(i);
                }
            }
        }
        let v = &mut self.vols[vi];
        let mut free = None;
        if let (Some(d), Some((total, f))) = (v.drive.as_mut(), drive) {
            (d.total, d.free) = (total, f);
            free = Some(f);
        }
        if let Some((p, why)) = errors.first() {
            let more = if errors.len() > 1 { format!(" (and {} more)", errors.len() - 1) } else { String::new() };
            self.toast(format!("Could not rescan {p}: {why}{more}"), false);
        }
        if let Some(m) = measure {
            self.measured(vi, m, &parts);
        }
        if parts.is_empty() {
            self.settle(vi);
        } else {
            self.vols[vi].queue.push_back(Mutation::Splice { parts, free });
            self.pump(vi);
        }
    }

    /// The volume whose tree holds `path`, the one on screen first.
    pub(crate) fn vol_holding(&self, path: &str) -> Option<usize> {
        std::iter::once(self.cur).chain(0..self.vols.len()).find(|&i| self.vols.get(i).and_then(|v| v.tree.as_deref()).is_some_and(|t| rescan_place(t, path).is_some()))
    }

    /// What to offer rescanning once a cleanup ran: the places its commands
    /// work on and the WSL disks it compacts, each once, as (volume, path).
    /// The demo runs nothing: it offers the places of the commands whose
    /// effect its rescans show (see `strata_core::demo::shows`).
    pub(crate) fn rescan_after(&self, plan: &CleanPlan, rep: &CleanReport) -> Vec<(usize, String)> {
        let mut asked: Vec<(usize, String)> = Vec::new();
        if rep.commands > 0 {
            let ran = |e: &CleanEntry| e.on && e.mode == Clean::Command && (!self.demo || e.cmd.as_ref().is_some_and(|c| strata_core::demo::shows(&c.text)));
            // a card's command names its places (`Act::RunCmd`); an insight item is one
            if plan.entries.iter().any(ran) {
                asked.extend(plan.rescan.iter().cloned());
            }
            asked.extend(plan.entries.iter().filter(|e| ran(e) && !e.path.is_empty()).map(|e| (e.vol, e.path.clone())));
        }
        for d in &rep.compacting {
            if let Some(wd) = self.distros.iter().find(|x| &x.name == d && !x.vhdx.is_empty()) {
                asked.extend(self.vol_holding(&wd.vhdx).map(|vi| (vi, wd.vhdx.clone())));
            }
        }
        let mut out: Vec<(usize, String)> = Vec::new();
        for (vi, p) in asked {
            let Some(p) = self.vols.get(vi).and_then(|v| v.tree.as_deref()).and_then(|t| rescan_place(t, &p)) else {
                continue;
            };
            if !out.iter().any(|x| x.0 == vi && x.1 == p) {
                out.push((vi, p));
            }
        }
        out
    }

    /// How the rescan offer names `places`: one by what it is (see
    /// `place_name`), several by their number.
    pub(crate) fn places_label(&self, places: &[(usize, String)]) -> String {
        match places {
            [(vi, p)] => place_name(self.vols.get(*vi).and_then(|v| v.tree.as_deref()), p),
            _ => format!("{} locations", places.len()),
        }
    }

    /// Rescans `places`, one rescan per volume, and takes them off the offer.
    pub(crate) fn rescan_places(&mut self, places: &[(usize, String)]) {
        self.rescan_offer.retain(|p| !places.contains(p));
        let mut vols: Vec<usize> = places.iter().map(|p| p.0).collect();
        vols.sort_unstable();
        vols.dedup();
        for vi in vols {
            self.acts.push(Act::RescanItems(vi, places.iter().filter(|p| p.0 == vi).map(|p| p.1.clone()).collect()));
        }
    }

    /// The cleanup dialog's rescan: now, and since its commands (links, a
    /// window closed early) may not have ended, again from the status bar until dismissed
    /// (the demo runs nothing: now is all there is to see).
    pub(crate) fn rescan_from_dialog(&mut self, places: &[(usize, String)]) {
        self.rescan_places(places);
        if !self.demo {
            self.offer_rescan(places);
        }
    }

    /// Keeps offering a rescan of `places` (in the status bar) once the
    /// cleanup dialog is closed, along with what is offered already.
    pub(crate) fn offer_rescan(&mut self, places: &[(usize, String)]) {
        for p in places {
            if !self.rescan_offer.contains(p) {
                self.rescan_offer.push(p.clone());
            }
        }
    }

    /// The offered rescan in the status bar `bar`, ending at `right`: a link
    /// and a cross to dismiss it. Returns where it starts.
    pub(crate) fn rescan_offer_ui(&mut self, ui: &mut Ui, bar: Rect, right: f32) -> f32 {
        if self.rescan_offer.is_empty() {
            return right;
        }
        let pal = self.pal;
        let p = ui.painter().clone();
        let cy = bar.center().y;
        let xr = Rect::from_center_size(pos2(right - 9.0, cy), vec2(18.0, 18.0));
        let x = ui.interact(xr, ui.scope_id().with("rescan-offer-x"), Sense::click());
        if x.hovered() {
            p.rect_filled(xr, CornerRadius::same(5), pal.hover);
        }
        icons::paint(&p, xr.shrink(4.5), Icon::Close, if x.hovered() { pal.text } else { pal.text3 });
        let g = crate::widgets::galley_trunc(ui, &format!("Rescan {}", self.places_label(&self.rescan_offer)), font_semi(12.0), Color32::PLACEHOLDER, 260.0);
        let lr = Rect::from_min_max(pos2(xr.min.x - 4.0 - g.size().x - 18.0, bar.min.y + 3.0), pos2(xr.min.x - 4.0, bar.max.y - 3.0));
        let link = ui.interact(lr, ui.scope_id().with("rescan-offer"), Sense::click());
        // as `widgets::link` draws it
        let col = if link.hovered() { mix(pal.accent, if pal.dark { Color32::WHITE } else { Color32::BLACK }, 0.18) } else { pal.accent };
        icons::paint(&p, Rect::from_min_size(pos2(lr.min.x, cy - 7.0), vec2(14.0, 14.0)), Icon::Refresh, col);
        let ty = cy - g.size().y / 2.0;
        if link.hovered() {
            p.hline(lr.min.x + 18.0..=lr.max.x, ty + g.size().y - 1.5, Stroke::new(1.0, with_alpha(col, 0.7)));
        }
        p.galley(pos2(lr.min.x + 18.0, ty), g, col);
        if link.on_hover_text(AFTER_TIP).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            let places = std::mem::take(&mut self.rescan_offer);
            self.rescan_places(&places);
        }
        if x.on_hover_text("Dismiss").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.rescan_offer.clear();
        }
        lr.min.x
    }
}

/// Puts what rescans found into `t` (on the mutation worker): returns what
/// changed per place, by display name.
pub(crate) fn splice(t: &mut Tree, parts: &[RescanPart], free: Option<u64>) -> Vec<Effect> {
    let used = t.used();
    let mut names = Vec::new();
    let pairs: Vec<Vec<(u32, Option<u32>)>> = parts
        .iter()
        .map(|p| {
            // a place gone from the tree meanwhile (a cleanup) has nothing left to put back
            p.places
                .iter()
                .filter_map(|(path, sub)| {
                    let at = t.resolve(path)?;
                    names.push((t.name(at).to_string(), t.graft_of(at).map(|g| g.distro.clone())));
                    Some((at, *sub))
                })
                .collect()
        })
        .collect();
    let refs: Vec<(&Tree, &[(u32, Option<u32>)])> = parts.iter().zip(&pairs).map(|(p, v)| (&*p.fresh, v.as_slice())).collect();
    let res = t.splice(&refs);
    for (d, fs_used, fs_total) in parts.iter().filter_map(|p| p.wsl.as_ref()) {
        if let Some(g) = t.grafts.iter_mut().find(|g| &g.distro == d) {
            (g.fs_used, g.fs_total) = (*fs_used, *fs_total);
        }
    }
    // the drive's free space as measured, or (demo, folders) moved by what the drive's files gained or lost
    let free = free.or_else(|| {
        let fr = t.children(t.root).iter().copied().find(|&c| t.node(c).flags & flags::FREE != 0)?;
        Some((t.node(fr).alloc as i128 + used as i128 - t.used() as i128).max(0) as u64)
    });
    if let Some(f) = free {
        t.info.free_bytes = f;
        if let Some(fr) = t.children(t.root).iter().copied().find(|&c| t.node(c).flags & flags::FREE != 0) {
            t.nodes[fr as usize].alloc = f;
            t.sort_children_of(t.root);
        }
    }
    names.into_iter().zip(res).filter_map(|((n, d), r)| Some((n, d, r?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;
    const MB: u64 = 1 << 20;
    const DOCKER: &str = "C:\\Users\\sam\\AppData\\Local\\Docker\\wsl\\disk\\docker_data.vhdx";
    const UV_WSL: &str = "\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam\\.cache\\uv";

    fn sp(before: u64, after: u64) -> Spliced {
        Spliced { before, after, ..Default::default() }
    }

    #[test]
    fn summary_says_what_changed() {
        let one = |s: Spliced| rescan_summary(&[("docker_data.vhdx".into(), None, s)], None);
        assert_eq!(one(sp(64 * GB + 300 * MB, 29 * GB + 700 * MB)), ("docker_data.vhdx: 64.3 GB → 29.7 GB (\u{2212}34.6 GB)".into(), true));
        assert_eq!(one(sp(3 * GB, 3 * GB)), ("docker_data.vhdx: no change · 3.00 GB".into(), true));
        assert_eq!(one(Spliced { before: 2 * GB, after: 0, gone: true, ..Default::default() }), ("docker_data.vhdx is gone (\u{2212}2.00 GB)".into(), true));
        assert_eq!(one(sp(GB, 2 * GB)).0, "docker_data.vhdx: 1.00 GB → 2.00 GB (+1.00 GB)");
        let several = [("a".to_string(), None, sp(4 * GB, 3 * GB)), ("b".to_string(), None, Spliced { before: GB, after: 0, gone: true, ..Default::default() })];
        assert_eq!(rescan_summary(&several, None), ("2 locations: 5.00 GB → 3.00 GB (\u{2212}2.00 GB) · 1 gone".into(), true));
        let same = [("a".to_string(), None, sp(GB, GB)), ("b".to_string(), None, sp(GB, GB))];
        assert_eq!(rescan_summary(&same, None).0, "2 locations: no change · 2.00 GB");
        // folders that could not be read, and bytes that only moved to links elsewhere
        let (text, good) = one(Spliced { before: 4 * GB, after: GB, unread: 2, linked: GB, ..Default::default() });
        assert_eq!(
            text,
            "docker_data.vhdx: 4.00 GB → 1.00 GB (\u{2212}3.00 GB) · 1.00 GB still on disk through hard links elsewhere · 2 folders could not be read (sizes from the last scan)"
        );
        assert!(!good);
        // inside a WSL disk the drive gets nothing back before the disk is compacted
        let wsl = |n: &str, d: &str, s: Spliced| (n.to_string(), Some(d.to_string()), s);
        let ubuntu = [wsl("uv", "Ubuntu-24.04", sp(6 * GB, 2 * GB)), wsl("pip", "Ubuntu-24.04", sp(GB, GB))];
        assert_eq!(rescan_summary(&ubuntu, None).0, "2 locations: 7.00 GB → 3.00 GB (\u{2212}4.00 GB) · inside the Ubuntu-24.04 disk until it is compacted");
        assert_eq!(rescan_summary(&ubuntu[1..], None).0, "pip: no change · 1.00 GB");
        assert_eq!(rescan_summary(&[wsl("uv", "Ubuntu-24.04", sp(GB, 2 * GB))], None).0, "uv: 1.00 GB → 2.00 GB (+1.00 GB) · inside the Ubuntu-24.04 disk");
        let both = [wsl("uv", "Ubuntu-24.04", sp(3 * GB, GB)), wsl("uv", "Debian", sp(GB, 0)), ("uv".to_string(), None, sp(2 * GB, GB))];
        assert_eq!(rescan_summary(&both, None).0, "3 locations: 6.00 GB → 2.00 GB (\u{2212}4.00 GB) · 3.00 GB of it inside the WSL disks until they are compacted");
        assert_eq!(rescan_summary(&both[..2], None).0, "2 locations: 4.00 GB → 1.00 GB (\u{2212}3.00 GB) · inside the WSL disks until they are compacted");
        // a prune frees space inside Docker's disk, a compaction gives it to the drive
        let pruned = ("docker_data.vhdx".to_string(), 21 * GB + 700 * MB, 0);
        let disk = |s: Spliced| [("docker_data.vhdx".to_string(), None, s)];
        assert_eq!(
            rescan_summary(&disk(sp(64 * GB, 64 * GB)), Some(&pruned)).0,
            "docker_data.vhdx: no change · 64.0 GB · Docker's reclaimable data 21.7 GB → 0 B, freed inside its disk until it is compacted"
        );
        assert_eq!(rescan_summary(&disk(sp(64 * GB, 40 * GB)), Some(&pruned)).0, "docker_data.vhdx: 64.0 GB → 40.0 GB (\u{2212}24.0 GB) · Docker's reclaimable data 21.7 GB → 0 B");
        let same = ("docker_data.vhdx".to_string(), GB, GB);
        assert_eq!(rescan_summary(&disk(sp(64 * GB, 64 * GB)), Some(&same)).0, "docker_data.vhdx: no change · 64.0 GB");
    }

    #[test]
    fn targets_keep_the_outermost_place_on_each_side() {
        let (t, env) = strata_core::demo::build(42);
        let vhdx = env.wsl[0].vhdx.clone();
        let n = |p: &str| t.resolve(p).unwrap_or_else(|| panic!("{p}"));
        let disk = n(&vhdx);
        let slack = t.children(disk).iter().copied().find(|&c| t.node(c).flags & flags::SLACK != 0).expect("slack");
        let fs_root = t.grafts[0].fs_root;
        // the unused space stands for its disk file; virtual nodes elsewhere for nothing
        assert_eq!(rescan_target(&t, slack), Some(disk));
        assert_eq!(rescan_target(&t, t.root), None);
        assert_eq!(rescan_target(&t, fs_root), None);
        let free = t.children(t.root).iter().copied().find(|&c| t.node(c).flags & flags::FREE != 0).unwrap();
        assert_eq!(rescan_target(&t, free), None);
        assert_eq!(paths_of(&t, &[slack, n(DOCKER)]), vec![vhdx.clone(), DOCKER.to_string()]);
        // the paths the menu hands over come back to the same nodes
        for x in [t.root, fs_root, disk] {
            assert_eq!(paths_of(&t, &[x]).first().and_then(|p| t.resolve(p)), Some(x));
        }
        // a disk file and a place inside it: both
        let tg = rescan_targets(&t, &[disk, n(UV_WSL)]);
        assert_eq!(tg.windows, vec![vhdx.clone()]);
        assert_eq!(tg.linux, vec![("Ubuntu-24.04".to_string(), vec![(UV_WSL.to_string(), "/home/sam/.cache/uv".to_string())])]);
        assert_eq!(tg.count(), 2);
        // a folder and a place inside it: the folder
        let local = "C:\\Users\\sam\\AppData\\Local";
        let tg = rescan_targets(&t, &[n("C:\\Users\\sam\\AppData\\Local\\uv\\cache"), n(local), slack]);
        assert_eq!(tg.windows, vec![local.to_string()]);
        // and a folder with one right inside it, on either side
        let uv = "C:\\Users\\sam\\AppData\\Local\\uv";
        let tg = rescan_targets(&t, &[n(&format!("{uv}\\cache")), n(uv)]);
        assert_eq!((tg.count(), tg.windows), (1, vec![uv.to_string()]));
        let cache = UV_WSL.rsplit_once('\\').unwrap().0;
        let tg = rescan_targets(&t, &[n(UV_WSL), n(cache)]);
        assert_eq!(tg.linux, vec![("Ubuntu-24.04".to_string(), vec![(cache.to_string(), "/home/sam/.cache".to_string())])]);
        // a folder holding a WSL disk keeps it, the places inside are rescanned apart
        let tg = rescan_targets(&t, &[n(local), n(UV_WSL)]);
        assert_eq!((tg.windows.len(), tg.linux.len()), (1, 1));
        // "/" of a distro: look inside again, which covers its places
        let tg = rescan_targets(&t, &[fs_root, n(UV_WSL), n(DOCKER)]);
        assert_eq!(tg.look_inside, vec!["Ubuntu-24.04".to_string()]);
        assert!(tg.linux.is_empty());
        assert_eq!(tg.windows, vec![DOCKER.to_string()]);
        // the root: the whole drive
        let tg = rescan_targets(&t, &[t.root, n(DOCKER)]);
        assert!(tg.root);
        assert_eq!(rescan_targets(&t, &[free]), RescanTargets::default());
    }

    #[test]
    fn a_card_link_takes_the_cards_for_the_other_sides() {
        use strata_core::insights::{analyze, WslCards};
        let (t, env) = strata_core::demo::build(42);
        for cards in [WslCards::Separate, WslCards::Merged] {
            let a = analyze(&t, &strata_core::insights::Env { wsl_cards: cards, ..env.clone() });
            let all: Vec<Vec<u32>> = a.insights.iter().map(|i| (0..i.items.len() as u32).collect()).collect();
            let card = |id: &str| a.insights.iter().position(|i| i.id == id);
            let uv = |nodes: &[u32]| nodes.iter().filter(|&&n| t.name(n) == "uv" || t.path(n).ends_with("\\uv\\cache")).count();
            let win = card("py-caches").expect("py-caches");
            let (own, more, side) = card_places(&t, &a, win, &all);
            match card("py-caches@wsl:Ubuntu-24.04") {
                Some(wsl) => {
                    assert_eq!(cards, WslCards::Separate);
                    // the Windows card takes the WSL one's places too, and the other way round
                    let (wown, wmore, wside) = card_places(&t, &a, wsl, &all);
                    assert_eq!((own.len(), more.len(), side), (wmore.len(), wown.len(), "in WSL"));
                    assert_eq!(wside, "on Windows");
                    assert!(uv(&own) == 1 && uv(&more) == 1, "a uv cache on each side");
                    assert_eq!(card_link(own.len(), more.len(), side).0, format!("Rescan these {} locations (+{} in WSL)", own.len(), more.len()));
                }
                None => {
                    // one card holds both sides
                    assert_eq!(cards, WslCards::Merged);
                    assert!(more.is_empty() && uv(&own) == 2);
                }
            }
        }
        assert_eq!(card_link(1, 0, "in WSL"), ("Rescan this location".into(), "Scan this place again to see what a command or cleanup changed".into()));
        assert_eq!(card_link(3, 2, "on Windows").0, "Rescan these 3 locations (+2 on Windows)");
    }

    #[test]
    fn a_demo_rescan_changes_the_tree_and_the_free_space() {
        let (mut t, _) = strata_core::demo::build(42);
        let free_node = |t: &Tree| t.children(t.root).iter().copied().find(|&c| t.node(c).flags & flags::FREE != 0).unwrap();
        let (free, used) = (t.node(free_node(&t)).alloc, t.used());
        let tg = rescan_targets(&t, &[t.resolve(DOCKER).unwrap(), t.resolve(UV_WSL).unwrap()]);
        let parts = scan_demo(&t, &tg);
        let fx = splice(&mut t, &parts, None);
        assert_eq!(fx.len(), 2);
        assert_eq!((fx[0].0.as_str(), fx[0].1.as_deref()), ("docker_data.vhdx", None));
        assert_eq!((fx[0].2.before, fx[0].2.after), (64 * GB + 300 * MB, 29 * GB + 700 * MB));
        assert_eq!((fx[1].0.as_str(), fx[1].1.as_deref()), ("uv", Some("Ubuntu-24.04")));
        assert!(fx[1].2.after < fx[1].2.before);
        // what Docker's disk gave back is free space now; the uv cache's stays inside the WSL disk
        assert_eq!(used - t.used(), fx[0].2.before - fx[0].2.after);
        assert_eq!(t.node(free_node(&t)).alloc, free + used - t.used());
        assert_eq!(t.info.free_bytes, free + used - t.used());
        // a place gone since is left out; a measured free space wins
        let parts = vec![RescanPart { fresh: Arc::new(Tree::default()), places: vec![("C:\\nowhere".into(), None)], wsl: Some(("Ubuntu-24.04".into(), 7 * GB, 9 * GB)) }];
        assert!(splice(&mut t, &parts, Some(123)).is_empty());
        assert_eq!(t.node(free_node(&t)).alloc, 123);
        assert_eq!((t.grafts[0].fs_used, t.grafts[0].fs_total), (7 * GB, 9 * GB));
    }

    #[test]
    fn the_demo_growth_card_follows_a_rescan_of_its_wsl_disk() {
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        let app = StrataApp::new(&cc, crate::app::Opts { demo: true, no_autoscan: true, ..Default::default() });
        let base = app.vols[0].baseline.clone().unwrap();
        let mut t = Tree::clone(app.vols[0].tree.as_deref().unwrap());
        let vhdx = app.distros[0].vhdx.clone();
        // the rows named after the disk, with what they changed by
        let rows = |t: &Tree| -> Vec<(String, i64)> {
            let g = strata_core::history::diff(t, &base, 32 << 20, 256 << 20);
            g.changes.into_iter().filter(|c| c.label.as_deref() == Some("WSL disk Ubuntu-24.04")).map(|c| (c.path, c.own)).collect()
        };
        // three days ago the disk was 9 GB smaller; the disk alone says so, before a rescan and after
        assert_eq!(rows(&t), vec![(vhdx.clone(), 9 * GB as i64)]);
        let parts = scan_demo(&t, &rescan_targets(&t, &[t.resolve(&vhdx).unwrap()]));
        let fx = splice(&mut t, &parts, None);
        let freed = (fx[0].2.before - fx[0].2.after) as i64;
        assert!(freed > 9 * GB as i64);
        assert_eq!(rows(&t), vec![(vhdx, 9 * GB as i64 - freed)]);
    }

    #[test]
    fn commands_and_offers_name_their_places() {
        let (t, env) = strata_core::demo::build(42);
        let vhdx = env.wsl[0].vhdx.clone();
        let n = |p: &str| t.resolve(p).unwrap_or_else(|| panic!("{p}"));
        let disk = n(&vhdx);
        let slack = t.children(disk).iter().copied().find(|&c| t.node(c).flags & flags::SLACK != 0).expect("slack");
        let uv_win = "C:\\Users\\sam\\AppData\\Local\\uv\\cache";
        let items = [n(uv_win), n(UV_WSL), slack, disk, n(DOCKER), n(uv_win)];
        // a command works on the items on its own side; the unused space is its disk file
        let mut ids = vec![n(uv_win), disk, n(DOCKER)];
        ids.sort_unstable();
        let win = paths_of(&t, &ids);
        assert_eq!(win.len(), 3);
        assert_eq!(cmd_places(&t, items, "powershell"), win);
        assert_eq!(cmd_places(&t, items, "url"), win);
        assert_eq!(cmd_places(&t, items, "wsl:Ubuntu-24.04"), vec![UV_WSL.to_string()]);
        assert_eq!(cmd_places(&t, items, "wsl"), vec![UV_WSL.to_string()]);
        assert!(cmd_places(&t, items, "wsl:Debian").is_empty());
        // a path the tree has, the way a rescan takes it
        assert_eq!(rescan_place(&t, DOCKER).as_deref(), Some(DOCKER));
        assert_eq!(rescan_place(&t, &t.path(slack)), Some(vhdx.clone()));
        assert_eq!(rescan_place(&t, "C:\\nowhere"), None);
        assert_eq!(rescan_place(&t, "C:\\nowhere \u{203a} Unused space inside the virtual disk"), None);
        // how the offer names a place
        assert_eq!(place_name(Some(&t), DOCKER), "docker_data.vhdx");
        assert_eq!(place_name(Some(&t), "\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam\\miniconda3\\pkgs"), "the pkgs folder");
        assert_eq!(place_name(Some(&t), &vhdx), "the Ubuntu-24.04 disk");
        assert_eq!(place_name(Some(&t), "C:\\nowhere\\gone.bin"), "gone.bin");
        assert_eq!(place_name(None, UV_WSL), "uv");
    }

    #[test]
    fn a_cleanup_offers_rescanning_what_its_commands_work_on() {
        use crate::state::PlanKind;
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        let mut app = StrataApp::new(&cc, crate::app::Opts { demo: true, no_autoscan: true, ..Default::default() });
        // as on a real PC, where the commands run
        app.demo = false;
        let t = app.vols[0].tree.clone().unwrap();
        let vhdx = app.distros[0].vhdx.clone();
        let disk = t.resolve(&vhdx).unwrap();
        let slack = t.children(disk).iter().copied().find(|&c| t.node(c).flags & flags::SLACK != 0).expect("slack");
        let cmd = Some(Cmd { text: "docker builder prune -f".into(), shell: "powershell".into(), admin: false });
        let docker = t.resolve(DOCKER).unwrap();
        let entries = vec![
            app.entry_for(0, &t, docker, GB, "Build cache".into(), Clean::Command, cmd.clone(), false),
            app.entry_for(0, &t, docker, GB, "Unused images".into(), Clean::Command, cmd.clone(), false),
            app.entry_for(0, &t, slack, GB, "Ubuntu-24.04 (unused space)".into(), Clean::Command, cmd.clone(), false),
            // deleted by Strata itself (the tree knows), or not run
            app.entry_for(0, &t, t.resolve("C:\\Users\\sam\\Downloads").unwrap(), GB, "Downloads".into(), Clean::Delete, None, false),
            CleanEntry { on: false, ..app.entry_for(0, &t, t.resolve(UV_WSL).unwrap(), GB, "uv".into(), Clean::Command, cmd.clone(), false) },
        ];
        let mut plan = CleanPlan::new("Clean selected items".into(), PlanKind::Insights, entries, true);
        plan.rescan = vec![(0, "C:\\Users\\sam\\AppData\\Local\\uv\\cache".into())];
        let ran = CleanReport { commands: 3, ..Default::default() };
        let want = vec![(0, "C:\\Users\\sam\\AppData\\Local\\uv\\cache".to_string()), (0, DOCKER.to_string()), (0, vhdx.clone())];
        assert_eq!(app.rescan_after(&plan, &ran), want);
        // nothing ran: nothing to look at again; a disk compacted alone: the disk
        assert!(app.rescan_after(&plan, &CleanReport::default()).is_empty());
        let compacted = CleanReport { compacting: vec!["Ubuntu-24.04".into()], ..Default::default() };
        assert_eq!(app.rescan_after(&plan, &compacted), vec![(0, vhdx.clone())]);
        assert_eq!(app.vol_holding(&vhdx), Some(0));
        assert_eq!(app.vol_holding("D:\\nowhere"), None);
        // offered once, rescanned per volume, and then no longer offered
        app.offer_rescan(&want[..2]);
        app.offer_rescan(&want);
        assert_eq!(app.rescan_offer, want);
        app.acts.clear();
        app.rescan_places(&want[1..]);
        assert_eq!(app.rescan_offer, want[..1].to_vec());
        match app.acts.as_slice() {
            [Act::RescanItems(0, paths)] => assert_eq!(paths, &vec![DOCKER.to_string(), vhdx.clone()]),
            _ => panic!("one rescan of volume 0"),
        }
        // the dialog's rescan: now, and offered on while the commands may still run
        app.acts.clear();
        app.rescan_offer.clear();
        app.rescan_from_dialog(&want);
        assert_eq!((app.acts.len(), app.rescan_offer.clone()), (1, want.clone()));
        app.rescan_offer.clear();
        assert_eq!(app.places_label(&want[1..2]), "docker_data.vhdx");
        assert_eq!(app.places_label(&want), "3 locations");
        // the demo runs nothing: it offers only what its rescans show a command do
        app.demo = true;
        assert_eq!(demo_shown(&plan), 0);
        assert!(app.rescan_after(&plan, &ran).is_empty());
        let conda = "\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam\\miniconda3\\pkgs";
        let clean = Some(Cmd { text: "conda clean --all -y".into(), shell: "wsl:Ubuntu-24.04".into(), admin: false });
        let compact = Some(Cmd { text: strata_core::insights::compact_script("", DOCKER), shell: "powershell".into(), admin: true });
        let mut entries = plan.entries.clone();
        entries.push(app.entry_for(0, &t, t.resolve(conda).unwrap(), GB, "conda packages".into(), Clean::Command, clean.clone(), false));
        entries.push(app.entry_for(0, &t, t.resolve(conda).unwrap(), GB, "conda packages".into(), Clean::Command, clean, false));
        entries.push(app.entry_for(0, &t, docker, 0, "Compact the disk".into(), Clean::Command, compact, true));
        let plan = CleanPlan::new("Clean selected items".into(), PlanKind::Insights, entries, true);
        assert_eq!(demo_shown(&plan), 2);
        assert_eq!(app.rescan_after(&plan, &ran), vec![(0, conda.to_string()), (0, DOCKER.to_string())]);
        // a card's listing command: nothing to look at again in the demo
        let df = Some(Cmd { text: "docker system df -v".into(), shell: "powershell".into(), admin: false });
        let mut e = app.entry_for(0, &Tree::default(), u32::MAX, 0, "Docker Desktop data disk".into(), Clean::Command, df, false);
        e.path = String::new();
        let mut card = CleanPlan::new("Docker Desktop data disk".into(), PlanKind::Command, vec![e], false);
        card.rescan = vec![(0, DOCKER.to_string())];
        let one = CleanReport { commands: 1, ..Default::default() };
        assert!(app.rescan_after(&card, &one).is_empty());
        app.demo = false;
        assert_eq!(app.rescan_after(&card, &one), vec![(0, DOCKER.to_string())]);
    }
}
