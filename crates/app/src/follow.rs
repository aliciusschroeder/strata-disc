//! After a cleanup's commands started: their windows are followed, what they
//! report goes to the run's record in the history, and once every command on
//! a place is through, the place is scanned again by itself to measure what
//! it lost. What cannot be told that way (a window closed early) is offered
//! for a rescan by hand.

use crate::app::{Msg, StrataApp};
use crate::cleanlog::{Live, Outcome, PlaceRec, Run};
use crate::cleanup::{By, CmdPlace};
use crate::cmdrun::{self, Seen, Window};
use crate::rescan::{rescan_place, rescan_summary, rescan_target, Effect};
use crate::state::{CleanPlan, RescanPart, VolKind};
use std::sync::Arc;
use strata_core::insights::Clean;
use strata_core::tree::{flags, Spliced, Tree};

/// A run whose windows are followed.
pub(crate) struct Follow {
    /// Its id.
    run: String,
    windows: Vec<(Arc<Window>, bool)>,
    /// Its places not looked at again yet (indexes in `Run::places`).
    places: Vec<usize>,
}

/// Places of a run on one volume, scanned again to measure them.
#[derive(Clone, Debug, PartialEq)]
pub struct Measure {
    pub run: String,
    /// (index in `Run::places`, path)
    pub places: Vec<(usize, String)>,
}

/// The node among `kept` that a rescan of node `n` is part of: itself, or a
/// folder around it (a disk file is read alone, its interior apart).
fn within(t: &Tree, kept: &[u32], n: u32) -> Option<usize> {
    let linux = t.graft_of(n).is_some();
    let mut up = std::iter::once(n).chain(t.ancestors(n).take_while(|&a| !linux || t.node(a).flags & flags::CONTAINER == 0));
    up.find_map(|a| kept.iter().position(|&k| k == a))
}

/// What place `path` holds in what a rescan found; None when it could not be read.
fn found(parts: &[RescanPart], path: &str) -> Option<u64> {
    parts.iter().find_map(|p| {
        let at = p.places.iter().find(|x| x.0 == path)?;
        Some(at.1.map_or(0, |c| p.fresh.node(c).alloc))
    })
}

impl StrataApp {
    /// The places the ticked commands and compactions of `plan` work on, the
    /// outermost ones, each with all that works in it. Links are left out:
    /// they cannot be followed. So are whole drives and distros. (The demo
    /// runs nothing.)
    pub(crate) fn command_places(&self, plan: &CleanPlan) -> Vec<CmdPlace> {
        if self.demo {
            return Vec::new();
        }
        let mut asked: Vec<(usize, String, By)> = Vec::new();
        for e in plan.entries.iter().filter(|e| e.on && e.mode == Clean::Command) {
            let Some(c) = e.cmd.as_ref().filter(|c| c.shell != "url") else { continue };
            let by = By::Cmd(c.text.clone(), c.shell.clone());
            if !e.path.is_empty() {
                asked.push((e.vol, e.path.clone(), by.clone()));
            }
            // a card's command names its places (`Act::RunCmd`)
            if plan.done.is_none() {
                asked.extend(plan.rescan.iter().map(|(v, p)| (*v, p.clone(), by.clone())));
            }
        }
        let deleted_in = |d: &str| plan.entries.iter().any(|e| e.on && e.mode != Clean::Command && e.linux.as_ref().is_some_and(|l| l.0 == d));
        for c in plan.compact.iter().filter(|c| c.on && deleted_in(&c.distro)) {
            asked.extend(self.vol_holding(&c.vhdx).map(|vi| (vi, c.vhdx.clone(), By::Compact(c.distro.clone()))));
        }
        let mut vols: Vec<usize> = asked.iter().map(|a| a.0).collect();
        vols.sort_unstable();
        vols.dedup();
        let protected = self.protected_disks();
        let mut out = Vec::new();
        for vi in vols {
            let Some(t) = self.vols.get(vi).filter(|v| v.kind != VolKind::Image).and_then(|v| v.tree.as_deref()) else { continue };
            let mut nodes: Vec<(u32, &By)> =
                asked.iter().filter(|a| a.0 == vi).filter_map(|a| Some((rescan_target(t, t.resolve(&rescan_place(t, &a.1)?)?).filter(|&n| n != t.root)?, &a.2))).collect();
            // outer places first
            nodes.sort_by_key(|x| (t.depth(x.0), x.0));
            let mut kept: Vec<u32> = Vec::new();
            let mut places: Vec<CmdPlace> = Vec::new();
            for (n, by) in nodes {
                let i = within(t, &kept, n).unwrap_or_else(|| {
                    kept.push(n);
                    places.push(self.cmd_place(vi, t, n, &protected));
                    places.len() - 1
                });
                if !places[i].by.contains(by) {
                    places[i].by.push(by.clone());
                }
            }
            out.extend(places);
        }
        out
    }

    fn cmd_place(&self, vi: usize, t: &Tree, n: u32, protected: &[(String, String)]) -> CmdPlace {
        let path = t.path(n);
        let linux = t.graft_of(n).map(|g| (g.distro.clone(), t.linux_path(n).unwrap_or_default()));
        let what = protected.iter().find(|d| linux.is_none() && d.0.eq_ignore_ascii_case(&path)).map(|d| d.1.as_str());
        let docker = what.is_some_and(|w| w.starts_with("Docker"));
        let graft = t.grafts.iter().find(|g| g.container == n).map(|g| g.distro.as_str());
        let distro = self.distros.iter().find(|d| d.vhdx.eq_ignore_ascii_case(&path)).map(|d| d.name.as_str());
        let name = match (&linux, docker, distro.or(graft)) {
            (Some((_, p)), ..) => p.clone(),
            (_, true, _) => format!("Docker Desktop's data disk ({})", t.name(n)),
            (_, _, Some(d)) => format!("{d} disk ({})", t.name(n)),
            _ => path.clone(),
        };
        CmdPlace { vol: vi, disk: linux.is_none() && (what.is_some() || graft.is_some()), path, linux, name, docker, by: Vec::new() }
    }

    /// Of the places to rescan by hand after a cleanup, those its followed
    /// `run` does not look at by itself.
    pub(crate) fn not_followed(&self, places: Vec<(usize, String)>, run: &Run, windows: &[Arc<Window>]) -> Vec<(usize, String)> {
        let followed = followed_places(run, windows);
        let taken = |vi: usize, p: &str| {
            let t = self.vols.get(vi)?.tree.as_deref()?;
            let kept: Vec<u32> = followed.iter().map(|&i| &run.places[i]).filter(|r| r.vol == vi).filter_map(|r| t.resolve(&r.path)).collect();
            within(t, &kept, t.resolve(p)?)
        };
        places.into_iter().filter(|(vi, p)| taken(*vi, p).is_none()).collect()
    }

    /// Follows the windows of `run`, which is in the history already.
    pub(crate) fn follow_run(&mut self, run: &Run, windows: Vec<Arc<Window>>) {
        if windows.is_empty() {
            return;
        }
        for (no, w) in windows.iter().enumerate() {
            let (w, id, tx, ctx) = (w.clone(), run.id.clone(), self.tx.clone(), self.ctx.clone());
            std::thread::spawn(move || {
                cmdrun::watch(&w, |seen| {
                    let _ = tx.send(Msg::Window(id.clone(), no, seen));
                    ctx.request_repaint();
                })
            });
        }
        self.follows.push(Follow { run: run.id.clone(), places: followed_places(run, &windows), windows: windows.into_iter().map(|w| (w, false)).collect() });
    }

    /// News of window `no` of run `id`.
    pub(crate) fn window_news(&mut self, id: &str, no: usize, seen: Seen) {
        self.cleanlog.update(id, |r| r.take(&seen));
        let Some(fi) = self.follows.iter().position(|f| f.run == id) else { return };
        if !seen.over || no >= self.follows[fi].windows.len() {
            return;
        }
        let Some(run) = self.cleanlog.run(id).cloned() else {
            self.follows.remove(fi);
            return;
        };
        let f = &mut self.follows[fi];
        f.windows[no].1 = true;
        // the places every command is through with
        let open: Vec<usize> = f.windows.iter().filter(|w| !w.1).flat_map(|w| w.0.cmds.iter().copied()).collect();
        let (wait, ready): (Vec<usize>, Vec<usize>) = f.places.iter().partition(|&&i| run.places[i].commands.iter().any(|c| open.contains(c)));
        f.places = wait;
        let shut: Vec<usize> = f.windows.iter().filter(|w| w.0.shutdown).flat_map(|w| w.0.cmds.iter().copied()).collect();
        if f.windows.iter().all(|w| w.1) {
            self.follows.remove(fi);
        }
        let mut offer = Vec::new();
        for i in ready {
            let p = &run.places[i];
            let unknown = p.commands.iter().any(|&c| run.commands[c].state.outcome == Outcome::Unknown);
            // looking inside a distro again would start it
            let stopped = p.distro.is_some() && p.commands.iter().any(|c| shut.contains(c));
            if unknown || (stopped && (p.before != p.after || p.after.is_none())) {
                offer.push((p.vol, p.path.clone()));
            } else if !stopped {
                self.measure(p.vol, Measure { run: id.to_string(), places: vec![(i, p.path.clone())] });
            }
        }
        self.offer_late(id, offer);
        self.tell_window(&run, &seen);
    }

    /// Says how a window's commands ended; what they freed is told once it is measured.
    fn tell_window(&mut self, run: &Run, seen: &Seen) {
        let of = |o: Outcome| seen.cmds.iter().filter(|c| c.1.outcome == o).filter_map(|c| run.commands.get(c.0)).collect::<Vec<_>>();
        let (failed, unknown, done) = (of(Outcome::Failed), of(Outcome::Unknown), of(Outcome::Done));
        let more = |n: usize| if n > 1 { format!(" (and {} more)", n - 1) } else { String::new() };
        if let Some(c) = failed.first() {
            self.toast_for(format!("Failed ({}): {}{}", c.state.why(), c.title(), more(failed.len())), false, 9.0);
        } else if let Some(c) = unknown.first() {
            self.toast_for(format!("The window closed before it was done, outcome unknown: {}{}", c.title(), more(unknown.len())), false, 9.0);
        } else if let Some(c) = done.first() {
            let measured = seen.cmds.iter().any(|c| run.places.iter().any(|p| p.commands.contains(&c.0)));
            if !measured {
                self.toast(format!("Finished: {}{}", c.title(), more(done.len())), true);
            }
        }
    }

    /// Offers `places` of run `id` for a rescan by hand: in its dialog while it is open, else in the status bar.
    fn offer_late(&mut self, id: &str, places: Vec<(usize, String)>) {
        match self.plan.as_mut().filter(|p| p.run == id && p.done.is_some()) {
            Some(p) => {
                for x in places {
                    if !p.rescan.contains(&x) {
                        p.rescan.push(x);
                    }
                }
            }
            None => self.offer_rescan(&places),
        }
    }

    /// Queues places of volume `vi` to be scanned again once nothing else runs on it.
    pub(crate) fn measure(&mut self, vi: usize, m: Measure) {
        match self.measures.iter_mut().find(|x| x.0 == vi && x.1.run == m.run) {
            Some(x) => x.1.places.extend(m.places),
            None => self.measures.push((vi, m)),
        }
    }

    /// Starts the queued rescans whose volume is free: no scan, no other
    /// rescan and no cleanup runs on it. One run at a time per volume.
    pub(crate) fn pump_measures(&mut self) {
        let mut i = 0;
        while i < self.measures.len() {
            let vi = self.measures[i].0;
            let v = &self.vols[vi];
            if v.scan.busy() || v.rescan.is_some() || !v.queue.is_empty() || v.mutating || self.cleaning(vi) {
                i += 1;
                continue;
            }
            let (_, mut m) = self.measures.remove(i);
            // closed meanwhile: what it holds stays unknown
            let Some(t) = self.vols[vi].tree.clone() else { continue };
            // gone from the tree since (a full scan, a cleanup)
            let gone: Vec<usize> = m.places.iter().filter(|p| t.resolve(&p.1).is_none()).map(|p| p.0).collect();
            m.places.retain(|p| !gone.contains(&p.0));
            self.cleanlog.update(&m.run, |r| {
                for i in gone {
                    if let Some(p) = r.places.get_mut(i).filter(|p| p.after.is_none()) {
                        p.set_after(0);
                    }
                }
            });
            if m.places.is_empty() {
                continue;
            }
            self.rescan_items(vi, m.places.iter().map(|p| p.1.clone()).collect());
            match self.vols[vi].rescan.as_mut() {
                Some(r) => r.measure = Some(m),
                None => self.offer_measure(vi, m),
            }
        }
    }

    /// Offers the places of a measurement that did not come about.
    pub(crate) fn offer_measure(&mut self, vi: usize, m: Measure) {
        let places = m.places.into_iter().map(|p| (vi, p.1)).collect();
        self.offer_late(&m.run, places);
    }

    /// The rescan for `m` on volume `vi` is through: its record gets what the
    /// places hold now, and the toast tells what the commands freed.
    pub(crate) fn measured(&mut self, vi: usize, m: Measure, parts: &[RescanPart]) {
        let after: Vec<(usize, Option<u64>)> = m.places.iter().map(|p| (p.0, found(parts, &p.1))).collect();
        self.cleanlog.update(&m.run, |r| {
            for &(i, a) in &after {
                // (inside WSL the window measured it already, the same way as before)
                if let (Some(p), Some(a)) = (r.places.get_mut(i).filter(|p| p.after.is_none()), a) {
                    p.set_after(a);
                }
            }
        });
        let unread = m.places.iter().zip(&after).filter(|x| x.1 .1.is_none()).map(|x| (vi, x.0 .1.clone())).collect();
        self.offer_late(&m.run, unread);
        let Some(run) = self.cleanlog.run(&m.run) else { return };
        let effects: Vec<Effect> = m.places.iter().filter_map(|p| run.places.get(p.0)).filter_map(effect).collect();
        // without the size before, the toast of the rescan itself tells what changed
        if effects.len() != m.places.len() {
            return;
        }
        let docker = m.places.iter().filter_map(|p| run.places.get(p.0)).find(|p| p.docker).zip(run.docker.as_ref());
        let docker = docker.and_then(|(p, d)| Some((short(p), d.before.as_ref()?.reclaimable(), d.after.as_ref()?.reclaimable())));
        let failed = run.commands.iter().enumerate().any(|(i, c)| c.state.outcome == Outcome::Failed && m.places.iter().any(|p| run.places[p.0].commands.contains(&i)));
        let (text, good) = rescan_summary(&effects, docker.as_ref());
        let title = run.title.clone();
        self.vols[vi].rescan_told = true;
        self.toast_for(format!("{title}: {text}"), good && !failed, 9.0);
    }

    /// What is still expected of run `id`.
    pub(crate) fn live(&self, id: &str) -> Live {
        let mut out = Live::default();
        if id.is_empty() {
            return out;
        }
        for f in self.follows.iter().filter(|f| f.run == id) {
            out.cmds.extend(f.windows.iter().filter(|w| !w.1).flat_map(|w| w.0.cmds.iter().copied()));
        }
        let running = self.vols.iter().filter_map(|v| v.rescan.as_ref()?.measure.as_ref());
        for m in self.measures.iter().map(|m| &m.1).chain(running).filter(|m| m.run == id) {
            out.places.extend(m.places.iter().map(|p| p.0));
        }
        out
    }

    /// The runs something is still expected of.
    pub(crate) fn live_runs(&self) -> Vec<(String, Live)> {
        let running = self.vols.iter().filter_map(|v| v.rescan.as_ref()?.measure.as_ref());
        let mut ids: Vec<&String> = self.follows.iter().map(|f| &f.run).chain(self.measures.iter().map(|m| &m.1.run)).chain(running.map(|m| &m.run)).collect();
        ids.sort_unstable();
        ids.dedup();
        ids.into_iter().map(|id| (id.clone(), self.live(id))).collect()
    }

    /// Commands of cleanups that have not ended yet.
    pub(crate) fn commands_running(&self) -> usize {
        let ended = |f: &Follow, c: usize| self.cleanlog.run(&f.run).and_then(|r| r.commands.get(c)).is_none_or(|c| c.state.outcome != Outcome::Unknown);
        self.follows.iter().map(|f| f.windows.iter().filter(|w| !w.1).flat_map(|w| &w.0.cmds).filter(|&&c| !ended(f, c)).count()).sum()
    }
}

/// The places of `run` that commands in `windows` work on, and nothing else does.
fn followed_places(run: &Run, windows: &[Arc<Window>]) -> Vec<usize> {
    let ours = |c: &usize| windows.iter().any(|w| w.cmds.contains(c));
    (0..run.places.len()).filter(|&i| !run.places[i].commands.is_empty() && run.places[i].commands.iter().all(ours)).collect()
}

/// A place's name in a toast: a disk's file, a folder's own name.
fn short(p: &PlaceRec) -> String {
    p.path.rsplit(['\\', '/']).next().unwrap_or(&p.path).to_string()
}

/// What the commands changed at a place, when it was measured before and after.
fn effect(p: &PlaceRec) -> Option<Effect> {
    let (before, after) = (p.before?, p.after?);
    Some((short(p), p.distro.clone(), Spliced { before, after, gone: after == 0 && before > 0, ..Default::default() }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Opts;
    use crate::cleanlog::{command_lines, CmdRec, CmdState, EntryRec, Status};
    use crate::state::{CleanEntry, CleanReport, CompactOpt, PlanKind};
    use strata_core::insights::Cmd;

    const GB: u64 = 1 << 30;
    const DOCKER: &str = "C:\\Users\\sam\\AppData\\Local\\Docker\\wsl\\disk\\docker_data.vhdx";
    const UV: &str = "C:\\Users\\sam\\AppData\\Local\\uv\\cache";
    const UV_WSL: &str = "\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam\\.cache\\uv";
    const PS: &str = "powershell";
    const WSL: &str = "wsl:Ubuntu-24.04";

    fn app() -> StrataApp {
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        let mut app = StrataApp::new(&cc, Opts { demo: true, no_autoscan: true, ..Default::default() });
        // as on a real PC, where the commands run; the history stays in memory
        app.demo = false;
        app
    }

    fn cmd(app: &StrataApp, path: &str, text: &str, shell: &str) -> CleanEntry {
        let t = app.vols[0].tree.clone().unwrap();
        app.entry_for(0, &t, t.resolve(path).unwrap_or(u32::MAX), GB, text.into(), Clean::Command, Some(Cmd { text: text.into(), shell: shell.into(), admin: false }), false)
    }

    fn window(cmds: &[usize], shutdown: bool) -> Arc<Window> {
        let child = crate::platform::Child::unseen();
        Arc::new(Window { dir: "nowhere".into(), child, cmds: cmds.to_vec(), linux: vec![], docker: false, shutdown, drives: vec![] })
    }

    fn place(path: &str, commands: &[usize], before: Option<u64>) -> PlaceRec {
        let distro = path.starts_with("\\\\wsl").then(|| "Ubuntu-24.04".to_string());
        PlaceRec { path: path.into(), name: path.into(), commands: commands.to_vec(), before, distro, ..Default::default() }
    }

    /// A run of `n` commands on `places`, in the history and followed in `windows`.
    fn start(app: &mut StrataApp, id: &str, n: usize, places: Vec<PlaceRec>, windows: Vec<Arc<Window>>) {
        let commands = (0..n).map(|i| CmdRec { text: format!("{id} {i}"), shell: PS.into(), started: true, ..Default::default() }).collect();
        let entries = (0..n).map(|i| EntryRec { command: Some(i), mode: "command".into(), status: Status::Unknown, ..Default::default() }).collect();
        let run = Run { id: id.into(), title: "Clean".into(), commands, entries, places, ..Default::default() };
        app.cleanlog.add(run.clone());
        app.follows.push(Follow { run: id.into(), places: followed_places(&run, &windows), windows: windows.into_iter().map(|w| (w, false)).collect() });
    }

    fn seen(cmds: &[(usize, Outcome)], over: bool) -> Seen {
        let state = |o: Outcome| CmdState { outcome: o, exit: (o == Outcome::Failed).then_some(2), began: Some(1), ..Default::default() };
        Seen { cmds: cmds.iter().map(|c| (c.0, state(c.1))).collect(), over, ..Default::default() }
    }

    /// Lets the rescan under way end and land (the demo's, which shows what the commands did).
    fn settle(app: &mut StrataApp) {
        let t0 = std::time::Instant::now();
        while app.vols[0].rescan.is_some() || app.vols[0].mutating {
            assert!(t0.elapsed().as_secs() < 30);
            std::thread::sleep(std::time::Duration::from_millis(10));
            app.process_msgs();
        }
    }

    #[test]
    fn commands_share_the_places_they_work_on() {
        let mut app = app();
        let vhdx = app.distros[0].vhdx.clone();
        let t = app.vols[0].tree.clone().unwrap();
        let mut off = cmd(&app, "C:\\Users\\sam\\Downloads", "off", PS);
        off.on = false;
        let deleted = app.entry_for(0, &t, t.resolve(UV_WSL).unwrap(), GB, "uv".into(), Clean::Delete, None, false);
        let entries = vec![
            cmd(&app, DOCKER, "docker builder prune -f", PS),
            cmd(&app, DOCKER, "docker image prune -f", PS),
            cmd(&app, UV, "uv cache prune", PS),
            // inside the place above
            cmd(&app, "C:\\Users\\sam\\AppData\\Local\\uv", "uv cache clean", PS),
            cmd(&app, UV_WSL, "uv cache clean", WSL),
            // a link cannot be followed, the drive is no place
            cmd(&app, "C:\\Users\\sam\\Downloads", "steam://uninstall/1", "url"),
            cmd(&app, "C:\\", "vssadmin", PS),
            off,
            deleted,
        ];
        let mut plan = CleanPlan::new("Clean selected items".into(), PlanKind::Insights, entries, true);
        plan.compact = vec![CompactOpt { distro: "Ubuntu-24.04".into(), vhdx: vhdx.clone(), on: true }];
        let places = app.command_places(&plan);
        let by = |p: &str| places.iter().find(|x| x.path == p).map(|x| x.by.clone()).unwrap_or_default();
        let c = |text: &str, shell: &str| By::Cmd(text.into(), shell.into());
        assert_eq!(by(DOCKER), [c("docker builder prune -f", PS), c("docker image prune -f", PS)]);
        assert_eq!(by("C:\\Users\\sam\\AppData\\Local\\uv"), [c("uv cache clean", PS), c("uv cache prune", PS)]);
        // inside the distro and its disk file on Windows: apart
        assert_eq!(by(UV_WSL), [c("uv cache clean", WSL)]);
        assert_eq!(by(&vhdx), [By::Compact("Ubuntu-24.04".into())]);
        assert_eq!(places.len(), 4);
        let of = |p: &str| places.iter().find(|x| x.path == p).unwrap();
        assert!(of(&vhdx).disk && !of(&vhdx).docker && !of(UV_WSL).disk);
        assert_eq!(of(UV_WSL).linux, Some(("Ubuntu-24.04".into(), "/home/sam/.cache/uv".into())));
        assert_eq!(of(&vhdx).name, "Ubuntu-24.04 disk (ext4.vhdx)");
        // Docker's data disk (where the demo has it)
        app.demo = true;
        let d = app.cmd_place(0, &t, t.resolve(DOCKER).unwrap(), &app.protected_disks());
        app.demo = false;
        assert!(d.docker && d.disk && d.name == "Docker Desktop's data disk (docker_data.vhdx)");
        // a card's command: its places
        let mut e = cmd(&app, "", "uv cache prune", PS);
        e.path = String::new();
        let mut card = CleanPlan::new("uv".into(), PlanKind::Command, vec![e], false);
        card.rescan = vec![(0, UV.into())];
        assert_eq!(app.command_places(&card).iter().map(|p| p.path.as_str()).collect::<Vec<_>>(), [UV]);
        // the dialog offers only what is not followed: what lies in a followed place is
        let run = Run { places: vec![place("C:\\Users\\sam\\AppData\\Local\\uv", &[0], None), place(DOCKER, &[1], None)], ..Default::default() };
        let offer = vec![(0, UV.to_string()), (0, UV_WSL.to_string()), (0, DOCKER.to_string())];
        assert_eq!(app.not_followed(offer.clone(), &run, &[window(&[0], false)]), offer[1..].to_vec());
        assert_eq!(app.rescan_after(&card, &CleanReport { commands: 1, ..Default::default() }), vec![(0, UV.to_string())]);
    }

    #[test]
    fn a_place_is_measured_once_all_its_commands_ended() {
        let mut app = app();
        let docker = app.vols[0].tree.as_ref().map(|t| t.node(t.resolve(DOCKER).unwrap()).alloc).unwrap();
        // two windows, one place for both
        start(&mut app, "r1", 2, vec![place(DOCKER, &[0, 1], Some(docker + GB))], vec![window(&[0], false), window(&[1], false)]);
        app.window_news("r1", 0, seen(&[(0, Outcome::Done)], true));
        assert!(app.measures.is_empty() && app.live("r1").cmds == [1] && app.commands_running() == 1);
        app.window_news("r1", 1, seen(&[(1, Outcome::Unknown)], false));
        assert!(app.measures.is_empty());
        app.window_news("r1", 1, seen(&[(1, Outcome::Failed)], true));
        assert!(app.follows.is_empty() && app.measures.len() == 1 && app.rescan_offer.is_empty());
        assert_eq!(app.live("r1").places, [0]);
        // a rescan of the drive runs already: it waits for it
        app.demo = true;
        app.rescan_items(0, vec![UV.into()]);
        app.pump_measures();
        assert!(app.measures.len() == 1 && app.vols[0].rescan.as_ref().unwrap().measure.is_none());
        settle(&mut app);
        app.pump_measures();
        assert!(app.measures.is_empty() && app.vols[0].rescan.as_ref().unwrap().measure.is_some());
        app.toasts.clear();
        settle(&mut app);
        // the record has the size from right before the commands, not from the scan
        let r = app.cleanlog.run("r1").unwrap().clone();
        let after = 29 * GB + 700 * (1 << 20);
        assert_eq!((r.places[0].before, r.places[0].after, r.places[0].freed), (Some(docker + GB), Some(after), Some((docker + GB - after) as i64)));
        assert_eq!((r.entries[0].status, r.entries[1].status, r.error_count()), (Status::Done, Status::Failed, 1));
        assert!(app.live_runs().is_empty());
        // told once, as measured
        assert_eq!(app.toasts.len(), 1, "{:?}", app.toasts.iter().map(|t| &t.text).collect::<Vec<_>>());
        assert!(app.toasts[0].text.starts_with("Clean: docker_data.vhdx: 65.3 GB → 29.7 GB"), "{}", app.toasts[0].text);
        let lines = command_lines(&r, &Live::default());
        assert!(lines.iter().any(|l| l.0.contains("by 2 commands together")) && lines.iter().any(|l| l.0 == "Failed (exit code 2): r1 1"), "{lines:?}");
    }

    #[test]
    fn a_window_closed_early_leaves_it_to_you() {
        let mut app = app();
        start(&mut app, "r1", 1, vec![place(UV, &[0], Some(GB))], vec![window(&[0], false)]);
        start(&mut app, "r2", 1, vec![place(DOCKER, &[0], Some(GB))], vec![window(&[0], false)]);
        // the dialog of the second run is open: it offers its place, the other goes to the status bar
        let mut plan = CleanPlan::new("Clean".into(), PlanKind::Insights, vec![], true);
        (plan.run, plan.done) = ("r2".into(), Some(CleanReport::default()));
        app.plan = Some(plan);
        app.window_news("r1", 0, seen(&[(0, Outcome::Unknown)], true));
        app.window_news("r2", 0, seen(&[(0, Outcome::Unknown)], true));
        assert!(app.follows.is_empty() && app.measures.is_empty());
        assert_eq!(app.rescan_offer, [(0, UV.to_string())]);
        assert_eq!(app.plan.as_ref().unwrap().rescan, [(0, DOCKER.to_string())]);
        let r = app.cleanlog.run("r1").unwrap();
        assert_eq!((r.entries[0].status, r.places[0].after), (Status::Unknown, None));
        // news of a run nobody knows
        app.window_news("other", 0, seen(&[(0, Outcome::Done)], true));
    }

    #[test]
    fn a_stopped_distro_is_not_started_again() {
        let mut app = app();
        let vhdx = app.distros[0].vhdx.clone();
        let held = app.vols[0].tree.as_ref().map(|t| t.node(t.resolve(&vhdx).unwrap()).alloc).unwrap();
        let mut disk = place(&vhdx, &[1], Some(held));
        disk.disk = true;
        start(&mut app, "r1", 2, vec![place(UV_WSL, &[0], None), disk], vec![window(&[0, 1], true)]);
        let mut s = seen(&[(0, Outcome::Done), (1, Outcome::Done)], true);
        s.places = vec![(0, Some(5 * GB), Some(GB))];
        app.window_news("r1", 0, s);
        // the disk file alone is read; the place inside was measured by the script, a rescan is offered
        assert_eq!(app.measures, [(0, Measure { run: "r1".into(), places: vec![(1, vhdx)] })]);
        assert_eq!(app.rescan_offer, [(0, UV_WSL.to_string())]);
        app.demo = true;
        app.pump_measures();
        settle(&mut app);
        let r = app.cleanlog.run("r1").unwrap();
        // inside WSL and on Windows apart, the space counted once
        assert_eq!(r.freed_inside(), 4 * GB);
        let disk = r.places[1].freed.unwrap() as u64;
        assert!(disk > 4 * GB && r.freed_windows() == disk && r.total() == disk);
    }

    #[test]
    fn a_measurement_survives_what_stops_its_rescan() {
        let mut app = app();
        let m = Measure { run: "r1".into(), places: vec![(0, UV.into())] };
        start(&mut app, "r1", 1, vec![place(UV, &[0], Some(9 * GB))], vec![window(&[0], false)]);
        app.follows.clear();
        app.demo = true;
        // stopped by hand: offered
        app.measure(0, m.clone());
        app.pump_measures();
        assert_eq!(app.cancel_rescan(0), Some(m.clone()));
        app.offer_measure(0, m.clone());
        assert_eq!(app.rescan_offer, [(0, UV.to_string())]);
        // the place is gone from the tree by the time it is its turn
        let t = app.vols[0].tree.clone().unwrap();
        let mut gone = Tree::clone(&t);
        gone.remove_subtree(t.resolve(UV).unwrap());
        app.vols[0].tree = Some(Arc::new(gone));
        app.measure(0, m.clone());
        app.pump_measures();
        assert!(app.vols[0].rescan.is_none() && app.measures.is_empty());
        assert_eq!(app.cleanlog.run("r1").unwrap().places[0].freed, Some(9 * GB as i64));
        // the volume was closed
        app.vols[0].tree = None;
        app.measure(0, Measure { run: "r1".into(), places: vec![(0, DOCKER.into())] });
        app.pump_measures();
        assert!(app.measures.is_empty());
    }
}
