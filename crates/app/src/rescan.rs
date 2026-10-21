//! Rescanning some places of a volume (Shift+F5, "Rescan" in the menus):
//! what to scan again, the scans on a worker, and the toast saying what
//! changed. The tree takes the result through `Mutation::Splice` (see
//! `Tree::splice`).

use crate::app::{Act, Msg, StrataApp};
use crate::platform;
use crate::state::{Mutation, RescanJob, RescanPart, VolKind};
use rustc_hash::FxHashSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;
use strata_core::fmt;
use strata_core::insights::{Clean, DockerDf};
use strata_core::tree::{flags, Spliced, Tree};
use strata_core::walk::Progress;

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

/// What a rescan changed at one place: its name, the distro whose disk holds
/// it (None on the Windows side), and the figures.
pub(crate) type Effect = (String, Option<String>, Spliced);

/// What Docker can reclaim (`docker system df`).
pub(crate) fn reclaimable(df: &DockerDf) -> u64 {
    df.images_reclaimable + df.containers_reclaimable + df.volumes_reclaimable + df.build_cache_reclaimable
}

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
    #[cfg(windows)]
    let drive = drive.and_then(strata_core::win::volume_info).map(|v| (v.total, v.free));
    #[cfg(not(windows))]
    let drive = drive.and(None);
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
                self.toast("Nothing there can be rescanned; F5 rescans the whole drive".into(), false);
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
        self.vols[vi].rescan = Some(RescanJob { id, count, prog: prog.clone(), started: Instant::now(), docker });
        self.vols[vi].rescan_docker = None;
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
            let work = std::panic::AssertUnwindSafe(|| if demo { (scan_demo(&t, &tg), Vec::new(), None) } else { scan_again(&tg, &disks, &prog, drive.as_deref()) });
            // a rescan that fails still answers, so the volume is free for the next one
            let (parts, errors, drive) =
                std::panic::catch_unwind(work).unwrap_or_else(|_| (Vec::new(), vec![(tg.paths().into_iter().next().unwrap_or_default(), "internal error".into())], None));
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
    pub(crate) fn cancel_rescan(&mut self, vi: usize) {
        if let Some(r) = self.vols.get_mut(vi).and_then(|v| v.rescan.take()) {
            r.prog.cancel.store(true, Ordering::Relaxed);
            self.settle(vi);
        }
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
        // the demo's as `docker system df` would say after its cleaning commands
        let df = v.rescan.take().and_then(|r| r.docker).zip(if self.demo { self.docker.as_ref().map(strata_core::demo::docker_pruned) } else { df });
        if let Some((disk, df)) = df {
            if let Some(was) = &self.docker {
                // told with the splice's effect
                self.vols[vi].rescan_docker = (!parts.is_empty()).then(|| (disk, reclaimable(was), reclaimable(&df)));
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
        if parts.is_empty() {
            self.settle(vi);
        } else {
            self.vols[vi].queue.push_back(Mutation::Splice { parts, free });
            self.pump(vi);
        }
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
        let app = StrataApp::new(&cc, crate::app::Opts { demo: true, scan_paths: Vec::new(), no_autoscan: true });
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
}
