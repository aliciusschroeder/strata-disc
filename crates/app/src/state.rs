//! Application state shared by the views.

use crate::platform::Drive;
use crate::treemap::{ColorMode, Layout};
use egui::TextureHandle;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Instant;
use strata_core::history::Growth;
use strata_core::insights::{Analysis, Env, Safety, WslCards, WslDistro};
use strata_core::query::Results;
use strata_core::tree::Tree;
use strata_core::walk::Progress;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ThemeChoice {
    #[default]
    System,
    Dark,
    Light,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    pub scan_on_start: bool,
    pub ask_admin: bool,
    pub wsl_auto: bool,
    pub wsl_start_stopped: bool,
    pub show_free: bool,
    pub color_mode: ColorMode,
    pub excluded: Vec<String>,
    pub sidebar_w: f32,
    pub tree_h: f32,
    pub permanent_default: bool,
    pub min_insight_mb: u64,
    pub keep_history: usize,
    pub sidebar_hidden: bool,
    /// The user declined administrator rights once; don't ask at every start.
    pub admin_declined: bool,
    /// Window size and position (logical points) and maximized state.
    pub window: Option<[f32; 4]>,
    pub maximized: bool,
    /// WSL items in insights: cards of their own per distro, or together with Windows items.
    pub wsl_cards: WslCards,
    /// Reports replace user names in the paths they list.
    pub anonymize_reports: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: ThemeChoice::System,
            scan_on_start: true,
            ask_admin: true,
            wsl_auto: true,
            wsl_start_stopped: false,
            show_free: false,
            color_mode: ColorMode::Type,
            excluded: Vec::new(),
            sidebar_w: 410.0,
            tree_h: 330.0,
            permanent_default: false,
            min_insight_mb: 64,
            keep_history: 40,
            sidebar_hidden: false,
            admin_declined: false,
            window: None,
            maximized: false,
            wsl_cards: WslCards::Separate,
            anonymize_reports: true,
        }
    }
}

impl Settings {
    pub fn path() -> std::path::PathBuf {
        crate::platform::data_dir().join("settings.json")
    }
    pub fn load() -> Settings {
        std::fs::read_to_string(Self::path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    pub fn save(&self) {
        let p = Self::path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(p, s);
        }
    }
}

#[derive(Clone)]
pub enum ScanState {
    Idle,
    Scanning { prog: Arc<Progress>, started: Instant },
    Done,
    Failed(String),
}

impl ScanState {
    pub fn busy(&self) -> bool {
        matches!(self, ScanState::Scanning { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Sort {
    #[default]
    Size,
    Name,
    Files,
    Modified,
}

#[derive(Default)]
pub struct View {
    pub location: u32,
    pub selected: Option<u32>,
    pub expanded: FxHashSet<u32>,
    pub back: Vec<u32>,
    pub fwd: Vec<u32>,
    pub rows: Vec<(u32, u16)>,
    pub rows_key: (u64, u64, Sort, bool),
    pub expand_gen: u64,
    pub scroll_to: Option<u32>,
    pub sort: Sort,
    /// Reverse of the column's natural order (A→Z for names, largest first otherwise).
    pub asc: bool,
    /// Extra nodes picked with Ctrl/Shift-click.
    pub multi: FxHashSet<u32>,
    /// Anchor row for Shift-click ranges.
    pub anchor: Option<u32>,
    pub tree_offset: f32,
    pub tree_view_h: f32,
    /// Sidebar scope kept against the selection (see `ScopeHold`).
    pub hold: Option<ScopeHold>,
    /// First row of the tree table in view and how far it is scrolled past.
    pub top: Option<(u32, f32)>,
    /// Row to put back at the top of the table once the rows are built again
    /// (the tree changed under it).
    pub keep_top: Option<(u32, f32)>,
    /// What the last tree change could not put back yet (see `carry::Restore`).
    pub restore: Option<Box<crate::carry::Restore>>,
}

pub struct WslSlot {
    pub distro: WslDistro,
    pub container: Option<u32>,
    pub state: ScanState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VolKind {
    Drive,
    Folder,
    Demo,
}

pub struct Volume {
    pub name: String,
    pub title: String,
    pub drive: Option<Drive>,
    pub kind: VolKind,
    pub root_path: String,
    pub scan: ScanState,
    pub tree: Option<Arc<Tree>>,
    pub gen: u64,
    pub analysis: Option<Arc<Analysis>>,
    pub analysis_gen: u64,
    /// Bumped whenever a new analysis is installed (the cleanup colors follow it).
    pub analysis_seq: u64,
    pub analyzing: bool,
    pub cleanup: Arc<FxHashMap<u32, Safety>>,
    pub growth: Option<Growth>,
    /// The snapshot the growth card compares against, to redo it after a cleanup.
    pub baseline: Option<Arc<strata_core::history::Snapshot>>,
    /// Number of the latest growth computation asked for (older answers are dropped).
    pub growth_seq: u64,
    pub env: Env,
    pub view: View,
    pub wsl: Vec<WslSlot>,
    pub last_scan_ms: u64,
    /// Duplicate sets of the tree they were found in (ids stay valid while a
    /// cleanup keeps them; copies changed since drop out where they are used).
    pub dupes: Option<Arc<strata_core::dupes::DupIndex>>,
    pub dupes_gen: u64,
    pub dupes_running: bool,
    pub dupes_cancel: Arc<std::sync::atomic::AtomicBool>,
    /// Closed folder tabs stay in the list so volume indices remain stable.
    pub hidden: bool,
    /// Tree changes waiting for the mutation worker (grafts, removals).
    pub queue: std::collections::VecDeque<Mutation>,
    pub mutating: bool,
    /// Analysis requested while one was running.
    pub analysis_dirty: bool,
    /// Save a history snapshot once the WSL interiors are grafted.
    pub history_pending: bool,
    /// The next install of a scan also rescans the WSL distros (F5).
    pub rescan_wsl: bool,
    /// Some places being scanned again (Shift+F5), at most one at a time.
    pub rescan: Option<RescanJob>,
    /// Docker's data disk by name, and what Docker could reclaim before and
    /// after the rescan whose splice is on its way: its toast tells it.
    pub rescan_docker: Option<(String, u64, u64)>,
    /// The insights shown before the tree was replaced, kept up (dimmed) until the new tree's arrive.
    pub stale: Option<Stale>,
}

/// An analysis of an earlier tree, with what it takes to draw it as it was.
pub struct Stale {
    pub analysis: Arc<Analysis>,
    /// The tree its node ids belong to.
    pub tree: Arc<Tree>,
    /// Its scope cache key: tree generation, analysis number, sidebar scope.
    pub gen: u64,
    pub seq: u64,
    pub scope: u32,
}

/// A rescan of some places of a volume (see `StrataApp::rescan_items`).
pub struct RescanJob {
    /// Its answer counts only while it is the volume's job.
    pub id: u64,
    /// Places being scanned again.
    pub count: usize,
    pub prog: Arc<Progress>,
    pub started: Instant,
    /// Docker Desktop's data disk is among the places (its name): Docker's figures follow.
    pub docker: Option<String>,
}

/// What a rescan found at some places of one volume, in one fresh tree.
pub struct RescanPart {
    /// Its root holds one child per place (see `Tree::splice`).
    pub fresh: Arc<Tree>,
    /// (path in the volume's tree, the place's node in `fresh`, None when it is gone)
    pub places: Vec<(String, Option<u32>)>,
    /// The distro scanned inside, with its filesystem's used and total bytes now.
    pub wsl: Option<(String, u64, u64)>,
}

/// A change applied to a volume's tree off the UI thread.
pub enum Mutation {
    Graft {
        distro: String,
        vhdx: String,
        inner: Arc<Tree>,
    },
    /// Removed nodes with their paths; `gen` is the tree they were taken from,
    /// so a newer tree maps them by path instead of by id.
    Clean {
        removed: Vec<(u32, String, Dest)>,
        gen: u64,
        sid: Option<String>,
        free: Option<u64>,
    },
    /// What rescans found, put in place of what the tree had; `free` is the
    /// drive's free space measured after them.
    Splice {
        parts: Vec<RescanPart>,
        free: Option<u64>,
    },
}

impl Volume {
    pub fn new(name: String, title: String, drive: Option<Drive>, kind: VolKind, root_path: String) -> Self {
        Volume {
            name,
            title,
            drive,
            kind,
            root_path,
            scan: ScanState::Idle,
            tree: None,
            gen: 0,
            analysis: None,
            analysis_gen: 0,
            analysis_seq: 0,
            analyzing: false,
            cleanup: Arc::new(FxHashMap::default()),
            growth: None,
            baseline: None,
            growth_seq: 0,
            env: Env::default(),
            view: View::default(),
            wsl: Vec::new(),
            last_scan_ms: 0,
            dupes: None,
            dupes_gen: 0,
            dupes_running: false,
            dupes_cancel: Default::default(),
            hidden: false,
            queue: Default::default(),
            mutating: false,
            analysis_dirty: false,
            history_pending: false,
            rescan_wsl: false,
            rescan: None,
            rescan_docker: None,
            stale: None,
        }
    }

    /// More changes to the tree are on their way: a scan or rescan, grafts
    /// queued or running, WSL distros being looked inside.
    pub fn awaits_changes(&self) -> bool {
        self.scan.busy() || self.rescan.is_some() || self.mutating || !self.queue.is_empty() || self.wsl.iter().any(|s| s.state.busy())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TmKey {
    pub vol: usize,
    pub gen: u64,
    pub root: u32,
    pub w: usize,
    pub h: usize,
    pub mode: ColorMode,
    pub hl_gen: u64,
    /// Analysis generation, only in the Cleanup lens (other lenses ignore it).
    pub cleanup_gen: u64,
    pub show_free: bool,
    pub dark: bool,
    pub kind: Option<u8>,
}

pub struct Anim {
    pub start: f64,
    pub dur: f64,
    /// UV rect of the old/new texture at t=0 and t=1.
    pub from_uv: egui::Rect,
    pub to_uv: egui::Rect,
    pub tex: TextureHandle,
}

#[derive(Default)]
pub struct TreemapState {
    pub tex: Option<TextureHandle>,
    pub layout: Option<Arc<Layout>>,
    pub key: Option<TmKey>,
    pub pending: Option<TmKey>,
    pub anim: Option<Anim>,
    /// Zoom-out animation waiting for the parent's texture: (volume, node zoomed out of).
    pub pending_zoom_out: Option<(usize, u32)>,
    pub hover: Option<usize>,
    pub kind_filter: Option<strata_core::kind::Kind>,
    pub render_ms: u64,
    /// Recently shown pictures, so going back or zooming out is instant.
    pub cache: Vec<(TmKey, TextureHandle, Arc<Layout>)>,
    /// Time of the last wheel zoom (touchpads send many small events).
    pub last_wheel: f64,
    /// Node whose right-click menu is open: (volume, generation, node).
    pub menu_node: Option<(usize, u64, u32)>,
    /// Dominant file type per node for (volume, generation), reused across renders.
    pub dom: Option<(usize, u64, Arc<Vec<u8>>)>,
}

#[derive(Default)]
pub struct SearchState {
    pub text: String,
    pub active: bool,
    pub gen: u64,
    pub last_change: f64,
    pub dirty: bool,
    pub results: Vec<(usize, u32)>,
    pub per_vol: Vec<(usize, Results)>,
    pub running: bool,
    pub selected: usize,
    pub hl: Option<Arc<FxHashSet<u32>>>,
    pub hl_gen: u64,
    pub focus: bool,
    /// Terms the parser did not understand.
    pub errors: Vec<String>,
    /// Also list matches inside other matches.
    pub nested: bool,
    /// Where the syntax help was drawn (kept open while the pointer is on it).
    pub help_rect: Option<egui::Rect>,
    /// Result to pick again once the search ran on a changed tree: (volume,
    /// path, the index picked meanwhile; another pick drops it).
    pub keep: Option<(usize, String, usize)>,
}

#[derive(Clone, Debug)]
pub struct CleanEntry {
    pub vol: usize,
    pub node: u32,
    pub path: String,
    pub linux: Option<(String, String)>,
    pub bytes: u64,
    pub label: String,
    pub mode: strata_core::insights::Clean,
    pub cmd: Option<strata_core::insights::Cmd>,
    pub admin: bool,
    /// Insight the entry came from (empty for manual deletes).
    pub group: String,
    /// Ticked in the confirmation dialog.
    pub on: bool,
    /// Why deleting this is dangerous (system folder, WSL disk…).
    pub danger: Option<String>,
    /// Nodes inside the entry that always stay (see `insights::Item::keep`).
    pub keep: Vec<u32>,
    /// A copy of a duplicate: the dialog lists the copies of a set together.
    pub dup: Option<DupRef>,
}

impl CleanEntry {
    /// The copy of a duplicate cleaning keeps by default, while unticked: the
    /// group and "Select all" ticks leave it out of their counts.
    pub fn kept_copy(&self) -> bool {
        !self.on && self.dup.as_ref().is_some_and(|d| d.keep)
    }

    /// Ticked or unticked with its group or "Select all": ticking brings a
    /// duplicate back to its default, the copy kept stays unticked.
    pub fn tick(&mut self, on: bool) {
        self.on = on && !self.dup.as_ref().is_some_and(|d| d.keep);
    }
}

/// One copy of a duplicate set in a cleanup plan.
#[derive(Clone, Debug)]
pub struct DupRef {
    /// The set's place in the plan and the copy's place in the set (the list keeps this order).
    pub set: u32,
    pub copy: u32,
    /// The set's name and count ("ubuntu.iso", "3 copies"), and what one copy takes.
    pub name: String,
    pub head: String,
    pub each: u64,
    /// The copy cleaning keeps by default: left unticked.
    pub keep: bool,
    /// "modified 2025-03-01 · C:", "modified 2026-09-21 · WSL Ubuntu-24.04".
    pub detail: String,
    /// The copy and the folders around it, innermost first: a ticked folder takes it along.
    pub up: Vec<u32>,
    /// The set's copies the plan does not list to tick (on its first entry):
    /// the dialog shows where they are, the guard counts them.
    pub stays: Vec<DupStay>,
}

/// A copy of a duplicate the plan does not list to tick in its set: inside a
/// copy of a duplicate folder (that folder's set decides), not deletable from
/// here, or listed by another set of the plan (its tick there decides).
#[derive(Clone, Debug)]
pub struct DupStay {
    /// Its short path and detail, as for the copies listed, and its path for the hover.
    pub label: String,
    pub detail: String,
    pub path: String,
    pub bytes: u64,
    pub linux: bool,
    /// "inside a duplicate folder", "not deletable from here", "listed above".
    pub why: &'static str,
    /// The full reason it cannot be deleted, for the hover.
    pub reason: Option<String>,
    /// As `DupRef::up`.
    pub up: Vec<u32>,
    /// Listed by another set: it goes when ticked there.
    pub listed: bool,
}

/// What a plan does to the nodes its entries name: deletes them (true) or
/// goes around them (false, unticked), as the cleanup does. Commands other
/// than a duplicate copy's own are not known to delete anything.
pub fn plan_fate(entries: &[CleanEntry]) -> FxHashMap<(usize, u32), bool> {
    use strata_core::insights::Clean;
    let mut fate: FxHashMap<(usize, u32), bool> = FxHashMap::default();
    for e in entries {
        if e.mode != Clean::Command {
            *fate.entry((e.vol, e.node)).or_default() |= e.on;
        } else if e.on && e.dup.is_some() {
            fate.insert((e.vol, e.node), true);
        }
    }
    fate
}

/// Whether the copy at `up` (itself, then the folders around it) on volume
/// `vol` is left by a plan of `fate`: the first node named on the way up decides.
pub fn left_by(fate: &FxHashMap<(usize, u32), bool>, vol: usize, up: &[u32]) -> bool {
    up.iter().find_map(|&n| fate.get(&(vol, n))).is_none_or(|&gone| !gone)
}

/// The duplicate sets of which no copy would be left, as (set, name) in set
/// order: every copy listed is ticked or inside a ticked folder, and so is
/// every copy not listed.
pub fn every_copy_goes(entries: &[CleanEntry]) -> Vec<(u32, String)> {
    let fate = plan_fate(entries);
    let left = |vol: usize, up: &[u32]| left_by(&fate, vol, up);
    let mut sets: FxHashMap<u32, (&str, bool)> = FxHashMap::default();
    for (e, d) in entries.iter().filter_map(|e| e.dup.as_ref().map(|d| (e, d))) {
        let s = sets.entry(d.set).or_insert((&d.name, false));
        s.1 |= left(e.vol, &d.up) || d.stays.iter().any(|x| left(e.vol, &x.up));
    }
    let mut out: Vec<(u32, String)> = sets.into_iter().filter(|s| !s.1 .1).map(|(k, (name, _))| (k, name.to_string())).collect();
    out.sort_by_key(|s| s.0);
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanKind {
    /// Selected insight items.
    Insights,
    /// Files and folders picked in the tree, treemap or search.
    Delete,
    /// A single command from an insight card.
    Command,
}

/// Compacting a WSL disk after deleting inside it.
#[derive(Clone, Debug)]
pub struct CompactOpt {
    pub distro: String,
    pub vhdx: String,
    pub on: bool,
}

pub struct CleanPlan {
    pub title: String,
    pub kind: PlanKind,
    pub entries: Vec<CleanEntry>,
    pub permanent: bool,
    pub running: bool,
    pub done: Option<CleanReport>,
    pub compact: Vec<CompactOpt>,
    /// Typed confirmation for dangerous deletes.
    pub typed: String,
    /// The trees the entries were taken from, per volume, with their generation:
    /// the plan runs against exactly what was reviewed, even after a rescan.
    pub snap: FxHashMap<usize, (u64, Arc<Tree>)>,
    /// Nodes other insight items stand for; folders cleaned by age or contents
    /// go around them unless they are ticked themselves.
    pub keep: FxHashMap<usize, Arc<FxHashSet<u32>>>,
    /// Progress of the run, and its Cancel switch.
    pub progress: Option<Arc<crate::cleanup::CleanProgress>>,
    /// Places the plan's commands work on, by (volume, path): offered for a
    /// rescan once they ran (see `StrataApp::rescan_after`).
    pub rescan: Vec<(usize, String)>,
}

impl CleanPlan {
    pub fn new(title: String, kind: PlanKind, entries: Vec<CleanEntry>, permanent: bool) -> Self {
        CleanPlan {
            title,
            kind,
            entries,
            permanent,
            running: false,
            done: None,
            compact: Vec::new(),
            typed: String::new(),
            snap: FxHashMap::default(),
            keep: FxHashMap::default(),
            progress: None,
            rescan: Vec::new(),
        }
    }
}

/// A removed file or folder: where it was in the plan's tree and where its bytes went.
#[derive(Clone, Debug)]
pub struct Removed {
    pub vol: usize,
    pub node: u32,
    pub path: String,
    pub dest: Dest,
}

/// Where the bytes of a removed node went.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dest {
    /// Space is free on the Windows volume now.
    Freed,
    /// Moved to the Recycle Bin: still used until the bin is emptied.
    Recycled,
    /// Freed inside a WSL disk: Windows gets it back after compaction.
    InsideWsl,
    /// Was not there any more: dropped from the tree, nothing counted.
    Gone,
}

#[derive(Clone, Debug, Default)]
pub struct CleanReport {
    /// Freed on the Windows volume right away.
    pub freed: u64,
    /// Moved to the Recycle Bin.
    pub recycled: u64,
    /// Freed inside WSL disks, per distro.
    pub wsl: Vec<(String, u64)>,
    pub removed: Vec<Removed>,
    /// Generation of each volume's tree the plan ran against.
    pub gens: FxHashMap<usize, u64>,
    pub errors: Vec<(String, String)>,
    pub commands: usize,
    /// Distros whose disks are being compacted.
    pub compacting: Vec<String>,
    /// Stopped by the user before everything was done.
    pub cancelled: bool,
    /// Labels of the ticked entries a stop left untouched or half done.
    pub skipped: Vec<String>,
    /// Files and folders to delete, how many were dealt with and how many removed.
    pub items: usize,
    pub items_done: usize,
    pub items_removed: usize,
    /// How long the run took.
    pub ms: u64,
    /// The full record for the cleanup history.
    pub run: crate::cleanlog::Run,
}

impl CleanReport {
    pub fn add_wsl(&mut self, distro: &str, bytes: u64) {
        match self.wsl.iter_mut().find(|x| x.0 == distro) {
            Some(x) => x.1 += bytes,
            None => self.wsl.push((distro.to_string(), bytes)),
        }
    }
}

pub struct Toast {
    pub text: String,
    pub until: f64,
    pub good: bool,
    /// Work in progress: a spinner, up until the work removes it.
    pub spin: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SideTab {
    #[default]
    Insights,
    Details,
    Types,
}

/// Scope the Insights and Types tabs keep while the selection is one the
/// sidebar made itself (clicking an insight item) or after "Whole drive";
/// it ends when the selection (or, with nothing selected, the location)
/// moves anywhere else. Each volume has its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScopeHold {
    pub gen: u64,
    /// `selected.unwrap_or(location)` the hold is for.
    pub target: u32,
    pub scope: u32,
}

impl ScopeHold {
    /// The held scope, while the selection is still the one the hold was made for.
    pub fn scope_for(&self, gen: u64, target: u32) -> Option<u32> {
        (self.gen == gen && self.target == target).then_some(self.scope)
    }

    /// The hold once the view's target is `target`: picking the same node
    /// again keeps it, anything else ends it for good.
    pub fn kept_for(self, target: u32) -> Option<ScopeHold> {
        (self.target == target).then_some(self)
    }
}

/// Insight items inside the sidebar scope: on the scope node, inside it, or
/// around it. Built once per (volume, tree generation, analysis, scope).
pub struct ScopeCache {
    pub key: (usize, u64, u64, u32),
    /// Per insight, in analysis order: indices of its items in scope, ascending.
    pub items: Vec<Vec<u32>>,
    /// Per insight: what its card shows as size for those items.
    pub bytes: Vec<u64>,
    /// Safe, rebuildable and review-first bytes in scope, each folder counted once.
    pub totals: [u64; 3],
    /// Per insight: for a duplicates card in a folder scope, its copies there.
    pub here: Vec<Option<CopiesHere>>,
}

/// The copies of a duplicates card's items inside the sidebar scope.
#[derive(Clone, Debug, Default)]
pub struct CopiesHere {
    /// Per item in scope (as `ScopeCache::items`): what cleaning deletes here.
    pub bytes: Vec<u64>,
    /// Copies here, and those cleaning leaves.
    pub copies: u32,
    pub kept: u32,
}

impl ScopeCache {
    /// Whether item `i` of insight `ii` is in scope.
    pub fn has(&self, ii: usize, i: usize) -> bool {
        self.items.get(ii).is_some_and(|v| v.binary_search(&(i as u32)).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use strata_core::insights::Clean;

    /// A plan entry for `node` (inside `up`), a copy of duplicate `set` when given.
    fn entry(node: u32, up: &[u32], set: Option<u32>, keep: bool, on: bool) -> CleanEntry {
        CleanEntry {
            vol: 0,
            node,
            path: String::new(),
            linux: None,
            bytes: 1,
            label: String::new(),
            mode: Clean::Delete,
            cmd: None,
            admin: false,
            group: String::new(),
            on,
            danger: None,
            keep: Vec::new(),
            dup: set.map(|s| DupRef {
                set: s,
                copy: 0,
                name: format!("set {s}"),
                head: "2 copies".into(),
                each: 1,
                keep,
                detail: String::new(),
                up: std::iter::once(node).chain(up.iter().copied()).collect(),
                stays: Vec::new(),
            }),
        }
    }

    /// A copy the plan does not list, at `up` (itself first).
    fn stay(up: &[u32]) -> DupStay {
        DupStay {
            label: String::new(),
            detail: String::new(),
            path: String::new(),
            bytes: 1,
            linux: false,
            why: "inside a duplicate folder",
            reason: None,
            up: up.to_vec(),
            listed: false,
        }
    }

    #[test]
    fn a_duplicate_is_blocked_only_when_no_copy_is_left() {
        let e = |node: u32, set: Option<u32>, on: bool| entry(node, &[], set, false, on);
        // other entries never count, ticked or not
        assert!(every_copy_goes(&[e(1, None, true), e(2, None, false)]).is_empty());
        // in any order, in set order
        let entries = [e(1, Some(2), true), e(2, Some(0), true), e(3, Some(1), true), e(4, Some(2), true), e(5, Some(0), false), e(6, Some(1), true)];
        assert_eq!(every_copy_goes(&entries), [(1, "set 1".to_string()), (2, "set 2".to_string())]);
        // a copy not listed (inside a duplicate folder, 10) is left: fine
        let mut es = [e(1, Some(3), true), e(2, Some(3), true)];
        es[0].dup.as_mut().unwrap().stays = vec![stay(&[10, 20, 30])];
        assert!(every_copy_goes(&es).is_empty());
        // unless a ticked entry holds it (another card's folder 20 around it)
        let mut more = es.to_vec();
        more.push(e(20, None, true));
        assert_eq!(every_copy_goes(&more), [(3, "set 3".to_string())]);
        // an unticked entry between them is gone around, so the copy is left
        more.push(e(10, None, false));
        assert!(every_copy_goes(&more).is_empty());
        // a listed copy left unticked is gone around, also inside a ticked folder
        let es = [entry(1, &[40], Some(4), true, false), e(2, Some(4), true), e(40, None, true)];
        assert!(every_copy_goes(&es).is_empty());
        // a copy removed by a command, unticked, is not gone around
        let mut es = [entry(1, &[50], Some(5), true, false), e(2, Some(5), true)];
        es[0].mode = Clean::Command;
        assert!(every_copy_goes(&es).is_empty());
        let mut more = es.to_vec();
        more.push(e(50, None, true));
        assert_eq!(every_copy_goes(&more), [(5, "set 5".to_string())]);
    }

    #[test]
    fn ticking_everything_brings_duplicates_back_to_their_default() {
        // a set of three as listed (the copy kept unticked) and an entry of another card
        let mut es = [entry(1, &[], Some(0), true, false), entry(2, &[], Some(0), false, true), entry(3, &[], Some(0), false, true), entry(4, &[], None, false, true)];
        let default: Vec<bool> = es.iter().map(|e| e.on).collect();
        // the copy kept is not counted while unticked, so the list reads "all ticked"
        assert_eq!(es.iter().filter(|e| !e.kept_copy()).count(), 3);
        // unticking all, then ticking all again, keeps that copy
        es.iter_mut().for_each(|e| e.tick(false));
        assert!(es.iter().all(|e| !e.on));
        es.iter_mut().for_each(|e| e.tick(true));
        assert_eq!(es.iter().map(|e| e.on).collect::<Vec<_>>(), default);
        assert!(every_copy_goes(&es).is_empty());
        // ticked by hand it counts, and every copy is ticked
        es[0].on = true;
        assert!(!es[0].kept_copy());
        assert_eq!(every_copy_goes(&es), [(0, "set 0".to_string())]);
    }
}
