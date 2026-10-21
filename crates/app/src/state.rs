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
    pub dupes: Option<Vec<strata_core::dupes::DupGroup>>,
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
}

impl ScopeCache {
    /// Whether item `i` of insight `ii` is in scope.
    pub fn has(&self, ii: usize, i: usize) -> bool {
        self.items.get(ii).is_some_and(|v| v.binary_search(&(i as u32)).is_ok())
    }
}
