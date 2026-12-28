//! Main application: state, background jobs, layout.

use crate::crash;
use crate::icons::{self, Icon};
use crate::platform::{self, DriveKind};
use crate::state::*;
use crate::theme::{self, font, font_semi, with_alpha, Pal};
use crate::treemap::Rendered;
use crate::widgets;
use crossbeam_channel::{unbounded, Receiver, Sender};
use egui::{pos2, vec2, Align2, Color32, CornerRadius, Frame, Margin, Rect, Sense, Stroke, StrokeKind, Ui};
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;
use strata_core::fmt;
use strata_core::history::{self, Growth};
use strata_core::insights::{self, Analysis, Clean, Cmd, DockerDf, Env, Safety, WslDistro};
use strata_core::query::{self, Query, Results};
use strata_core::tree::{flags, Tree};
use strata_core::walk::Progress;

pub enum Msg {
    Scanned(usize, Result<Tree, String>),
    WslScanned(String, Result<Tree, String>),
    /// A mutation batch finished: (volume, gen it started from, new tree,
    /// whether node ids may have changed (a graft replaced, a splice), whether
    /// it applied a cleanup, what rescans changed per place).
    Mutated(usize, u64, Tree, bool, bool, Vec<crate::rescan::Effect>),
    /// Places scanned again: (volume, job id, what was found, places that
    /// could not be read (path, why), the drive's (total, free) after,
    /// Docker's figures read with them).
    Rescanned(usize, u64, Vec<RescanPart>, Vec<(String, String)>, Option<(u64, u64)>, Option<DockerDf>),
    Analyzed(usize, u64, Analysis),
    Treemap(TmKey, Rendered),
    Search(u64, Vec<(usize, Results)>),
    Cleaned(CleanReport),
    /// How the commands in a cleanup's terminal window stand: (run id, window, what is known).
    Window(String, usize, crate::cmdrun::Seen),
    Distros(Vec<WslDistro>),
    Docker(Option<DockerDf>),
    Games(Vec<insights::Game>),
    /// (volume, growth, its baseline snapshot, request number: only the latest counts)
    Growth(usize, Option<Growth>, Option<Arc<history::Snapshot>>, u64),
    Dupes(usize, u64, strata_core::dupes::DupIndex),
    Picked(String),
    /// File-type totals for the Types tab: (vol, gen, location), per kind, per extension.
    TypeStats((usize, u64, u32), Vec<(strata_core::kind::Kind, u64, u64)>, Vec<(String, u64, u64)>),
    /// Freed-if-deleted and age buckets for the Details tab.
    DetailStats((usize, u64, u32), Option<u64>, [u64; 7]),
    /// Work broke off with an internal error (a panic); nothing else answers for it.
    Broke(Work, String),
    /// A report was written: (its title, the file or why not).
    Report(&'static str, Result<std::path::PathBuf, String>),
}

/// Background work whose failure has to be told apart from its results.
#[derive(Clone, Copy)]
pub enum Work {
    /// (volume, gen)
    Analysis(usize, u64),
    /// (volume, gen)
    Dupes(usize, u64),
    Treemap(TmKey),
    Search(u64),
    /// The figures of the Types or Details tab.
    Stats,
}

/// Runs `work` on the thread pool, which ends the whole process when a job
/// panics: here a panic is an answer.
pub(crate) fn spawn_work(tx: Sender<Msg>, ctx: egui::Context, what: Work, work: impl FnOnce() -> Option<Msg> + Send + 'static) {
    rayon::spawn(move || {
        if let Some(m) = crash::caught(work).unwrap_or_else(|why| Some(Msg::Broke(what, why))) {
            let _ = tx.send(m);
            ctx.request_repaint();
        }
    });
}

/// Deferred UI actions, applied after drawing.
pub enum Act {
    Select(usize, u32, bool),
    /// Ctrl-click: add or remove a node from the multi-selection.
    MultiToggle(usize, u32),
    /// Shift-click: select the rows between the anchor and this node.
    MultiRange(usize, u32),
    /// Ctrl/Shift-click on insight rows, after its Select: the marked nodes and the Shift anchor.
    Mark(usize, Vec<u32>, u32),
    Zoom(usize, u32, Option<Rect>),
    ZoomOut,
    Back,
    Forward,
    Toggle(usize, u32),
    /// Open or close the folded row of a folder.
    ToggleFold(usize, u32),
    SetVolume(usize),
    Rescan(usize),
    /// Scan only these places of a volume again (by path).
    RescanItems(usize, Vec<String>),
    Cancel(usize),
    CancelRescan(usize),
    ScanWsl(String),
    Clean(CleanPlan),
    /// Asks before running an insight's command: (title, command, the places it
    /// works on, scanned again once it ran, the id and safety level of the insight).
    RunCmd(String, Cmd, Vec<String>, Option<(String, Safety)>),
    Copy(String),
    Explorer(String),
    Open(String),
    Terminal(String),
    WslShell(String, String),
    Properties(String),
    /// Paths to leave out of insights: one item, or every marked one.
    Exclude(Vec<String>),
    Delete(usize, Vec<u32>, bool),
    ScanFolder,
    ScanPath(String),
    /// A place a start of Strata sent here (Explorer's menu, the command line).
    ScanSent(String),
    CloseVolume(usize),
    RestartAdmin,
    /// Leave search mode, keeping the selection (Enter on a result).
    EndSearch,
    /// Expand a folder and the folders below it, nearest levels first, up to a cap.
    ExpandWithin(usize, u32),
    /// Collapse a folder and everything below it; on the root, collapse all.
    CollapseWithin(usize, u32),
    /// Write an inventory report of a folder, a volume or the system.
    Report(crate::report::ReportScope),
}

#[derive(Default)]
pub struct Opts {
    pub demo: bool,
    pub scan_paths: Vec<String>,
    pub no_autoscan: bool,
    /// The listening side of the single instance, when this process is it.
    pub instance: Option<crate::instance::Instance>,
    /// The flags this process was started with, for a restart as administrator.
    pub flags: Vec<String>,
}

pub struct StrataApp {
    pub(crate) settings: Settings,
    pub(crate) pal: Pal,
    pub(crate) dark: bool,
    pub(crate) vols: Vec<Volume>,
    pub(crate) cur: usize,
    pub(crate) tx: Sender<Msg>,
    rx: Receiver<Msg>,
    pub(crate) tm: TreemapState,
    pub(crate) search: SearchState,
    pub(crate) tab: SideTab,
    pub(crate) plan: Option<CleanPlan>,
    pub(crate) toasts: Vec<Toast>,
    pub(crate) elevated: bool,
    pub(crate) distros: Vec<WslDistro>,
    /// The WSL distro list has arrived (it says which disks are looked inside on their own).
    pub(crate) distros_known: bool,
    pub(crate) docker: Option<DockerDf>,
    /// Installed Steam games from the library manifests.
    pub(crate) games: Vec<insights::Game>,
    pub(crate) show_settings: bool,
    pub(crate) open_cards: FxHashSet<String>,
    /// Items listed per insight card, by card id (8 until "Show next"/"Show all").
    pub(crate) card_shown: FxHashMap<String, usize>,
    pub(crate) filter: Option<Safety>,
    pub(crate) hover_node: Option<(usize, u32)>,
    pub(crate) acts: Vec<Act>,
    pub(crate) ctx: egui::Context,
    pub(crate) fonts: theme::FontReport,
    pub(crate) demo: bool,
    pub(crate) ram: u64,
    pub(crate) search_cancel: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) item_sel: FxHashMap<(usize, u64, u32, u64), bool>,
    pub(crate) types_cache: Option<((usize, u64, u32), Vec<(strata_core::kind::Kind, u64, u64)>, Vec<(String, u64, u64)>)>,
    /// Freed-if-deleted size and age buckets of the node shown in Details.
    pub(crate) details_cache: Option<((usize, u64, u32), Option<u64>, [u64; 7])>,
    /// Stats jobs in flight, so each is requested once.
    pub(crate) types_pending: Option<(usize, u64, u32)>,
    pub(crate) details_pending: Option<(usize, u64, u32)>,
    pub(crate) user_sid: Option<String>,
    /// Scan state per WSL distro (independent of the Windows volume scans).
    pub(crate) wsl_state: FxHashMap<String, ScanState>,
    /// Latest scanned interior of each distro, ready to graft.
    pub(crate) wsl_trees: FxHashMap<String, Arc<Tree>>,
    /// Sidebar shown/hidden by the user this session (overrides auto-hide).
    pub(crate) side_forced: Option<bool>,
    /// Insight card to scroll into view on the next frame ("Show card").
    pub(crate) scroll_card: Option<String>,
    pub(crate) show_keys: bool,
    pub(crate) addr: AddrEdit,
    pub(crate) window_fixed: bool,
    /// Volumes waiting to be scanned after the current one.
    pub(crate) scan_queue: Vec<usize>,
    pub(crate) hwnd: Option<isize>,
    pub(crate) last_theme_check: f64,
    /// Insight items in the sidebar scope, for the latest key asked for.
    pub(crate) scope_cache: Option<Arc<ScopeCache>>,
    /// Cleanup history and its dialog.
    pub(crate) cleanlog: crate::cleanlog::History,
    /// Clean mode picked per insight item (see `insights::Item::mode`), keyed like `item_sel`; absent means 0, the item's own.
    pub(crate) item_mode: FxHashMap<(usize, u64, u32, u64), usize>,
    /// The last history snapshot that could not be saved.
    pub(crate) snapshot_error: Arc<parking_lot::Mutex<Option<crate::cleanlog::SnapshotError>>>,
    /// A report is being written (one at a time).
    pub(crate) report_busy: bool,
    /// Number of the latest rescan started (see `Volume::rescan`).
    pub(crate) rescan_seq: u64,
    /// Places a cleanup's commands work on, offered for a rescan in the status
    /// bar once its dialog is closed: (volume, path).
    pub(crate) rescan_offer: Vec<(usize, String)>,
    /// Runs whose commands still run in their windows (see `follow`).
    pub(crate) follows: Vec<crate::follow::Follow>,
    /// Places their commands are through with, waiting for their volume to be
    /// free: scanned again by themselves.
    pub(crate) measures: Vec<(usize, crate::follow::Measure)>,
    /// Starts hand the places they were asked to scan to this instance through it.
    pub(crate) instance: Option<crate::instance::Instance>,
    flags: Vec<String>,
    /// Explorer's menu entry as the registry has it, read while Settings are open.
    pub(crate) shell_menu: Option<strata_core::launch::MenuState>,
    /// Folder tabs waiting for the scan of their drive, to be taken from its
    /// tree: (folder, drive).
    pub(crate) on_drive: Vec<(usize, usize)>,
    /// A frame was drawn.
    drawn: bool,
    /// Crash reports of earlier runs, until the user answers.
    pub(crate) crash_offer: Option<crash::Offer>,
}

/// Scans that start by themselves run this many at a time; several folders
/// sent from Explorer at once would otherwise all walk the disk together.
const SCANS_AT_ONCE: usize = 3;

/// Limits of "Expand all within", so a click on a drive root stays quick.
const EXPAND_MAX_DIRS: usize = 5_000;
const EXPAND_MAX_ROWS: usize = 100_000;

/// Normalized rect of `n` in a layout: its tile, or where it is inside a
/// folder tile or among the small items.
pub(crate) fn node_uv(l: &crate::treemap::Layout, t: &Tree, n: u32) -> Option<Rect> {
    let (r, _) = l.locate(t, n)?;
    let (w, h) = (l.w as f32, l.h as f32);
    Some(Rect::from_min_max(pos2(r.x0 / w, r.y0 / h), pos2(r.x1 / w, r.y1 / h)))
}

pub fn now_min() -> u32 {
    fmt::now_minutes()
}

impl StrataApp {
    pub fn new(cc: &eframe::CreationContext<'_>, opts: Opts) -> Self {
        let ctx = cc.egui_ctx.clone();
        let settings = Settings::load();
        let fonts = theme::install_fonts(&ctx);
        let dark = match settings.theme {
            ThemeChoice::Dark => true,
            ThemeChoice::Light => false,
            ThemeChoice::System => platform::prefers_dark().unwrap_or(true),
        };
        let pal = Pal::new(dark, theme::system_accent());
        theme::apply_style(&ctx, &pal);
        ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
        let (tx, rx) = unbounded();
        let mut hwnd = None;
        #[cfg(windows)]
        {
            use raw_window_handle::HasWindowHandle;
            if let Ok(h) = cc.window_handle() {
                if let raw_window_handle::RawWindowHandle::Win32(w) = h.as_raw() {
                    hwnd = Some(w.hwnd.get());
                }
            }
        }
        let mut app = StrataApp {
            settings,
            pal,
            dark,
            vols: Vec::new(),
            cur: 0,
            tx,
            rx,
            tm: TreemapState::default(),
            search: SearchState::default(),
            tab: SideTab::Insights,
            plan: None,
            toasts: Vec::new(),
            elevated: platform::is_elevated(),
            distros: Vec::new(),
            distros_known: false,
            docker: None,
            games: Vec::new(),
            show_settings: false,
            open_cards: FxHashSet::default(),
            card_shown: FxHashMap::default(),
            filter: None,
            hover_node: None,
            acts: Vec::new(),
            ctx: ctx.clone(),
            fonts,
            demo: opts.demo,
            ram: platform::ram_bytes(),
            search_cancel: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            item_sel: FxHashMap::default(),
            types_cache: None,
            details_cache: None,
            types_pending: None,
            details_pending: None,
            user_sid: platform::user_sid(),
            wsl_state: FxHashMap::default(),
            wsl_trees: FxHashMap::default(),
            side_forced: None,
            scroll_card: None,
            show_keys: false,
            addr: AddrEdit::default(),
            window_fixed: false,
            scan_queue: Vec::new(),
            hwnd,
            last_theme_check: 0.0,
            scope_cache: None,
            cleanlog: crate::cleanlog::History::new(opts.demo),
            item_mode: FxHashMap::default(),
            snapshot_error: Default::default(),
            report_busy: false,
            rescan_seq: 0,
            rescan_offer: Vec::new(),
            follows: Vec::new(),
            measures: Vec::new(),
            instance: opts.instance,
            flags: opts.flags,
            shell_menu: None,
            on_drive: Vec::new(),
            drawn: false,
            crash_offer: None,
        };
        if let Some(i) = &app.instance {
            i.attach(&ctx);
        }
        if let Some(h) = app.hwnd {
            platform::set_dark_titlebar(h, dark);
        }
        if app.elevated {
            platform::enable_backup_privilege();
        }
        if opts.demo {
            app.load_demo();
        } else {
            for d in platform::drives() {
                let title = if d.label.is_empty() {
                    match d.kind {
                        DriveKind::Fixed => "Local Disk".to_string(),
                        DriveKind::Removable => "Removable".to_string(),
                        DriveKind::Network => "Network".to_string(),
                        DriveKind::Other => "Drive".to_string(),
                    }
                } else {
                    d.label.clone()
                };
                let name = d.name();
                let root = d.root.clone();
                app.vols.push(Volume::new(name, title, Some(d), VolKind::Drive, root));
            }
            // system drive first
            let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
            if let Some(i) = app.vols.iter().position(|v| v.name.eq_ignore_ascii_case(&sys)) {
                app.cur = i;
            }
            // a drive named on the command line is its tab, a folder gets one
            let mut asked: Vec<usize> = Vec::new();
            for p in &opts.scan_paths {
                if let Some(i) = app.open_tab(p) {
                    asked.retain(|&a| a != i);
                    asked.push(i);
                    app.cur = i;
                }
            }
            // the drive on screen first; other fixed drives one after another,
            // so they don't compete with it for the disk and the CPU
            // what is named on the command line is all that gets scanned
            let autoscan = app.settings.scan_on_start && !opts.no_autoscan && opts.scan_paths.is_empty();
            let first = app.cur;
            if autoscan || asked.contains(&first) {
                app.start_scan(first);
            }
            for i in 0..app.vols.len() {
                if i == first {
                    continue;
                }
                let fixed = app.vols[i].drive.as_ref().map(|d| d.kind == DriveKind::Fixed).unwrap_or(true);
                if (autoscan && fixed) || asked.contains(&i) {
                    app.scan_queue.push(i);
                }
            }
            let tx = app.tx.clone();
            let c2 = ctx.clone();
            std::thread::spawn(move || {
                let d = platform::wsl_distros();
                // only where WSL is in use: without a distro wsl.exe may offer to install one
                if !d.is_empty() {
                    std::thread::spawn(platform::ask_wsl_version);
                }
                let _ = tx.send(Msg::Distros(d));
                c2.request_repaint();
                let df = platform::docker_df();
                let _ = tx.send(Msg::Docker(df));
                let games = platform::steam_games();
                if !games.is_empty() {
                    let _ = tx.send(Msg::Games(games));
                }
                c2.request_repaint();
            });
        }
        app
    }

    fn load_demo(&mut self) {
        let (tree, env) = strata_core::demo::build(42);
        let mut v = Volume::new("C:".into(), "Demo PC".into(), None, VolKind::Demo, "C:\\".into());
        v.env = env.clone();
        self.distros = env.wsl.clone();
        self.docker = env.docker.clone();
        // a consistent "three days ago": every folder on the way to a change was smaller by it
        // (for the WSL disk the file itself, so the disk and its folder grew together)
        let snap_now = history::take(&tree, "demo", 0, 32 << 20);
        let mut old = snap_now.clone();
        old.ts = fmt::now_secs() - 3 * 86400;
        const GB: u64 = 1 << 30;
        let changes: [(&str, u64); 5] = [
            ("c:\\users\\sam\\.cache\\huggingface\\hub", 16 * GB),
            ("c:\\users\\sam\\appdata\\local\\packages\\canonicalgrouplimited.ubuntu24.04lts_79rhkp1fndgsc\\localstate\\ext4.vhdx", 9 * GB),
            ("c:\\users\\sam\\code\\trace2sdk\\target", 5 * GB),
            ("c:\\users\\sam\\appdata\\local\\temp", 3 * GB),
            ("c:\\users\\sam\\downloads", 2 * GB),
        ];
        for (p, a, _) in old.dirs.iter_mut() {
            let lp = p.to_ascii_lowercase();
            for (c, d) in changes {
                let lpt = lp.trim_end_matches('\\');
                if c == lpt || (c.starts_with(lpt) && c.as_bytes().get(lpt.len()) == Some(&b'\\')) {
                    *a = a.saturating_sub(d);
                }
            }
        }
        old.used = old.used.saturating_sub(changes.iter().map(|c| c.1).sum());
        old.drive_used = old.drive_used.map(|u| u.saturating_sub(changes.iter().map(|c| c.1).sum()));
        let mut g = history::diff(&tree, &old, 32 << 20, 512 << 20);
        g.series = (0..12).map(|i| (fmt::now_secs() - (11 - i) * 86400 * 3, tree.used() - (35u64 << 30) + (i as u64 * 35 / 11) * (1 << 30))).collect();
        v.growth = Some(g);
        v.baseline = Some(Arc::new(old));
        v.last_scan_ms = 1240;
        let mut t = tree;
        t.info.scan_ms = 1240;
        t.info.records = 1_683_220;
        t.info.bytes_read = 1_683_220 * 1024;
        t.info.method = strata_core::tree::ScanMethod::Mft;
        self.vols.push(v);
        self.install_tree(0, t, false);
    }

    /// F5: the whole volume scanned again, its WSL distros looked inside again.
    pub(crate) fn rescan_volume(&mut self, i: usize) {
        if self.demo {
            self.rescan_demo(i);
        } else {
            self.vols[i].rescan_wsl = true;
            self.start_scan(i);
        }
    }

    /// F5 on the demo: the same machine scanned again, with its WSL disk
    /// looked inside a moment later, as on a real PC.
    fn rescan_demo(&mut self, i: usize) {
        if self.vols[i].scan.busy() {
            return;
        }
        self.vols[i].scan = ScanState::Scanning { prog: Arc::new(Progress::default()), started: Instant::now() };
        let distro = self.vols[i].wsl.first().map(|s| s.distro.name.clone());
        if let Some(d) = &distro {
            self.wsl_state.insert(d.clone(), ScanState::Scanning { prog: Arc::new(Progress::default()), started: Instant::now() });
            self.sync_slots();
        }
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let mut inside = None;
            let r = crash::scan("scan of the demo".into(), || {
                let (mut t, inner) = strata_core::demo::scan_parts(42);
                t.info.scan_ms = 1240;
                t.info.records = 1_683_220;
                t.info.bytes_read = 1_683_220 * 1024;
                t.info.method = strata_core::tree::ScanMethod::Mft;
                inside = Some(inner);
                Ok(t)
            });
            let inner = r.as_ref().err().cloned().map_or_else(|| inside.ok_or_else(String::new), Err);
            let _ = tx.send(Msg::Scanned(i, r));
            ctx.request_repaint();
            std::thread::sleep(std::time::Duration::from_millis(1500));
            if let Some(d) = distro {
                let _ = tx.send(Msg::WslScanned(d, inner));
                ctx.request_repaint();
            }
        });
    }

    pub(crate) fn vol(&self) -> Option<&Volume> {
        self.vols.get(self.cur)
    }

    pub(crate) fn tree(&self) -> Option<Arc<Tree>> {
        self.vols.get(self.cur).and_then(|v| v.tree.clone())
    }

    // ------------------------------------------------------------------
    // Jobs

    /// Scans volume `i`. A folder on a drive scanned already is taken from
    /// the drive's tree; when the drive can be read from its MFT (NTFS, with
    /// administrator rights) the drive is scanned and the folder taken from
    /// it, which is faster than walking the folder.
    pub(crate) fn start_scan(&mut self, i: usize) {
        if self.vols[i].scan.busy() || self.vols[i].kind == VolKind::Demo {
            return;
        }
        if let Some(d) = self.drive_of(i) {
            // a rescan of the folder (F5) wants it as it is now
            if self.vols[d].tree.is_some() && self.vols[i].tree.is_none() {
                self.take_from_drive(i, d, false);
                return;
            }
            if self.reads_mft(d) {
                self.wait_for_drive(i, d);
                return;
            }
        }
        self.spawn_scan(i);
    }

    /// The drive tab that holds folder tab `i`.
    fn drive_of(&self, i: usize) -> Option<usize> {
        let v = &self.vols[i];
        if v.kind != VolKind::Folder {
            return None;
        }
        let path = v.root_path.as_str();
        self.vols.iter().position(|d| {
            let root = d.root_path.trim_end_matches(['\\', '/']);
            d.kind == VolKind::Drive
                && d.drive.is_some()
                && !root.is_empty()
                && path.get(..root.len()).is_some_and(|h| h.eq_ignore_ascii_case(root))
                && path[root.len()..].starts_with(['\\', '/'])
        })
    }

    /// Whether a scan of drive tab `d` reads its MFT (see `platform::scan_drive`).
    fn reads_mft(&self, d: usize) -> bool {
        cfg!(windows) && self.elevated && self.vols[d].drive.as_ref().is_some_and(|dr| dr.fs.eq_ignore_ascii_case("NTFS") && dr.kind != DriveKind::Network)
    }

    /// Folder tab `i` waits for a scan of drive tab `d`, started now unless
    /// one runs, and shows its progress.
    fn wait_for_drive(&mut self, i: usize, d: usize) {
        self.scan_queue.retain(|&q| q != i);
        if !self.vols[d].scan.busy() {
            self.spawn_scan(d);
        }
        let ScanState::Scanning { prog, .. } = &self.vols[d].scan else {
            self.spawn_scan(i);
            return;
        };
        self.vols[i].scan = ScanState::Scanning { prog: prog.clone(), started: Instant::now() };
        self.on_drive.retain(|w| w.0 != i);
        self.on_drive.push((i, d));
    }

    /// Folder tab `i` no longer waits for its drive. False if it did not.
    fn stop_waiting(&mut self, i: usize) -> bool {
        let before = self.on_drive.len();
        self.on_drive.retain(|w| w.0 != i);
        if self.on_drive.len() == before {
            return false;
        }
        self.vols[i].scan = if self.vols[i].tree.is_some() { ScanState::Done } else { ScanState::Idle };
        true
    }

    /// Folder tab `i` gets its part of drive tab `d`'s tree. `fresh`: the
    /// drive was scanned for it; a folder the tree does not have is then
    /// walked, otherwise the drive is scanned again when that is fast.
    fn take_from_drive(&mut self, i: usize, d: usize, fresh: bool) {
        let Some(t) = self.vols[d].tree.clone() else {
            return self.spawn_scan(i);
        };
        let path = self.vols[i].root_path.clone();
        let Some(n) = t.resolve(&path).filter(|&n| t.is_dir(n) && n != t.root) else {
            self.vols[i].scan = ScanState::Idle;
            return if !fresh && self.reads_mft(d) { self.wait_for_drive(i, d) } else { self.spawn_scan(i) };
        };
        self.scan_queue.retain(|&q| q != i);
        // waiting for the drive counts in the time the scan took
        let started = match &self.vols[i].scan {
            ScanState::Scanning { started, .. } => *started,
            _ => Instant::now(),
        };
        self.vols[i].scan = ScanState::Scanning { prog: Arc::new(Progress::default()), started };
        let name = self.vols[i].name.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::Builder::new()
            .name(format!("scan-{i}"))
            .spawn(move || {
                let r = crash::scan(format!("part of a drive's scan: {path}"), || {
                    let info = strata_core::tree::TreeInfo {
                        label: name.clone(),
                        root_path: path,
                        fs: t.info.fs.clone(),
                        method: t.info.method,
                        scanned_at: t.info.scanned_at,
                        linux: t.info.linux,
                        // the counts are the drive's, the reason it was walked is the folder's too
                        diag: strata_core::diag::ScanDiag { fallback: t.info.diag.fallback.clone(), ..Default::default() },
                        ..Default::default()
                    };
                    let mut sub = t.subtree(n, &name, info);
                    sub.info.scan_ms = started.elapsed().as_millis() as u64;
                    Ok(sub)
                });
                let _ = tx.send(Msg::Scanned(i, r));
                ctx.request_repaint();
            })
            .ok();
    }

    /// Scans volume `i` itself: a drive as `platform::scan_drive` does, a folder walked.
    fn spawn_scan(&mut self, i: usize) {
        if self.vols[i].scan.busy() || self.vols[i].kind == VolKind::Demo {
            return;
        }
        self.scan_queue.retain(|&q| q != i);
        let prog = Arc::new(Progress::default());
        self.vols[i].scan = ScanState::Scanning { prog: prog.clone(), started: Instant::now() };
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let drive = self.vols[i].drive.clone();
        let path = self.vols[i].root_path.clone();
        let elevated = self.elevated;
        let image = (self.vols[i].kind == VolKind::Image).then(|| self.distros.clone());
        std::thread::Builder::new()
            .name(format!("scan-{i}"))
            .spawn(move || {
                let r = crash::scan(format!("scan of {path}"), || match (drive, image) {
                    (Some(d), _) => platform::scan_drive(&d, elevated, &prog),
                    (None, Some(distros)) => platform::scan_image(&path, &distros, &prog),
                    (None, None) => platform::scan_folder(&path, &prog),
                });
                let _ = tx.send(Msg::Scanned(i, r));
                ctx.request_repaint();
            })
            .ok();
    }

    /// Scans inside a distro. Independent of the Windows scans: it starts as
    /// soon as the distros are known, and the result is grafted into whichever
    /// volume holds the distro's disk.
    pub(crate) fn start_wsl_scan(&mut self, distro: String) {
        if self.wsl_state.get(&distro).is_some_and(|s| s.busy()) {
            return;
        }
        let prog = Arc::new(Progress::default());
        self.wsl_state.insert(distro.clone(), ScanState::Scanning { prog: prog.clone(), started: Instant::now() });
        self.sync_slots();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        if self.demo {
            // the demo's disk as a scan inside it returns it, a moment later
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(1500));
                let _ = tx.send(Msg::WslScanned(distro, Ok(strata_core::demo::wsl_interior(42))));
                ctx.request_repaint();
            });
            return;
        }
        std::thread::Builder::new()
            .name(format!("wsl-{distro}"))
            .spawn(move || {
                // the unused part of the disk file is added when grafting, against the file size in the tree
                let r =
                    crash::scan(format!("scan inside WSL {distro}"), || platform::wsl_scan(&distro, &prog).map(|(b, info)| strata_core::wsl::wrap_for_graft(b, &info, 0, &distro)));
                let _ = tx.send(Msg::WslScanned(distro, r));
                ctx.request_repaint();
            })
            .ok();
    }

    /// Copies the per-distro scan state into the volumes' slots.
    fn sync_slots(&mut self) {
        for v in self.vols.iter_mut() {
            let tree = v.tree.clone();
            for slot in v.wsl.iter_mut() {
                let grafted = tree.as_ref().zip(slot.container).is_some_and(|(t, c)| t.grafts.iter().any(|g| g.container == c));
                slot.state = match self.wsl_state.get(&slot.distro.name) {
                    Some(st @ (ScanState::Scanning { .. } | ScanState::Failed(_))) => st.clone(),
                    _ if grafted => ScanState::Done,
                    _ => ScanState::Idle,
                };
            }
        }
    }

    /// Distros whose disks live on volume `i`, with grafts queued for the
    /// interiors already scanned.
    fn attach_distros(&mut self, i: usize) {
        let Some(tree) = self.vols[i].tree.clone() else {
            return;
        };
        // an image tab is the inside of one disk already
        if self.vols[i].kind == VolKind::Image {
            return;
        }
        let mut slots = Vec::new();
        for d in &self.distros {
            if d.vhdx.is_empty() {
                continue;
            }
            if let Some(n) = tree.resolve(&d.vhdx) {
                slots.push(WslSlot { distro: d.clone(), container: Some(n), state: ScanState::Idle });
            }
        }
        for s in &slots {
            let grafted = s.container.is_some_and(|c| tree.grafts.iter().any(|g| g.container == c));
            if let (false, Some(inner)) = (grafted, self.wsl_trees.get(&s.distro.name)) {
                self.vols[i].queue.push_back(Mutation::Graft { distro: s.distro.name.clone(), vhdx: s.distro.vhdx.clone(), inner: inner.clone() });
            }
        }
        self.vols[i].wsl = slots;
        self.sync_slots();
        self.pump(i);
    }

    /// Distros worth looking inside automatically: running WSL 2 distros
    /// (or all of them when the setting allows starting stopped ones).
    fn auto_wsl(&self) -> Vec<String> {
        if !self.settings.wsl_auto || self.demo {
            return Vec::new();
        }
        self.distros
            .iter()
            .filter(|d| d.version == 2 && !d.vhdx.is_empty() && (d.running || self.settings.wsl_start_stopped) && !is_internal_distro(&d.name))
            .map(|d| d.name.clone())
            .collect()
    }

    /// Applies queued tree changes for volume `vi` on a worker thread, so a
    /// 2M-node clone and graft never stalls a frame.
    pub(crate) fn pump(&mut self, vi: usize) {
        let v = &mut self.vols[vi];
        if v.mutating || v.queue.is_empty() {
            return;
        }
        let Some(tree) = v.tree.clone() else {
            v.queue.clear();
            return;
        };
        let batch: Vec<Mutation> = v.queue.drain(..).collect();
        v.mutating = true;
        let gen = v.gen;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::Builder::new()
            .name(format!("mutate-{vi}"))
            .spawn(move || {
                let work = move || {
                    let _job = crash::job(format!("tree update: {}", batch.iter().map(Mutation::label).collect::<Vec<_>>().join(", ")));
                    let mut t = Arc::try_unwrap(tree).unwrap_or_else(|a| (*a).clone());
                    let (regrafted, cleaned, spliced) = apply_batch(&mut t, batch, gen);
                    (t, regrafted, cleaned, spliced)
                };
                // a batch that fails leaves the shown tree as it is and frees the queue
                let msg = match crash::caught(work) {
                    Ok((t, regrafted, cleaned, spliced)) => Msg::Mutated(vi, gen, t, regrafted, cleaned, spliced),
                    Err(_) => Msg::Mutated(vi, u64::MAX, Tree::default(), true, false, Vec::new()),
                };
                let _ = tx.send(msg);
                ctx.request_repaint();
            })
            .ok();
    }

    pub(crate) fn run_analysis(&mut self, i: usize) {
        let Some(tree) = self.vols[i].tree.clone() else {
            return;
        };
        // one analysis in flight per volume; later requests coalesce
        if self.vols[i].analyzing {
            self.vols[i].analysis_dirty = true;
            return;
        }
        let env = self.analysis_env(i);
        self.vols[i].analyzing = true;
        self.vols[i].analysis_error = None;
        let gen = self.vols[i].gen;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let dupes = self.vols[i].dupes.clone();
        let image = self.vols[i].kind == VolKind::Image;
        let of = self.vols[i].root_path.clone();
        spawn_work(tx, ctx, Work::Analysis(i, gen), move || {
            let _job = crash::job(format!("analysis of {of}"));
            crash::test_point("analysis");
            let mut a = insights::analyze(&tree, &env);
            // duplicates are found after the first analysis; their cards join the next ones
            if let Some(d) = &dupes {
                strata_core::dupes::add_cards(&tree, d, &env, &mut a);
            }
            // nothing inside a disk image can be cleaned from here
            if image {
                insights::inform_only(&mut a);
            }
            Some(Msg::Analyzed(i, gen, a))
        });
    }

    /// What the insights of volume `i` are computed with: this machine (or the
    /// demo's) and the user's settings.
    pub(crate) fn analysis_env(&self, i: usize) -> Env {
        let mut env = if self.vols[i].kind == VolKind::Demo { self.vols[i].env.clone() } else { Env::default() };
        if self.vols[i].kind == VolKind::Image {
            // another machine's disk: this PC's user, distros, Docker and games say nothing about it
            env.now = now_min();
            env.large_file = 1 << 30;
        } else if self.vols[i].kind != VolKind::Demo {
            env.now = now_min();
            env.ram_bytes = self.ram;
            env.wsl = self.distros.clone();
            env.docker = self.docker.clone();
            env.games = self.games.clone();
            env.user = platform::user_name();
            env.user_sid = self.user_sid.clone();
            env.windows = platform::running_windows();
            env.large_file = 1 << 30;
        }
        env.min_bytes = self.settings.min_insight_mb << 20;
        env.wsl_cards = self.settings.wsl_cards;
        env.excluded = self.settings.excluded.iter().map(|s| s.to_ascii_lowercase()).collect();
        env
    }

    /// Whether volume `i` is idle with a tree whose duplicates were not looked for yet.
    fn dupes_due(&self, i: usize) -> bool {
        let v = &self.vols[i];
        // files inside a disk image cannot be read to compare them
        v.kind != VolKind::Image
            && v.dupes_gen != v.gen
            && !v.dupes_running
            && !v.wsl.iter().any(|s| s.state.busy())
            && !v.scan.busy()
            && !v.mutating
            && v.queue.is_empty()
            && !v.analysis_dirty
    }

    pub(crate) fn start_dupes(&mut self, i: usize) {
        let Some(tree) = self.vols[i].tree.clone() else {
            return;
        };
        let gen = self.vols[i].gen;
        let started = Instant::now();
        self.vols[i].dupes_running = true;
        self.vols[i].dupes_started = Some(started);
        self.vols[i].dupes_stopped = None;
        // a newer tree makes this run pointless; it stops reading when told
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.vols[i].dupes_cancel = cancel.clone();
        let demo = self.demo;
        let of = self.vols[i].root_path.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::Builder::new()
            .name("dupes".into())
            .spawn(move || {
                use strata_core::dupes;
                let found = crash::caught(|| {
                    let _job = crash::job(format!("duplicate search in {of}"));
                    crash::test_point("duplicates");
                    let mut stats = strata_core::dupstats::Stats::default();
                    let groups = dupes::size_groups_counted(&tree, 32 << 20, 6000, &mut stats);
                    let folders = dupes::folder_groups_counted(&tree, 32 << 20, 100_000, &mut stats);
                    let (files, dirs) = if demo {
                        // (nothing is read: every file counts as compared)
                        stats.sampled(&tree, &groups, &dupes::folder_files(&tree, &groups, &folders), |_| true);
                        (dupes::by_name_and_size(&tree, &groups), dupes::folders_by_name(&tree, &folders))
                    } else {
                        crate::cleanup::find_duplicates(&tree, &groups, &folders, crate::cleanup::READ_BUDGET, &cancel, &mut stats)
                    };
                    let mut idx = dupes::index(&tree, &files, &dirs);
                    stats.found(&idx);
                    stats.ms = started.elapsed().as_millis() as u64;
                    stats.stopped = cancel.load(Ordering::Relaxed);
                    idx.stats = stats;
                    idx
                });
                let _ = tx.send(found.map_or_else(|why| Msg::Broke(Work::Dupes(i, gen), why), |d| Msg::Dupes(i, gen, d)));
                ctx.request_repaint();
            })
            .ok();
    }

    fn install_tree(&mut self, i: usize, tree: Tree, from_scan: bool) {
        crash::learn_users(&tree);
        let scope = self.side_scope(i);
        if let Some(old) = self.vols[i].tree.clone() {
            self.keep_search_pick(i, &old);
        }
        let v = &mut self.vols[i];
        v.last_scan_ms = tree.info.scan_ms;
        // the size and free space read with the scan, for the tab
        if let (Some(d), Some(s)) = (v.drive.as_mut(), tree.info.check.as_ref().and_then(|c| c.after.or(c.before))) {
            (d.total, d.free) = (s.total, s.free);
        }
        match v.tree.take() {
            // keep the view where it was: by path, and inside WSL once the interiors are back
            Some(old) => {
                crate::carry::carry(&old, &tree, &mut v.view, v.gen, false, true);
                // the insights stay up, dimmed, until the new tree's arrive
                if let Some(a) = v.analysis.take() {
                    v.stale = Some(Stale { analysis: a, tree: old, gen: v.gen, seq: v.analysis_seq, scope });
                }
            }
            None => {
                v.view.location = tree.root;
                v.view.selected = None;
                v.view.anchor = None;
                v.view.multi.clear();
                v.view.expanded.clear();
                v.view.folds_open.clear();
                v.view.expanded.insert(tree.root);
                // an image with several volumes: each is a folder at the root, opened to show what it holds
                if v.kind == VolKind::Image && tree.info.fs.is_empty() {
                    v.view.expanded.extend(tree.children(tree.root).iter().copied().filter(|&c| tree.node(c).child_count > 0));
                }
                v.view.back.clear();
                v.view.fwd.clear();
                v.view.hold = None;
                v.view.top = None;
                v.view.keep_top = None;
                v.view.restore = None;
            }
        }
        let tree = Arc::new(tree);
        v.view.expand_gen += 1;
        v.gen += 1;
        v.tree = Some(tree.clone());
        v.scan = ScanState::Done;
        v.analysis = None;
        v.analysis_error = None;
        v.cleanup = Arc::new(FxHashMap::default());
        v.dupes = None;
        v.dupes_gen = 0;
        // changes queued for the previous tree no longer apply, and a full scan covers a rescan
        v.queue.clear();
        if let Some(r) = v.rescan.take() {
            r.prog.cancel.store(true, Ordering::Relaxed);
            // (what the commands of a cleanup freed is measured all the same)
            if let Some(m) = r.measure {
                self.measure(i, m);
            }
        }
        let v = &mut self.vols[i];
        v.dupes_cancel.store(true, Ordering::Relaxed);
        self.forget_ids(i);
        let v = &mut self.vols[i];
        let rescan_wsl = std::mem::take(&mut v.rescan_wsl);
        // WSL distros hosted on this volume; interiors scanned already are grafted right away
        self.attach_distros(i);
        if rescan_wsl {
            let names: Vec<String> = self.vols[i].wsl.iter().map(|s| s.distro.name.clone()).filter(|n| self.auto_wsl().contains(n)).collect();
            for n in names {
                self.start_wsl_scan(n);
            }
        }
        if self.vols[i].queue.is_empty() && !self.vols[i].mutating {
            self.run_analysis(i);
        }
        if from_scan {
            // a full scan shows what the commands did
            self.rescan_offer.retain(|p| p.0 != i);
            // snapshot once the WSL interiors are in, so their growth is attributed inside them
            let waiting = self.vols[i].mutating || self.vols[i].wsl.iter().any(|s| s.state.busy()) || self.awaits_distros();
            if waiting {
                self.vols[i].history_pending = true;
            } else {
                self.save_history(i);
            }
        }
        self.settle(i);
    }

    /// Forgets what the view still waits to put back once no more tree changes are coming.
    pub(crate) fn settle(&mut self, i: usize) {
        if !self.vols[i].awaits_changes() {
            self.vols[i].view.restore = None;
        }
    }

    /// Per-item sidebar state of volume `i` onto a new analysis (see `carry::carry_keys`).
    fn carry_items(&mut self, i: usize, from: Option<&Tree>, to: Option<(&Tree, &Analysis)>, settle: bool) {
        crate::carry::carry_keys(&mut self.item_sel, i, from, to, settle);
        crate::carry::carry_keys(&mut self.item_mode, i, from, to, settle);
    }

    /// Remembers the search result picked, by path, before volume `i`'s tree
    /// (`old`) is replaced and the search runs again.
    fn keep_search_pick(&mut self, i: usize, old: &Tree) {
        let sel = self.search.selected;
        match &mut self.search.keep {
            // still waiting for one from an earlier change
            Some(k) if k.2 == sel => k.2 = 0,
            keep => {
                *keep = self.search.results.get(sel).and_then(|&(vi, n)| {
                    let t = if vi == i { old } else { self.vols[vi].tree.as_deref()? };
                    ((n as usize) < t.nodes.len()).then(|| (vi, t.path(n), 0))
                });
            }
        }
    }

    /// Distros may still be looked inside on their own, but which is not known yet: a snapshot
    /// taken now would leave them out, and the next comparison could not compare them.
    fn awaits_distros(&self) -> bool {
        !self.distros_known && self.settings.wsl_auto && !self.demo
    }

    fn maybe_save_history(&mut self, i: usize) {
        let v = &self.vols[i];
        if v.history_pending && !v.mutating && v.queue.is_empty() && !v.wsl.iter().any(|s| s.state.busy()) && !self.awaits_distros() {
            self.vols[i].history_pending = false;
            self.save_history(i);
        }
    }

    /// Search hits and treemap state that hold node ids of volume `i`'s
    /// previous tree; the search runs again on the new one.
    fn forget_ids(&mut self, i: usize) {
        self.search.results.retain(|r| r.0 != i);
        self.search.per_vol.retain(|r| r.0 != i);
        self.search.selected = 0;
        if i == self.cur && self.search.hl.is_some() {
            self.search.hl = None;
            self.search.hl_gen += 1;
        }
        if !self.search.text.trim().is_empty() {
            self.request_search();
        }
        if self.tm.pending_zoom_out.is_some_and(|(v, _)| v == i) {
            self.tm.pending_zoom_out = None;
        }
        self.tm.hover = None;
    }

    /// Compares the current tree with the growth card's snapshot again (after a cleanup or a graft).
    fn refresh_growth(&mut self, i: usize) {
        let (Some(tree), Some(base)) = (self.vols[i].tree.clone(), self.vols[i].baseline.clone()) else {
            return;
        };
        let series = self.vols[i].growth.as_ref().map(|g| g.series.clone()).unwrap_or_default();
        self.vols[i].growth_seq += 1;
        let seq = self.vols[i].growth_seq;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let mut g = history::diff(&tree, &base, 32 << 20, 256 << 20);
            g.series = series;
            if let Some(last) = g.series.last_mut() {
                last.1 = tree.used();
            }
            let _ = tx.send(Msg::Growth(i, Some(g), None, seq));
            ctx.request_repaint();
        });
    }

    fn history_key(&self, i: usize) -> Option<String> {
        let v = &self.vols[i];
        match (&v.kind, &v.drive) {
            (VolKind::Drive, Some(d)) => Some(format!("{}-{:08x}", d.letter, d.serial & 0xFFFF_FFFF)),
            (VolKind::Folder, _) => Some(format!("folder-{:016x}", xxh(&v.root_path.to_ascii_lowercase()))),
            (VolKind::Image, _) => Some(format!("image-{:016x}", xxh(&v.root_path.to_ascii_lowercase()))),
            _ => None,
        }
    }

    fn save_history(&mut self, i: usize) {
        // the demo keeps no history; its growth is compared with its own snapshot again
        if self.vols[i].kind == VolKind::Demo {
            self.refresh_growth(i);
            return;
        }
        let Some(key) = self.history_key(i) else {
            return;
        };
        let Some(tree) = self.vols[i].tree.clone() else {
            return;
        };
        // an empty or failed scan would make the next comparison meaningless
        if tree.node(tree.root).files == 0 {
            return;
        }
        let keep = self.settings.keep_history;
        let (volume, error) = (self.vols[i].name.clone(), self.snapshot_error.clone());
        self.vols[i].growth_seq += 1;
        let seq = self.vols[i].growth_seq;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let base = platform::data_dir().join("history");
            let now = fmt::now_secs();
            let old = history::baseline(&base, &key, now, 6 * 3600).map(Arc::new);
            let growth = old.as_ref().map(|old| {
                let mut g = history::diff(&tree, old, 32 << 20, 256 << 20);
                g.series = history::series(&base, &key);
                g.series.push((now, tree.used()));
                g
            });
            let snap = history::take(&tree, &key, now, 32 << 20);
            if let Err(e) = history::save(&base, &snap, keep) {
                *error.lock() = Some(crate::cleanlog::SnapshotError { at: now, volume, cause: (&e).into() });
            }
            let _ = tx.send(Msg::Growth(i, growth, old, seq));
            ctx.request_repaint();
        });
    }

    pub(crate) fn request_search(&mut self) {
        self.search.gen += 1;
        self.search.dirty = true;
        self.search.last_change = self.ctx.input(|i| i.time);
    }

    fn run_search(&mut self) {
        let q = Query::parse(&self.search.text);
        self.search.errors = q.errors.clone();
        if q.is_empty() {
            self.search.results.clear();
            self.search.per_vol.clear();
            self.search.hl = None;
            self.search.hl_gen += 1;
            self.search.running = false;
            return;
        }
        let gen = self.search.gen;
        self.search_cancel.store(gen, Ordering::Relaxed);
        let trees: Vec<(usize, Arc<Tree>)> = self.vols.iter().enumerate().filter_map(|(i, v)| v.tree.clone().map(|t| (i, t))).collect();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let cancel = self.search_cancel.clone();
        let now = if self.demo { strata_core::demo::NOW } else { now_min() };
        self.search.running = true;
        spawn_work(tx, ctx, Work::Search(gen), move || {
            let mut out = Vec::new();
            for (i, t) in trees {
                if cancel.load(Ordering::Relaxed) != gen {
                    return None;
                }
                out.push((i, query::search(&t, &q, now, 5000, &cancel, gen)));
            }
            Some(Msg::Search(gen, out))
        });
    }

    // ------------------------------------------------------------------
    // Messages

    pub(crate) fn process_msgs(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Scanned(i, r) => {
                    // next queued volume (one that was closed meanwhile is not scanned)
                    while !self.scan_queue.is_empty() {
                        let next = self.scan_queue.remove(0);
                        if self.vols[next].tree.is_none() && !self.vols[next].hidden {
                            self.start_scan(next);
                            break;
                        }
                    }
                    let ok = r.is_ok();
                    let cancelled = r.as_ref().err().is_some_and(|e| e == "cancelled");
                    match r {
                        Ok(t) => {
                            let ms = t.info.scan_ms;
                            let n = t.info.records;
                            self.install_tree(i, t, true);
                            if i == self.cur {
                                self.toast(format!("Scanned {} in {} · {} entries", self.vols[i].name, fmt::duration_ms(ms), fmt::count(n)), true);
                            }
                        }
                        Err(e) if e == "cancelled" => {
                            self.vols[i].scan = if self.vols[i].tree.is_some() { ScanState::Done } else { ScanState::Idle };
                            self.toast(format!("Scan of {} cancelled", self.vols[i].name), false);
                            self.settle(i);
                        }
                        Err(e) => {
                            self.vols[i].scan = ScanState::Failed(e);
                            self.settle(i);
                        }
                    }
                    // folders waiting for this drive: taken from its tree, walked if it failed
                    let waiting: Vec<usize> = self.on_drive.iter().filter(|w| w.1 == i).map(|w| w.0).collect();
                    self.on_drive.retain(|w| w.1 != i);
                    for f in waiting {
                        if self.vols[f].hidden {
                            continue;
                        }
                        if ok {
                            self.take_from_drive(f, i, true);
                        } else if cancelled {
                            self.vols[f].scan = if self.vols[f].tree.is_some() { ScanState::Done } else { ScanState::Idle };
                            self.settle(f);
                        } else {
                            self.vols[f].scan = ScanState::Idle;
                            self.spawn_scan(f);
                        }
                    }
                }
                Msg::WslScanned(distro, r) => match r {
                    Ok(inner) => {
                        let files = inner.node(inner.root).files;
                        let ms = inner.info.scan_ms;
                        let inner = Arc::new(inner);
                        self.wsl_trees.insert(distro.clone(), inner.clone());
                        self.wsl_state.insert(distro.clone(), ScanState::Done);
                        for i in 0..self.vols.len() {
                            let slot = self.vols[i].wsl.iter().find(|s| s.distro.name == distro).map(|s| s.distro.vhdx.clone());
                            if let Some(vhdx) = slot {
                                self.vols[i].queue.push_back(Mutation::Graft { distro: distro.clone(), vhdx, inner: inner.clone() });
                                self.pump(i);
                            }
                        }
                        self.sync_slots();
                        self.toast(format!("Looked inside WSL {distro} · {} in {}", fmt::count_of(files as u64, "file", "files"), fmt::duration_ms(ms)), true);
                    }
                    Err(e) => {
                        self.wsl_state.insert(distro.clone(), if e == "cancelled" { ScanState::Idle } else { ScanState::Failed(e.clone()) });
                        self.sync_slots();
                        for i in 0..self.vols.len() {
                            self.maybe_save_history(i);
                            self.settle(i);
                        }
                        self.toast(format!("WSL {distro}: {e}"), false);
                    }
                },
                Msg::Mutated(i, gen, t, regrafted, cleaned, spliced) => {
                    self.vols[i].mutating = false;
                    if gen == u64::MAX {
                        self.toast(format!("Could not update the tree of {}; F5 scans it again", self.vols[i].name), false);
                    }
                    let applied = self.vols[i].gen == gen && self.vols[i].tree.is_some();
                    if applied {
                        crash::learn_users(&t);
                        let scope = self.side_scope(i);
                        if let Some(old) = self.vols[i].tree.clone() {
                            self.keep_search_pick(i, &old);
                        }
                        let v = &mut self.vols[i];
                        if regrafted {
                            // the disk files may have other ids now
                            for s in v.wsl.iter_mut() {
                                s.container = t.resolve(&s.distro.vhdx);
                            }
                        }
                        let grafted = regrafted || v.tree.as_ref().is_some_and(|o| o.grafts.len() != t.grafts.len());
                        if let Some(old) = v.tree.take() {
                            // grafts append and cleaning only marks nodes; a re-graft can reuse ids
                            let stable = !regrafted
                                && t.nodes.len() >= old.nodes.len()
                                && old.grafts.iter().all(|g| t.grafts.iter().any(|h| h.container == g.container && h.first_node == g.first_node));
                            // a cleanup is no selection change: the sidebar keeps the scope it held,
                            // and a selection deleted stays empty
                            crate::carry::carry(&old, &t, &mut v.view, v.gen, stable, !cleaned);
                            if !stable {
                                if let Some(a) = v.analysis.take() {
                                    v.stale = Some(Stale { analysis: a, tree: old, gen: v.gen, seq: v.analysis_seq, scope });
                                }
                                v.cleanup = Arc::new(FxHashMap::default());
                                v.dupes = None;
                            }
                        }
                        v.tree = Some(Arc::new(t));
                        v.gen += 1;
                        v.view.expand_gen += 1;
                        self.sync_slots();
                        self.forget_ids(i);
                        // a cleanup, a rescan, or a WSL disk looked inside after the snapshot was saved, compares
                        // differently; a rescan writes no snapshot
                        if cleaned || !spliced.is_empty() || (grafted && !self.vols[i].history_pending) {
                            self.refresh_growth(i);
                        }
                        if !spliced.is_empty() {
                            let docker = self.vols[i].rescan_docker.take();
                            let (text, good) = crate::rescan::rescan_summary(&spliced, docker.as_ref());
                            // (what a cleanup's commands freed was told as measured around them)
                            if !std::mem::take(&mut self.vols[i].rescan_told) || !good {
                                self.toast_for(text, good, 9.0);
                            }
                        }
                    }
                    let v = &self.vols[i];
                    if v.queue.is_empty() && v.tree.is_some() {
                        // a stale batch still owes the current tree its analysis
                        if applied || (v.analysis.is_none() && !v.analyzing) {
                            self.run_analysis(i);
                        }
                        self.maybe_save_history(i);
                    }
                    self.pump(i);
                    self.settle(i);
                }
                Msg::Analyzed(i, gen, a) => {
                    let start_dupes = self.vols[i].gen == gen && self.dupes_due(i);
                    let rerun = std::mem::take(&mut self.vols[i].analysis_dirty);
                    let v = &mut self.vols[i];
                    v.analyzing = false;
                    if v.gen == gen {
                        let mut map: FxHashMap<u32, Safety> = FxHashMap::default();
                        for ins in &a.insights {
                            if ins.category == insights::Category::LargeFiles {
                                continue;
                            }
                            for it in &ins.items {
                                if it.clean == Clean::None {
                                    continue;
                                }
                                // a duplicate marks every copy cleaning removes by default
                                if it.copies.is_empty() {
                                    map.entry(it.node).or_insert(ins.safety);
                                }
                                for c in it.copies.iter().filter(|c| !c.keep) {
                                    map.entry(c.node).or_insert(ins.safety);
                                }
                            }
                        }
                        v.cleanup = Arc::new(map);
                        let a = Arc::new(a);
                        v.analysis = Some(a.clone());
                        v.analysis_gen = gen;
                        v.analysis_seq += 1;
                        // ticks made on the insights of an earlier tree follow their items by path
                        let from = v.stale.take().map(|s| s.tree);
                        let (t, settle) = (v.tree.clone(), !v.awaits_changes());
                        if let Some(t) = t {
                            self.carry_items(i, from.as_deref(), Some((&t, &a)), settle);
                        }
                    }
                    if start_dupes {
                        self.start_dupes(i);
                    }
                    if rerun {
                        self.run_analysis(i);
                    }
                }
                Msg::Broke(what, why) => self.work_broke(what, why),
                Msg::Picked(p) => self.scan_path(p, true),
                // only the latest walk asked for: an older one finishing late would show another folder
                Msg::TypeStats(key, kinds, exts) => {
                    if self.types_pending == Some(key) {
                        self.types_pending = None;
                        self.types_cache = Some((key, kinds, exts));
                    }
                }
                Msg::DetailStats(key, excl, ages) => {
                    if self.details_pending == Some(key) {
                        self.details_pending = None;
                        self.details_cache = Some((key, excl, ages));
                    }
                }
                Msg::Dupes(i, gen, idx) => {
                    let v = &mut self.vols[i];
                    v.dupes_running = false;
                    v.dupes_stopped = idx.stats.stopped.then_some(idx.stats.ms);
                    if v.gen == gen {
                        v.dupes = Some(Arc::new(idx));
                        v.dupes_gen = gen;
                        self.run_analysis(i);
                    } else if !v.analyzing && self.dupes_due(i) {
                        // the tree changed while this ran (a cleanup right after the scan) and its
                        // analysis is done already: nothing else would look again
                        self.start_dupes(i);
                    }
                }
                Msg::Treemap(key, r) => {
                    self.tm.pending = None;
                    let opts = egui::TextureOptions::LINEAR;
                    let tex = self.ctx.load_texture("treemap", r.image, opts);
                    // keep the previous picture for instant back / zoom out, or
                    // going back to the colours, filter, levels or size just left
                    if let (Some(ok), Some(otex), Some(ol)) = (self.tm.key, self.tm.tex.take(), self.tm.layout.take()) {
                        if ok != key && (ok.vol != key.vol || ok.gen == key.gen) {
                            self.tm.keep((ok, otex, ol), &key);
                        }
                    }
                    self.tm.forget_older(key.vol, key.gen);
                    if let Some((pvi, old)) = self.tm.pending_zoom_out {
                        if let Some(t) = self.vols.get(pvi).and_then(|v| v.tree.clone()).filter(|_| key.vol == pvi) {
                            if key.root != old && t.is_ancestor(key.root, old) {
                                self.tm.pending_zoom_out = None;
                                if let Some(uv) = node_uv(&r.layout, &t, old) {
                                    let now = self.ctx.input(|i| i.time);
                                    let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                                    self.tm.anim = Some(Anim { start: now, dur: 0.24, from_uv: uv, to_uv: full, tex: tex.clone() });
                                }
                            }
                        }
                    }
                    self.tm.tex = Some(tex);
                    self.tm.layout = Some(Arc::new(r.layout));
                    self.tm.dom = Some((key.vol, key.gen, r.dom));
                    if let Some((day, d)) = r.dom_age {
                        self.tm.dom_age = Some((key.vol, key.gen, day, d));
                    }
                    if let Some(k) = r.kinds {
                        self.tm.kinds = Some((key.vol, key.gen, k));
                    }
                    if let Some(x) = r.totals {
                        self.tm.totals = Some((key.vol, key.gen, key.root, x));
                    }
                    self.tm.key = Some(key);
                    self.tm.hover = None;
                }
                Msg::Search(gen, res) => {
                    if gen != self.search.gen {
                        continue;
                    }
                    self.search.running = false;
                    let mut all: Vec<(usize, u32, u64)> = Vec::new();
                    let mut set = FxHashSet::default();
                    for (vi, r) in &res {
                        if let Some(t) = &self.vols[*vi].tree {
                            for &h in &r.hits {
                                if *vi == self.cur {
                                    set.insert(h);
                                }
                            }
                            for &h in if self.search.nested { &r.hits } else { &r.top } {
                                all.push((*vi, h, t.node(h).alloc));
                            }
                        }
                    }
                    all.sort_by(|a, b| b.2.cmp(&a.2));
                    self.search.results = all.into_iter().map(|(v, n, _)| (v, n)).collect();
                    self.search.per_vol = res;
                    // the result picked before the tree changed, unless another was picked meanwhile
                    let keep = self.search.keep.take().filter(|k| k.2 == self.search.selected);
                    let found = keep.as_ref().and_then(|(vi, p, _)| {
                        let n = self.vols.get(*vi)?.tree.as_ref()?.resolve(p)?;
                        self.search.results.iter().position(|r| *r == (*vi, n))
                    });
                    self.search.selected = found.unwrap_or(0);
                    // inside a WSL disk that is not back yet: the next run tries again
                    if found.is_none() {
                        self.search.keep = keep.filter(|k| self.vols[k.0].awaits_changes());
                    }
                    self.search.hl = Some(Arc::new(set));
                    self.search.hl_gen += 1;
                }
                Msg::Cleaned(rep) => self.finish_clean(rep),
                Msg::Window(run, no, seen) => self.window_news(&run, no, seen),
                Msg::Distros(d) => {
                    self.distros = d;
                    self.distros_known = true;
                    // look inside the distros right away, in parallel with the Windows scans
                    for n in self.auto_wsl() {
                        self.start_wsl_scan(n);
                    }
                    for i in 0..self.vols.len() {
                        if self.vols[i].tree.is_some() {
                            self.attach_distros(i);
                            if self.vols[i].queue.is_empty() && !self.vols[i].mutating {
                                self.run_analysis(i);
                            }
                            self.maybe_save_history(i);
                        }
                    }
                }
                Msg::Docker(df) => {
                    self.docker = df;
                    if self.docker.is_some() {
                        for i in 0..self.vols.len() {
                            if self.vols[i].tree.is_some() {
                                self.run_analysis(i);
                            }
                        }
                    }
                }
                Msg::Games(g) => {
                    self.games = g;
                    for i in 0..self.vols.len() {
                        if self.vols[i].tree.is_some() {
                            self.run_analysis(i);
                        }
                    }
                }
                Msg::Growth(i, g, base, seq) => {
                    if let Some(v) = self.vols.get_mut(i) {
                        if v.growth_seq == seq {
                            v.growth = g;
                            if base.is_some() {
                                v.baseline = base;
                            }
                        } else if base.is_some() {
                            // a snapshot saved while the tree changed (a graft, a cleanup): its baseline
                            // and line still hold, compared with the tree shown now
                            v.baseline = base;
                            // with its line; a card shown until then stays
                            match (v.growth.as_mut(), g) {
                                (Some(shown), Some(g)) => shown.series = g.series,
                                (None, g) => v.growth = g,
                                _ => {}
                            }
                            self.refresh_growth(i);
                        }
                    }
                }
                Msg::Report(title, r) => self.report_done(title, r),
                Msg::Rescanned(i, id, parts, errors, drive, df) => self.rescanned(i, id, parts, errors, drive, df),
            }
        }
    }

    /// Work broke off with an internal error: what waits for it stops
    /// waiting, and it is not started again by itself, to break off again.
    fn work_broke(&mut self, what: Work, why: String) {
        let name = match what {
            Work::Analysis(i, gen) => {
                let v = &mut self.vols[i];
                v.analyzing = false;
                let rerun = std::mem::take(&mut v.analysis_dirty);
                if v.gen == gen {
                    v.analysis_error = Some(why);
                    // ticks made on the earlier insights wait for the next ones
                    if let Some(s) = v.stale.take() {
                        self.carry_items(i, Some(&s.tree), None, false);
                    }
                }
                if rerun {
                    self.run_analysis(i);
                }
                format!("The insights of {}", self.vols[i].name)
            }
            Work::Dupes(i, gen) => {
                let v = &mut self.vols[i];
                v.dupes_running = false;
                // what an earlier search found is not this one's result, for a report
                v.dupes_stopped = Some(v.dupes_started.map_or(0, |s| s.elapsed().as_millis() as u64));
                if v.gen == gen {
                    v.dupes_gen = gen;
                } else if !v.analyzing && self.dupes_due(i) {
                    self.start_dupes(i);
                }
                format!("The duplicate search in {}", self.vols[i].name)
            }
            Work::Treemap(key) => {
                self.tm.pending = None;
                self.tm.broke = Some(key);
                "The treemap".to_string()
            }
            Work::Search(gen) => {
                if gen != self.search.gen {
                    return;
                }
                self.search.running = false;
                self.search.results.clear();
                self.search.per_vol.clear();
                self.search.hl = None;
                self.search.hl_gen += 1;
                "The search".to_string()
            }
            Work::Stats => "Counting this folder".to_string(),
        };
        self.toast(format!("{name} broke off with an internal error"), false);
    }

    /// The insights panel hides on narrow windows unless asked for (Ctrl+B).
    pub(crate) fn side_visible(&self, ctx: &egui::Context) -> bool {
        match self.side_forced {
            Some(v) => v,
            None => !self.settings.sidebar_hidden && ctx.content_rect().width() >= 1000.0,
        }
    }

    /// Keeps the window inside the monitor's work area on first show and
    /// remembers its size, position and maximized state.
    fn track_window(&mut self, ctx: &egui::Context) {
        let (outer, inner, monitor, maximized) = ctx.input(|i| (i.viewport().outer_rect, i.viewport().inner_rect, i.viewport().monitor_size, i.viewport().maximized));
        if !self.window_fixed {
            if let (Some(o), Some(m)) = (outer, monitor) {
                self.window_fixed = true;
                if self.settings.maximized {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
                } else if o.width() > m.x * 0.95 || o.height() > m.y * 0.92 {
                    let w = (m.x * 0.9).max(760.0);
                    let h = (m.y * 0.86).max(560.0);
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(w, h)));
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos2((m.x - w) / 2.0, ((m.y - h) / 2.0 - 10.0).max(0.0))));
                }
            }
            return;
        }
        if let Some(m) = maximized {
            self.settings.maximized = m;
            if !m {
                if let (Some(o), Some(inn)) = (outer, inner) {
                    self.settings.window = Some([o.min.x, o.min.y, inn.width(), inn.height()]);
                }
            }
        }
    }

    pub(crate) fn toggle_side(&mut self) {
        let now = self.side_visible(&self.ctx.clone());
        self.side_forced = Some(!now);
        self.settings.sidebar_hidden = now;
    }

    pub(crate) fn toast(&mut self, text: String, good: bool) {
        // problems stay up longer than confirmations
        self.toast_for(text, good, if good { 4.5 } else { 9.0 });
    }

    /// A toast that stays up `secs` seconds.
    pub(crate) fn toast_for(&mut self, text: String, good: bool, secs: f64) {
        let t = self.ctx.input(|i| i.time);
        self.toasts.push(Toast { text, until: t + secs, good, spin: false });
    }

    /// A toast with a spinner that stays until the work removes it
    /// (`toasts.retain(|t| !t.spin)`).
    pub(crate) fn toast_busy(&mut self, text: String) {
        self.toasts.push(Toast { text, until: f64::INFINITY, good: true, spin: true });
    }

    // ------------------------------------------------------------------
    // Actions

    /// After a collapse: a selection now hidden moves onto the row hiding it.
    fn unhide_selection(&mut self, vi: usize) {
        if let Some(t) = self.vols[vi].tree.clone() {
            // the sidebar scope follows it (checked at the end of apply_acts)
            crate::view_center::unhide_selection(&t, &mut self.vols[vi].view);
        }
    }

    /// Why `act` is not done: it would open, delete or clean something inside
    /// the disk image a tab shows, which is no file on this PC.
    fn image_refusal(&self, act: &Act) -> Option<String> {
        let image = |vi: usize| self.vols.get(vi).is_some_and(|v| v.kind == VolKind::Image);
        let what = match act {
            Act::Explorer(p) | Act::Open(p) | Act::Terminal(p) | Act::Properties(p) if self.inside_image(p) => "opened",
            Act::Delete(vi, ..) if image(*vi) => "deleted",
            Act::Clean(plan) if plan.entries.iter().any(|e| image(e.vol)) => "cleaned",
            Act::RunCmd(..) if image(self.cur) => "cleaned",
            _ => return None,
        };
        Some(format!("This is a look inside a disk image: nothing in it can be {what} from here"))
    }

    pub(crate) fn apply_acts(&mut self) {
        let acts = std::mem::take(&mut self.acts);
        for a in acts {
            if let Some(why) = self.image_refusal(&a) {
                self.toast(why, false);
                continue;
            }
            match a {
                Act::MultiToggle(vi, n) => {
                    // free space and other virtual rows can't be picked
                    if self.vols[vi].tree.as_ref().is_some_and(|t| t.node(n).flags & flags::VIRTUAL != 0) {
                        continue;
                    }
                    let v = &mut self.vols[vi].view;
                    v.addr_loc = false;
                    if v.multi.is_empty() {
                        if let Some(s) = v.selected {
                            v.multi.insert(s);
                        }
                    }
                    if !v.multi.remove(&n) {
                        v.multi.insert(n);
                    }
                    v.selected = Some(n);
                    v.anchor = Some(n);
                }
                Act::MultiRange(vi, n) => {
                    let v = &mut self.vols[vi].view;
                    let a = v.anchor.or(v.selected).unwrap_or(n);
                    let ia = v.row_of(a);
                    let ib = v.row_of(n);
                    if let (Some(ia), Some(ib), Some(t)) = (ia, ib, self.vols[vi].tree.clone()) {
                        let (lo, hi) = if ia <= ib { (ia, ib) } else { (ib, ia) };
                        let v = &mut self.vols[vi].view;
                        v.multi = v.rows[lo..=hi].iter().filter(|r| !r.fold).map(|r| r.n).filter(|&x| t.node(x).flags & flags::VIRTUAL == 0).collect();
                    }
                    let v = &mut self.vols[vi].view;
                    v.selected = Some(n);
                    v.addr_loc = false;
                }
                Act::Mark(vi, nodes, anchor) => {
                    let Some(t) = self.vols[vi].tree.clone() else { continue };
                    let v = &mut self.vols[vi].view;
                    v.multi = nodes.into_iter().filter(|&x| (x as usize) < t.nodes.len() && t.node(x).flags & flags::VIRTUAL == 0).collect();
                    v.anchor = Some(anchor);
                }
                Act::Select(vi, n, reveal) => {
                    // an id from another tree (another volume, a stale menu) must not index this one
                    if self.vols[vi].tree.as_ref().is_some_and(|t| n as usize >= t.nodes.len()) {
                        continue;
                    }
                    if vi != self.cur {
                        self.cur = vi;
                    }
                    if let Some(t) = self.vols[vi].tree.clone() {
                        let v = &mut self.vols[vi].view;
                        v.selected = Some(n);
                        v.addr_loc = false;
                        v.multi.clear();
                        v.anchor = Some(n);
                        if reveal {
                            // rows are rebuilt only when a folder actually opened
                            let opened = crate::fold::open_to(&t, &mut v.folds_open, crate::fold::Fold::of(&self.settings), n);
                            if t.ancestors(n).fold(opened, |grew, x| v.expanded.insert(x) | grew) {
                                v.expand_gen += 1;
                            }
                            v.scroll_to = Some(n);
                            // keep the selection visible in the treemap
                            if !t.is_ancestor(v.location, n) {
                                v.location = t.root;
                            }
                        }
                    }
                    self.tab = if self.tab == SideTab::Types { SideTab::Types } else { self.tab };
                }
                Act::Zoom(vi, n, from) => {
                    if let Some(t) = self.vols[vi].tree.clone().filter(|t| (n as usize) < t.nodes.len()) {
                        // from a search result's menu on another volume: go there
                        self.cur = vi;
                        let n = if t.is_dir(n) || t.node(n).child_count > 0 { n } else { t.parent(n).unwrap_or(t.root) };
                        let v = &mut self.vols[vi].view;
                        if v.location != n {
                            let old = v.location;
                            v.back.push(old);
                            v.fwd.clear();
                            v.location = n;
                            v.addr_loc = true;
                            // show the new location in the tree too
                            let opened = crate::fold::open_to(&t, &mut v.folds_open, crate::fold::Fold::of(&self.settings), n);
                            if t.ancestors(n).fold(v.expanded.insert(n) | opened, |grew, a| v.expanded.insert(a) | grew) {
                                v.expand_gen += 1;
                            }
                            v.scroll_to = Some(n);
                            match from {
                                Some(r) => self.start_zoom_in_anim(r),
                                None => self.nav_anim(vi, &t, old, n),
                            }
                        }
                    }
                }
                Act::ZoomOut => {
                    if let Some(t) = self.tree() {
                        let vi = self.cur;
                        let v = &mut self.vols[vi].view;
                        if let Some(p) = t.parent(v.location) {
                            let old = v.location;
                            v.back.push(old);
                            v.fwd.clear();
                            v.location = p;
                            v.addr_loc = true;
                            self.nav_anim(vi, &t, old, p);
                        }
                    }
                }
                Act::Back | Act::Forward => {
                    let vi = self.cur;
                    let back = matches!(a, Act::Back);
                    let v = &mut self.vols[vi].view;
                    let next = if back { v.back.pop() } else { v.fwd.pop() };
                    if let Some(b) = next {
                        let cur = v.location;
                        if back {
                            v.fwd.push(cur);
                        } else {
                            v.back.push(cur);
                        }
                        v.location = b;
                        v.addr_loc = true;
                        if let Some(t) = self.vols[vi].tree.clone() {
                            self.nav_anim(vi, &t, cur, b);
                        }
                    }
                }
                Act::Toggle(vi, n) => {
                    let v = &mut self.vols[vi].view;
                    v.expand_gen += 1;
                    if !v.expanded.remove(&n) {
                        v.expanded.insert(n);
                    } else {
                        self.unhide_selection(vi);
                    }
                }
                Act::ToggleFold(vi, n) => {
                    let v = &mut self.vols[vi].view;
                    v.expand_gen += 1;
                    if !v.folds_open.remove(&n) {
                        v.folds_open.insert(n);
                    } else {
                        self.unhide_selection(vi);
                    }
                }
                Act::ExpandWithin(vi, n) => {
                    if let Some(t) = self.vols[vi].tree.clone().filter(|t| (n as usize) < t.nodes.len()) {
                        let (dirs, skipped, stopped) = crate::view_center::expand_within(&t, n, EXPAND_MAX_DIRS, EXPAND_MAX_ROWS);
                        let v = &mut self.vols[vi].view;
                        let before = v.expanded.len();
                        v.expanded.extend(t.ancestors(n));
                        v.expanded.extend(dirs.iter().copied());
                        if v.expanded.len() != before {
                            v.expand_gen += 1;
                        }
                        v.scroll_to = Some(n);
                        let opened = fmt::count_of(dirs.len() as u64, "folder", "folders");
                        if stopped {
                            self.toast(format!("Expanded the nearest {opened}; the rest stay collapsed"), false);
                        } else if skipped > 0 {
                            let more = fmt::count_of(skipped as u64, "more folder stays", "more folders stay");
                            self.toast(format!("Expanded {opened}; {more} collapsed to keep the list under {} rows", fmt::count(EXPAND_MAX_ROWS as u64)), false);
                        }
                    }
                }
                Act::CollapseWithin(vi, n) => {
                    if let Some(t) = self.vols[vi].tree.clone().filter(|t| (n as usize) < t.nodes.len()) {
                        let v = &mut self.vols[vi].view;
                        if crate::view_center::collapse_within(&t, v, n) {
                            v.expand_gen += 1;
                        }
                        if let Some(r) = v.restore.as_mut() {
                            r.forget_expanded();
                        }
                        self.unhide_selection(vi);
                        // "Collapse all" keeps the selection in view, "within" the folder
                        let v = &mut self.vols[vi].view;
                        v.scroll_to = Some(if n == t.root { v.selected.unwrap_or(n) } else { n });
                    }
                }
                Act::SetVolume(i) => {
                    self.cur = i;
                    self.scan_queue.retain(|&q| q != i);
                    if self.vols[i].tree.is_none() && !self.vols[i].scan.busy() {
                        self.start_scan(i);
                    }
                }
                Act::Rescan(i) => self.rescan_volume(i),
                Act::RescanItems(i, paths) => self.rescan_items(i, paths),
                Act::CancelRescan(i) => {
                    if let Some(m) = self.cancel_rescan(i) {
                        self.offer_measure(i, m);
                    }
                }
                Act::Cancel(i) => {
                    // a folder waiting for its drive lets the drive's scan go on
                    if self.stop_waiting(i) {
                        self.toast(format!("Scan of {} cancelled", self.vols[i].name), false);
                    } else if let ScanState::Scanning { prog, .. } = &self.vols[i].scan {
                        prog.cancel.store(true, Ordering::Relaxed);
                    }
                }
                Act::ScanWsl(d) => self.start_wsl_scan(d),
                Act::Clean(plan) => self.open_plan(plan),
                Act::RunCmd(title, c, places, insight) => {
                    let mut e = self.entry_for(self.cur, &Tree::default(), u32::MAX, 0, title.clone(), Clean::Command, Some(c.clone()), c.admin);
                    e.path = String::new();
                    if let Some((id, safety)) = insight {
                        e.group = title.clone();
                        e.origin = Origin { insight: id, safety: Some(safety), ..Default::default() };
                    }
                    let mut plan = CleanPlan::new(title, PlanKind::Command, vec![e], false);
                    plan.rescan = places.into_iter().filter_map(|p| Some((self.vol_holding(&p)?, p))).collect();
                    self.open_plan(plan);
                }
                Act::Copy(s) => {
                    self.ctx.copy_text(s);
                    self.toast("Copied to clipboard".into(), true);
                }
                Act::Explorer(_) | Act::Open(_) | Act::Terminal(_) | Act::WslShell(..) | Act::Properties(_) if self.demo => {
                    self.toast("Demo data: nothing on this PC to open".into(), false);
                }
                Act::Explorer(p) => platform::show_in_explorer(&p),
                Act::Open(p) => platform::open_path(&p),
                Act::Terminal(p) => platform::terminal_at(&p),
                Act::WslShell(d, p) => platform::wsl_shell(&d, &p),
                Act::Properties(p) => {
                    #[cfg(windows)]
                    platform::properties(&p);
                    #[cfg(not(windows))]
                    let _ = p;
                }
                Act::Exclude(paths) => {
                    if paths.is_empty() {
                        continue;
                    }
                    let before = self.settings.excluded.len();
                    for p in &paths {
                        if !self.settings.excluded.iter().any(|e| e.eq_ignore_ascii_case(p)) {
                            self.settings.excluded.push(p.clone());
                        }
                    }
                    if self.settings.excluded.len() > before {
                        self.settings.save();
                    }
                    for i in 0..self.vols.len() {
                        if self.vols[i].tree.is_some() {
                            self.run_analysis(i);
                        }
                    }
                    let msg = match paths.as_slice() {
                        [p] => format!("Excluded from insights: {p}"),
                        _ => format!("Excluded {} from insights; Settings lists them", fmt::count_of(paths.len() as u64, "item", "items")),
                    };
                    self.toast(msg, true);
                }
                Act::Delete(vi, nodes, permanent) => match self.plan_for_nodes(vi, &nodes, permanent) {
                    Ok(plan) => self.open_plan(plan),
                    Err(e) => self.toast(e, false),
                },
                Act::ScanFolder => self.pick_folder(),
                Act::ScanPath(p) => self.scan_path(p, true),
                Act::ScanSent(p) => self.scan_path(p, false),
                Act::CloseVolume(i) => {
                    if self.vols[i].kind != VolKind::Drive || self.vols.iter().filter(|v| !v.hidden).count() > 1 {
                        if self.stop_waiting(i) {
                            // the drive's scan goes on
                        } else if let ScanState::Scanning { prog, .. } = &self.vols[i].scan {
                            prog.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        // ticks wait by path for the folder to be opened again
                        if let Some(t) = self.vols[i].stale.take().map(|s| s.tree).or_else(|| self.vols[i].tree.clone()) {
                            self.carry_items(i, Some(&t), None, false);
                        }
                        self.rescan_offer.retain(|p| p.0 != i);
                        let v = &mut self.vols[i];
                        v.hidden = true;
                        v.dupes_cancel.store(true, Ordering::Relaxed);
                        // an answer that still comes finds no job and is dropped
                        if let Some(r) = v.rescan.take() {
                            r.prog.cancel.store(true, Ordering::Relaxed);
                        }
                        v.tree = None;
                        v.analysis = None;
                        v.view.restore = None;
                        v.dupes = None;
                        v.gen += 1;
                        v.scan = ScanState::Idle;
                        if self.cur == i {
                            self.cur = self.vols.iter().position(|v| !v.hidden).unwrap_or(0);
                        }
                    }
                }
                Act::RestartAdmin => {
                    if self.restart_elevated() {
                        self.settings.admin_declined = false;
                        self.settings.save();
                        self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    } else {
                        self.toast("Elevation was cancelled".into(), false);
                    }
                }
                Act::EndSearch => {
                    self.search.text.clear();
                    self.search.active = false;
                    self.request_search();
                }
                Act::Report(s) => self.start_report(s),
            }
        }
        // a selection or location change made outside the sidebar moves its scope
        // (checked once all acts ran: the sidebar's own select comes with its hold)
        for v in self.vols.iter_mut() {
            let target = v.view.selected.unwrap_or(v.view.location);
            v.view.hold = v.view.hold.and_then(|h| h.kept_for(target));
        }
    }

    fn pick_folder(&mut self) {
        #[cfg(windows)]
        {
            let tx = self.tx.clone();
            let ctx = self.ctx.clone();
            let owner = self.hwnd;
            std::thread::spawn(move || {
                if let Some(p) = crate::dialogs::pick_folder(owner) {
                    let _ = tx.send(Msg::Picked(p));
                    ctx.request_repaint();
                }
            });
        }
    }

    /// The tab of a drive, folder or disk image, opened if it has none: a
    /// drive's own tab for its root, a folder tab for a folder, an image tab
    /// for a VHDX or VMDK file. None (and a toast) for anything else.
    fn open_tab(&mut self, p: &str) -> Option<usize> {
        // "C:\\Data\\" and "C:\\Data" are one folder (one tab, one history)
        let p = normalize_folder(p);
        let at = std::path::Path::new(&p);
        let kind = if at.is_dir() {
            VolKind::Folder
        } else if at.is_file() && strata_core::image::is_image_name(&p) {
            VolKind::Image
        } else {
            self.toast(if at.is_file() { format!("Not a folder or a disk image (VHDX, VMDK): {p}") } else { format!("Not found: {p}") }, false);
            return None;
        };
        if let Some(i) = self.vols.iter().position(|v| v.root_path.trim_end_matches(['\\', '/']).eq_ignore_ascii_case(p.trim_end_matches(['\\', '/']))) {
            self.vols[i].hidden = false;
            return Some(i);
        }
        let label = p.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or(&p).to_string();
        // a folder tab is titled by its path, an image by its file: the name says what it is
        let title = if kind == VolKind::Image { label.clone() } else { p.clone() };
        self.vols.push(Volume::new(label, title, None, kind, p));
        Some(self.vols.len() - 1)
    }

    /// Whether `path` lies inside the image a tab shows: it names nothing on this PC.
    pub(crate) fn inside_image(&self, path: &str) -> bool {
        self.vols.iter().filter(|v| v.kind == VolKind::Image && !v.hidden).any(|v| {
            let root = v.root_path.as_str();
            path.len() > root.len() && path.get(..root.len()).is_some_and(|h| h.eq_ignore_ascii_case(root)) && path[root.len()..].starts_with(['\\', '/'])
        })
    }

    /// Shows the tab of a drive or folder and scans it. `now`: the user is
    /// here and picked it; otherwise it waits while enough other scans run.
    fn scan_path(&mut self, p: String, now: bool) {
        let Some(i) = self.open_tab(&p) else {
            return;
        };
        self.cur = i;
        if self.vols[i].scan.busy() {
            return;
        }
        let running = self.vols.iter().filter(|v| v.scan.busy()).count();
        if now || running < SCANS_AT_ONCE {
            self.start_scan(i);
        } else if self.vols[i].tree.is_none() && !self.scan_queue.contains(&i) {
            self.scan_queue.push(i);
        }
    }

    /// What starts of Strata handed to this instance: their places become
    /// tabs, and the window comes to the front.
    fn take_handed(&mut self, ctx: &egui::Context) {
        let Some(inst) = &self.instance else {
            return;
        };
        let reqs = inst.take();
        if reqs.is_empty() {
            return;
        }
        for it in reqs.iter().flat_map(|r| &r.items) {
            self.acts.push(Act::ScanSent(crate::instance::place(it)));
        }
        if ctx.input(|i| i.viewport().minimized) == Some(true) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    /// The arguments of a copy that takes over from this one: its flags, and
    /// the tabs that are scanned or being scanned, the one on screen last
    /// (the last named is the one shown).
    fn takeover_args(&self) -> Vec<String> {
        let own = ["--elevated", "--takeover", "--no-elevate"];
        let mut a: Vec<String> = self.flags.iter().filter(|f| !own.contains(&f.as_str()) && !f.starts_with("--for=")).cloned().collect();
        let open = |i: &usize| {
            let v = &self.vols[*i];
            !v.hidden && v.kind != VolKind::Demo && (v.tree.is_some() || v.scan.busy())
        };
        let cur = self.cur;
        // the copy has administrator rights, and with them none of this user's mapped drive letters
        let place = |i: usize| platform::share_path(&self.vols[i].root_path).unwrap_or_else(|| self.vols[i].root_path.clone());
        a.extend((0..self.vols.len()).filter(|i| *i != cur).chain([cur]).filter(open).map(place));
        a
    }

    /// Starts an elevated copy that takes this one's place. False if the
    /// user refused.
    fn restart_elevated(&mut self) -> bool {
        let args = self.takeover_args();
        match &mut self.instance {
            Some(inst) => inst.restart_elevated(&args),
            // on its own: the copy is on its own too, or becomes the instance
            None => platform::relaunch_elevated(&[args, vec!["--elevated".into()]].concat()).is_some(),
        }
    }

    pub(crate) fn plan_for_nodes(&self, vi: usize, nodes: &[u32], permanent: bool) -> Result<CleanPlan, String> {
        let t = self.vols[vi].tree.clone().ok_or_else(|| "nothing scanned yet".to_string())?;
        let picked: FxHashSet<u32> = nodes.iter().copied().collect();
        let mut entries = Vec::new();
        let mut refused = None;
        for &n in nodes {
            if let Some(why) = self.refuse_reason(&t, n) {
                refused = Some(why);
                continue;
            }
            if t.ancestors(n).any(|a| picked.contains(&a)) {
                continue;
            }
            let mut e = self.entry_for(vi, &t, n, t.exclusive_alloc(n), t.name(n).to_string(), Clean::Delete, None, false);
            e.danger = self.danger_of(&t, n);
            entries.push(e);
        }
        if entries.is_empty() {
            return Err(refused.unwrap_or_else(|| "nothing to delete".into()));
        }
        let title = if entries.len() == 1 { format!("Delete \u{201c}{}\u{201d}", entries[0].label) } else { format!("Delete {} items", entries.len()) };
        let mut plan = CleanPlan::new(title, PlanKind::Delete, entries, permanent);
        plan.compact = self.compact_opts(&plan.entries);
        Ok(plan)
    }

    /// Offers compaction for every WSL disk the plan deletes inside of
    /// (sparse disks give space back on their own after a trim).
    pub(crate) fn compact_opts(&self, entries: &[CleanEntry]) -> Vec<CompactOpt> {
        let mut v: Vec<CompactOpt> = Vec::new();
        for e in entries {
            let Some((d, _)) = &e.linux else { continue };
            if v.iter().any(|c| &c.distro == d) {
                continue;
            }
            if let Some(wd) = self.distros.iter().find(|x| &x.name == d) {
                if wd.sparse != Some(true) && !wd.vhdx.is_empty() {
                    v.push(CompactOpt { distro: d.clone(), vhdx: wd.vhdx.clone(), on: false });
                }
            }
        }
        v
    }

    /// Virtual disks Strata never deletes: registered WSL distros and Docker
    /// Desktop's data disk, with a name for each.
    pub(crate) fn protected_disks(&self) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = self.distros.iter().filter(|d| !d.vhdx.is_empty()).map(|d| (d.vhdx.clone(), format!("the disk of WSL distro {}", d.name))).collect();
        let local = if self.demo { "C:\\Users\\sam\\AppData\\Local".to_string() } else { std::env::var("LOCALAPPDATA").unwrap_or_default() };
        if !local.is_empty() {
            for p in ["Docker\\wsl\\disk\\docker_data.vhdx", "Docker\\wsl\\data\\ext4.vhdx"] {
                v.push((format!("{local}\\{p}"), "Docker Desktop's data disk".into()));
            }
        }
        v
    }

    /// Things Strata does not delete by hand, with what to do instead.
    pub(crate) fn refuse_reason(&self, t: &Tree, n: u32) -> Option<String> {
        let nd = t.node(n);
        let name = t.name(n);
        if n == t.root || nd.flags & (flags::VIRTUAL | flags::FS_ROOT) != 0 {
            return Some(format!("{} is not a file or folder", crate::view_center::display_name(t, n)));
        }
        let path = t.path(n);
        let low = path.to_ascii_lowercase();
        for (disk, what) in self.protected_disks() {
            if disk.eq_ignore_ascii_case(&path) {
                return Some(if what.starts_with("Docker") {
                    format!("{name} is {what}; clean it up from Docker Desktop (Troubleshoot → Clean / Purge data)")
                } else {
                    format!("{name} is {what}; remove the distro with wsl --unregister")
                });
            }
        }
        if nd.flags & flags::CONTAINER != 0 {
            return Some(format!("{name} is a WSL disk in use; remove the distro with wsl --unregister"));
        }
        let comps: Vec<&str> = low.split('\\').filter(|c| !c.is_empty()).collect();
        if comps.len() == 2 && comps[0].len() == 2 && comps[0].ends_with(':') {
            return match comps[1] {
                "hiberfil.sys" => Some(
                    "Windows keeps hiberfil.sys in use. Details → Clean this… shrinks it (powercfg /h /type reduced); powercfg /h off removes it and turns off hibernation and Fast Startup"
                        .into(),
                ),
                "pagefile.sys" | "swapfile.sys" => {
                    Some(format!("Windows keeps {name} in use. Change its size under Settings → System → About → Advanced system settings → Performance → Virtual memory"))
                }
                "system volume information" => Some("Windows keeps restore points there. Manage them under System Protection, or with vssadmin".into()),
                "$recycle.bin" => Some("Empty the Recycle Bin from its card in Insights".into()),
                _ => None,
            };
        }
        None
    }

    /// Why deleting `n` by hand would hurt: Windows and program folders,
    /// profile roots, Linux system directories, folders holding a WSL disk.
    /// Judged by the real path, so folder scans are covered too.
    pub(crate) fn danger_of(&self, t: &Tree, n: u32) -> Option<String> {
        let name = t.name(n).to_string();
        let path = t.path(n);
        let low = path.to_ascii_lowercase();
        // Linux paths: a grafted distro, a Linux tree, or a \\wsl.localhost folder scan
        let linux: Option<String> = if t.info.linux || t.graft_of(n).is_some() {
            Some(t.linux_path(n).unwrap_or_default())
        } else {
            ["\\\\wsl.localhost\\", "\\\\wsl$\\"].iter().find_map(|pre| {
                low.starts_with(pre).then(|| {
                    let inner = path[pre.len()..].split_once('\\').map(|x| x.1).unwrap_or("");
                    format!("/{}", inner.replace('\\', "/").trim_end_matches('/'))
                })
            })
        };
        if let Some(lp) = linux {
            const SYS: &[&str] = &[
                "/", "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/etc", "/boot", "/var", "/var/lib", "/home", "/root", "/opt", "/snap", "/srv", "/proc", "/sys", "/dev",
                "/run", "/mnt",
            ];
            if SYS.contains(&lp.as_str()) {
                return Some(format!("{lp} is part of the Linux system; deleting it breaks the distro"));
            }
            if lp.starts_with("/home/") && lp.matches('/').count() == 2 {
                return Some(format!("{lp} is a whole Linux home folder"));
            }
            if ["/usr/", "/etc/", "/var/lib/dpkg", "/var/lib/apt", "/boot/", "/lib/", "/bin/", "/sbin/"].iter().any(|p| lp.starts_with(p)) {
                return Some(format!("{lp} holds installed system files of the distro"));
            }
            return None;
        }
        let comps: Vec<&str> = low.split('\\').filter(|c| !c.is_empty()).collect();
        if comps.first().is_some_and(|c| c.len() == 2 && c.ends_with(':')) {
            let orig: Vec<&str> = path.split('\\').filter(|c| !c.is_empty()).collect();
            match comps.len() {
                1 => return Some(format!("{path} is a whole drive")),
                2 => {
                    if matches!(
                        comps[1],
                        "windows"
                            | "program files"
                            | "program files (x86)"
                            | "programdata"
                            | "users"
                            | "recovery"
                            | "system volume information"
                            | "boot"
                            | "efi"
                            | "bootmgr"
                            | "pagefile.sys"
                            | "hiberfil.sys"
                            | "swapfile.sys"
                    ) || comps[1].starts_with('$')
                    {
                        return Some(format!("{name} belongs to Windows; deleting it can stop the PC from working"));
                    }
                }
                _ => {
                    if comps[1] == "windows" {
                        return Some(format!("{name} is part of Windows; deleting it can stop the PC from working"));
                    }
                    if matches!(comps[1], "program files" | "program files (x86)") {
                        return Some(format!("{name} is part of {}; uninstall the program instead", orig.get(1).copied().unwrap_or("Program Files")));
                    }
                    if comps[1] == "users" && comps.len() == 3 {
                        return Some(format!("{name} is a whole user profile"));
                    }
                }
            }
        }
        if name.eq_ignore_ascii_case("appdata") {
            return Some("AppData holds the settings and data of every app for this account".into());
        }
        for (disk, what) in self.protected_disks() {
            let d = disk.to_ascii_lowercase();
            if d.len() > low.len() && d.starts_with(&low) && d.as_bytes()[low.len()] == b'\\' {
                return Some(format!("{name} holds {what}"));
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn entry_for(&self, vi: usize, t: &Tree, n: u32, bytes: u64, label: String, mode: Clean, cmd: Option<Cmd>, admin: bool) -> CleanEntry {
        let (linux, path) =
            if (n as usize) < t.nodes.len() { (t.graft_of(n).map(|g| (g.distro.clone(), t.linux_path(n).unwrap_or_default())), t.path(n)) } else { (None, String::new()) };
        CleanEntry {
            vol: vi,
            node: n,
            path,
            linux,
            bytes,
            label,
            mode,
            cmd,
            admin,
            group: String::new(),
            origin: Default::default(),
            on: true,
            danger: None,
            keep: Vec::new(),
            dup: None,
        }
    }

    /// The account whose Recycle Bin is "yours" on volume `vi` (the demo has its own).
    pub(crate) fn sid_for(&self, vi: usize) -> Option<String> {
        match self.vols.get(vi) {
            Some(v) if v.kind == VolKind::Demo => v.env.user_sid.clone(),
            _ => self.user_sid.clone(),
        }
    }

    /// Shows a plan for confirmation, pinned to the trees its entries come from.
    pub(crate) fn open_plan(&mut self, mut plan: CleanPlan) {
        for e in &plan.entries {
            if e.mode == Clean::Command || plan.snap.contains_key(&e.vol) {
                continue;
            }
            if let Some(v) = self.vols.get(e.vol) {
                if let Some(t) = &v.tree {
                    plan.snap.insert(e.vol, (v.gen, t.clone()));
                }
            }
        }
        // entries already gone (cleaned before the insights caught up)
        let snap = &plan.snap;
        plan.entries.retain(|e| e.mode == Clean::Command || snap.get(&e.vol).is_some_and(|(_, t)| (e.node as usize) < t.nodes.len() && t.node(e.node).flags & flags::DELETED == 0));
        if plan.kind == PlanKind::Insights {
            for &vi in plan.snap.keys() {
                if let Some(a) = &self.vols[vi].analysis {
                    // the items whose sizes were taken out of the folders around them
                    // (duplicates and large files are listed on top of everything else)
                    let mut nodes: FxHashSet<u32> = a
                        .insights
                        .iter()
                        .filter(|i| !matches!(i.category, insights::Category::LargeFiles | insights::Category::Duplicates))
                        .flat_map(|i| i.items.iter().map(|it| it.node))
                        .collect();
                    // a duplicate folder copy goes whole: the other copies hold what is inside it
                    let t = &plan.snap[&vi].1;
                    let copies: FxHashSet<u32> =
                        plan.entries.iter().filter(|e| e.vol == vi && e.dup.is_some() && e.mode != Clean::Command && t.is_dir(e.node)).map(|e| e.node).collect();
                    if !copies.is_empty() {
                        nodes.retain(|&n| !t.ancestors(n).any(|x| copies.contains(&x)));
                    }
                    plan.keep.insert(vi, Arc::new(nodes));
                    // what an item always leaves in place goes with its entry
                    for e in plan.entries.iter_mut().filter(|e| e.vol == vi && e.mode != Clean::Command && e.dup.is_none()) {
                        if let Some(it) = a.insights.iter().flat_map(|i| i.items.iter()).find(|it| it.node == e.node && !it.keep.is_empty()) {
                            e.keep = it.keep.clone();
                        }
                    }
                }
            }
        }
        if plan.entries.is_empty() {
            self.toast("Those items are already gone".into(), false);
            return;
        }
        self.plan = Some(plan);
    }

    /// Executes the confirmed plan on a worker thread.
    pub(crate) fn execute_plan(&mut self) {
        let disks: Vec<String> = self.protected_disks().into_iter().map(|d| d.0).collect();
        let user_sid = self.sid_for(self.cur);
        let log = self.plan.as_ref().map(|p| self.run_log(p)).unwrap_or_default();
        let places = self.plan.as_ref().map(|p| self.command_places(p)).unwrap_or_default();
        let Some(plan) = self.plan.as_mut() else {
            return;
        };
        // one copy of a duplicate is always left (the dialog says so and disables the button)
        if plan.running || !every_copy_goes(&plan.entries).is_empty() {
            return;
        }
        plan.running = true;
        // a rescan running now could put back what this deletes: it stops
        let stop: Vec<usize> = (0..self.vols.len()).filter(|&vi| self.vols[vi].rescan.is_some() && self.cleaning(vi)).collect();
        for vi in stop {
            if let Some(m) = self.cancel_rescan(vi) {
                // goes on once the cleanup is done
                self.measure(vi, m);
            }
            self.toast(format!("Rescan of {} stopped for the cleanup", self.vols[vi].name), false);
        }
        let Some(plan) = self.plan.as_mut() else {
            return;
        };
        let progress = Arc::new(crate::cleanup::CleanProgress::default());
        plan.progress = Some(progress.clone());
        let job = crate::cleanup::Job {
            entries: plan.entries.clone(),
            permanent: plan.permanent,
            compact: plan.compact.clone(),
            snap: plan.snap.clone(),
            keep: plan.keep.clone(),
            excluded: self.settings.excluded.clone(),
            disks,
            user_sid,
            now: if self.demo { strata_core::demo::NOW } else { now_min() },
            demo: self.demo,
            progress,
            places,
            log,
        };
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            // whatever happens, the dialog gets an answer and unlocks
            let work = || {
                let _job = crash::job("cleanup");
                crate::cleanup::execute(&job)
            };
            let rep = crash::caught(work).unwrap_or_else(|why| {
                let why = format!("stopped by an {why}; rescan (F5) to see what was removed");
                CleanReport { errors: vec![("cleanup".into(), why.clone())], run: crate::cleanlog::failed(&job, &why), ..Default::default() }
            });
            let _ = tx.send(Msg::Cleaned(rep));
            ctx.request_repaint();
        });
    }

    fn finish_clean(&mut self, mut rep: CleanReport) {
        let run = std::mem::take(&mut rep.run);
        let windows = std::mem::take(&mut rep.windows);
        self.cleanlog.add(run.clone());
        let mut per_vol: FxHashMap<usize, Vec<(u32, String, Dest)>> = FxHashMap::default();
        for r in &rep.removed {
            per_vol.entry(r.vol).or_default().push((r.node, r.path.clone(), r.dest));
        }
        for (vi, removed) in per_vol {
            let gen = rep.gens.get(&vi).copied().unwrap_or(u64::MAX);
            // the volume's real free space after deleting
            let mut free = None;
            if let Some(d) = self.vols[vi].drive.as_mut() {
                if let Some(now) = platform::disk_space(&d.root) {
                    (d.total, d.free) = (now.total, now.free);
                    free = Some(now.free);
                }
            }
            let sid = self.sid_for(vi);
            self.vols[vi].queue.push_back(Mutation::Clean { removed, gen, sid, free });
            self.pump(vi);
        }
        // what cannot be followed is offered for a rescan by hand
        let rescan = self.plan.as_ref().map(|p| self.rescan_after(p, &rep)).unwrap_or_default();
        let rescan = self.not_followed(rescan, &run, &windows);
        self.follow_run(&run, windows);
        if let Some(p) = self.plan.as_mut() {
            p.run = run.id;
            p.running = false;
            p.done = Some(rep.clone());
            p.rescan = rescan;
        }
        let mut parts = Vec::new();
        if rep.cancelled {
            parts.push("Stopped".to_string());
        }
        if rep.freed > 0 {
            parts.push(format!("Freed {}", fmt::size(rep.freed)));
        }
        if rep.recycled > 0 {
            parts.push(format!("{} moved to the Recycle Bin", fmt::size(rep.recycled)));
        }
        let wsl: u64 = rep.wsl.iter().map(|x| x.1).sum();
        if wsl > 0 {
            parts.push(format!("{} freed inside WSL", fmt::size(wsl)));
        }
        if !rep.errors.is_empty() {
            parts.push(format!("{} could not be removed", rep.errors.len()));
        }
        if parts.is_empty() && rep.commands > 0 {
            parts.push(format!("{} command{} started", rep.commands, if rep.commands == 1 { "" } else { "s" }));
        }
        if !parts.is_empty() {
            self.toast(parts.join(" · "), rep.errors.is_empty() && !rep.cancelled);
        }
    }

    // ------------------------------------------------------------------
    // Treemap animation helpers

    fn start_zoom_in_anim(&mut self, from_rect_uv: Rect) {
        if let Some(tex) = &self.tm.tex {
            let now = self.ctx.input(|i| i.time);
            let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            self.tm.anim = Some(Anim { start: now, dur: 0.22, from_uv: full, to_uv: from_rect_uv, tex: tex.clone() });
        }
    }

    /// Animates a location change: zooming into a descendant scales the
    /// current picture up; going to an ancestor scales the next one down.
    fn nav_anim(&mut self, vi: usize, t: &Tree, old: u32, new: u32) {
        if old == new {
            return;
        }
        if t.is_ancestor(old, new) {
            let shown = self.tm.key.map(|k| k.vol == vi && k.root == old && k.gen == self.vols[vi].gen).unwrap_or(false);
            if let (true, Some(l)) = (shown, self.tm.layout.clone()) {
                if let Some(uv) = node_uv(&l, t, new) {
                    self.start_zoom_in_anim(uv);
                }
            }
        } else if t.is_ancestor(new, old) {
            self.tm.pending_zoom_out = Some((vi, old));
        }
    }

    // ------------------------------------------------------------------
    // Layout

    fn top_bar(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let h = 52.0;
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
        let p = ui.painter().clone();
        p.rect_filled(rect, CornerRadius::ZERO, pal.panel);
        p.hline(rect.x_range(), rect.max.y - 0.5, Stroke::new(1.0, pal.border_soft));
        let mut x = rect.min.x + 16.0;
        widgets::logo(&p, Rect::from_min_size(pos2(x, rect.center().y - 11.0), vec2(22.0, 22.0)));
        x += 30.0;
        p.text(pos2(x, rect.center().y), Align2::LEFT_CENTER, "Strata", font_semi(16.0), pal.text);
        x += 74.0;
        // volume and WSL chips; whatever does not fit goes into a "…" menu
        let t_now = ui.input(|i| i.time);
        let limit = rect.max.x - (240.0 + 3.0 * 34.0 + 30.0) - 40.0;
        let mut overflow: Vec<(String, Act)> = Vec::new();
        let chip = |ui: &Ui, v: &Volume| {
            let name = if v.kind == VolKind::Drive { format!("{}  {}", v.name, v.title) } else { v.title.clone() };
            let tw = ui.fonts_mut(|f| f.layout_no_wrap(name.clone(), font_semi(12.5), Color32::PLACEHOLDER).size().x);
            (name, (tw + 64.0).clamp(120.0, 200.0))
        };
        // the tab on screen always shows: the ones before it leave it room
        let cur_w = self.vols.get(self.cur).map(|v| chip(ui, v).1 + 6.0).unwrap_or(0.0);
        for i in 0..self.vols.len() {
            if self.vols[i].hidden {
                continue;
            }
            let v = &self.vols[i];
            let (name, chip_w) = chip(ui, v);
            let room = if i < self.cur { cur_w } else { 0.0 };
            if x + chip_w + room > limit && i != self.cur {
                overflow.push((name, Act::SetVolume(i)));
                continue;
            }
            let r = Rect::from_min_size(pos2(x, rect.min.y + 8.0), vec2(chip_w, h - 16.0));
            let resp = ui.interact(r, ui.scope_id().with(("vol", i)), Sense::click());
            let active = i == self.cur;
            let fill = if active {
                pal.card
            } else if resp.hovered() {
                pal.hover
            } else {
                Color32::TRANSPARENT
            };
            p.rect(r, CornerRadius::same(8), fill, if active { Stroke::new(1.0, pal.border) } else { Stroke::NONE }, StrokeKind::Inside);
            let icon = match v.kind {
                VolKind::Folder => Icon::Folder,
                VolKind::Image => Icon::Disk,
                _ => Icon::Drive,
            };
            icons::paint(&p, Rect::from_min_size(pos2(r.min.x + 9.0, r.min.y + 7.0), vec2(20.0, 20.0)), icon, if active { pal.accent } else { pal.text2 });
            let has_bar = v.drive.is_some() || v.scan.busy();
            widgets::text_trunc(ui, pos2(r.min.x + 36.0, r.min.y + if has_bar { 6.0 } else { 4.0 }), Align2::LEFT_TOP, &name, font_semi(12.5), pal.text, chip_w - 44.0);
            let bar = Rect::from_min_size(pos2(r.min.x + 36.0, r.max.y - 10.0), vec2(chip_w - 48.0, 4.0));
            match &v.scan {
                ScanState::Scanning { prog, started } => {
                    let total = prog.total.load(Ordering::Relaxed);
                    let done = prog.done.load(Ordering::Relaxed);
                    let frac = if total > 0 { done as f32 / total as f32 } else { ((t_now * 0.8) % 1.0) as f32 };
                    widgets::bar(&p, bar, frac, pal.accent, pal.bar_bg);
                    icons::spinner(&p, Rect::from_min_size(pos2(r.max.x - 22.0, r.min.y + 8.0), vec2(14.0, 14.0)), pal.accent, started.elapsed().as_secs_f64());
                }
                ScanState::Failed(_) => {
                    icons::paint(&p, Rect::from_min_size(pos2(r.max.x - 24.0, r.min.y + 7.0), vec2(16.0, 16.0)), Icon::Warning, pal.danger);
                }
                _ => match (&v.drive, &v.tree) {
                    (Some(d), _) => {
                        let frac = (d.total - d.free) as f32 / d.total.max(1) as f32;
                        let col = if frac > 0.9 {
                            pal.danger
                        } else if frac > 0.75 {
                            pal.review
                        } else {
                            pal.accent
                        };
                        widgets::bar(&p, bar, frac, col, pal.bar_bg);
                    }
                    (None, Some(t)) => {
                        p.text(pos2(r.min.x + 36.0, r.max.y - 3.0), Align2::LEFT_BOTTOM, fmt::size(t.used()), font(10.5), pal.text3);
                    }
                    _ => {}
                },
            }
            let tip = match &v.scan {
                ScanState::Failed(e) => format!("Scan failed: {e}"),
                _ => match &v.drive {
                    Some(d) => format!("{} {} · {} free of {} · {}", v.name, v.title, fmt::size(d.free), fmt::size(d.total), d.fs),
                    None => v.root_path.clone(),
                },
            };
            let resp = resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                self.acts.push(Act::SetVolume(i));
            }
            resp.context_menu(|ui| {
                if ui.button("Rescan").clicked() {
                    self.acts.push(Act::Rescan(i));
                    ui.close();
                }
                if self.vols[i].scan.busy() && ui.button("Cancel scan").clicked() {
                    self.acts.push(Act::Cancel(i));
                    ui.close();
                }
                if self.vols[i].rescan.is_some() && ui.button("Cancel rescan").clicked() {
                    self.acts.push(Act::CancelRescan(i));
                    ui.close();
                }
                let noun = self.vols[i].kind.noun();
                let why = if self.report_busy { "A report is being written" } else { "Scan it first" };
                if ui
                    .add_enabled(self.vols[i].tree.is_some() && !self.report_busy, egui::Button::new(format!("Export {noun} report")))
                    .on_hover_text(crate::report::tip(noun))
                    .on_disabled_hover_text(why)
                    .clicked()
                {
                    self.acts.push(Act::Report(crate::report::ReportScope::Drive(i)));
                    ui.close();
                }
                if matches!(self.vols[i].kind, VolKind::Folder | VolKind::Image) && ui.button("Close").clicked() {
                    self.acts.push(Act::CloseVolume(i));
                    ui.close();
                }
            });
            x += chip_w + 6.0;
        }
        // WSL distros on this volume
        let cur = self.cur;
        struct Chip {
            name: String,
            container: Option<u32>,
            busy: bool,
            err: Option<String>,
            running: bool,
            scanned: bool,
            disk: u64,
            used: u64,
        }
        let chips: Vec<Chip> = self
            .vols
            .get(cur)
            .map(|v| {
                v.wsl
                    .iter()
                    .filter(|s| !is_internal_distro(&s.distro.name))
                    .map(|s| {
                        let t = v.tree.as_ref();
                        let disk = s.container.and_then(|c| t.map(|t| t.node(c).alloc)).unwrap_or(0);
                        let graft = s.container.and_then(|c| t.and_then(|t| t.grafts.iter().find(|g| g.container == c)));
                        Chip {
                            name: s.distro.name.clone(),
                            container: s.container,
                            busy: s.state.busy(),
                            err: if let ScanState::Failed(e) = &s.state { Some(e.clone()) } else { None },
                            running: s.distro.running,
                            scanned: graft.is_some(),
                            disk,
                            used: graft.map(|g| g.fs_used).unwrap_or(0),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        for c in chips {
            let size = if c.disk > 0 { fmt::size(c.disk) } else { String::new() };
            let g = ui.fonts_mut(|f| f.layout_no_wrap(c.name.clone(), font_semi(12.5), Color32::PLACEHOLDER));
            let sg = ui.fonts_mut(|f| f.layout_no_wrap(size.clone(), font(11.5), Color32::PLACEHOLDER));
            let w = g.size().x + sg.size().x + 58.0;
            if x + w > limit {
                overflow.push((format!("{} (WSL)", c.name), Act::ScanWsl(c.name.clone())));
                continue;
            }
            let r = Rect::from_min_size(pos2(x, rect.min.y + 10.0), vec2(w, h - 20.0));
            let resp = ui.interact(r, ui.scope_id().with(("wsl", &c.name)), Sense::click());
            p.rect(r, CornerRadius::same(8), if resp.hovered() { pal.hover } else { Color32::TRANSPARENT }, Stroke::new(1.0, pal.border_soft), StrokeKind::Inside);
            icons::paint(&p, Rect::from_min_size(pos2(r.min.x + 8.0, r.center().y - 9.0), vec2(18.0, 18.0)), Icon::Penguin, pal.text);
            // running dot on the penguin
            p.circle_filled(pos2(r.min.x + 24.0, r.center().y + 7.0), 3.0, if c.running { pal.safe } else { pal.text3 });
            p.galley(pos2(r.min.x + 32.0, r.center().y - g.size().y / 2.0), g.clone(), pal.text);
            p.galley(pos2(r.min.x + 38.0 + g.size().x, r.center().y - sg.size().y / 2.0), sg, pal.text3);
            if c.busy {
                icons::spinner(&p, Rect::from_min_size(pos2(r.max.x - 14.0, r.min.y + 3.0), vec2(10.0, 10.0)), pal.accent, t_now);
            }
            let state = if c.running { "running" } else { "stopped" };
            let tip = match &c.err {
                Some(e) => format!("Looking inside {} failed: {e}", c.name),
                None if c.scanned => format!("{} · {state} · {} disk file, {} used inside · click to open", c.name, fmt::size(c.disk), fmt::size(c.used)),
                None if c.busy => format!("{} · scanning inside…", c.name),
                None => format!("{} · {state} · {} disk file · not scanned inside yet", c.name, fmt::size(c.disk)),
            };
            let resp = resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand);
            let needs_start = !c.running && !c.scanned && !c.busy;
            resp.context_menu(|ui| {
                if c.busy {
                    if ui.button("Cancel").clicked() {
                        if let Some(ScanState::Scanning { prog, .. }) = self.wsl_state.get(&c.name) {
                            prog.cancel.store(true, Ordering::Relaxed);
                        }
                        ui.close();
                    }
                } else if ui.button(if c.scanned { "Look inside again" } else { "Look inside" }).clicked() {
                    self.acts.push(Act::ScanWsl(c.name.clone()));
                    ui.close();
                }
                if ui.button("Open a shell").clicked() {
                    self.acts.push(Act::WslShell(c.name.clone(), "~".into()));
                    ui.close();
                }
            });
            if resp.clicked() && !needs_start {
                if let Some(cn) = c.container {
                    self.acts.push(Act::Select(cur, cn, true));
                    if c.scanned {
                        self.acts.push(Act::Zoom(cur, cn, None));
                    } else if !c.busy {
                        self.acts.push(Act::ScanWsl(c.name.clone()));
                    }
                }
            }
            if needs_start {
                egui::Popup::menu(&resp).show(|ui| {
                    ui.set_min_width(260.0);
                    ui.label(egui::RichText::new(format!("{} is not running.", c.name)).font(font_semi(12.5)));
                    ui.label(egui::RichText::new("Looking inside starts it (a few seconds) and leaves it running.").font(font(12.0)).color(pal.text3));
                    if ui.button(format!("Start {} and look inside", c.name)).clicked() {
                        self.acts.push(Act::ScanWsl(c.name.clone()));
                        ui.close();
                    }
                });
            }
            x += w + 6.0;
        }
        if !overflow.is_empty() {
            let r = Rect::from_min_size(pos2(x, rect.min.y + 11.0), vec2(30.0, 30.0));
            let resp = ui.put(r, |ui: &mut Ui| widgets::icon_button(ui, &pal, Icon::Dots, "More drives and folders", 30.0));
            egui::Popup::menu(&resp).show(|ui| {
                for (label, act) in overflow.drain(..) {
                    if ui.button(label).clicked() {
                        self.acts.push(act);
                        ui.close();
                    }
                }
            });
            x += 34.0;
        }
        {
            let r = Rect::from_min_size(pos2(x, rect.min.y + 11.0), vec2(30.0, 30.0));
            let tip = if self.elevated { "Scan a folder…" } else { "Scan a folder… (or drop a folder or a disk image on the window)" };
            let resp = ui.put(r, |ui: &mut Ui| widgets::icon_button(ui, &pal, Icon::Plus, tip, 30.0));
            if resp.clicked() {
                self.acts.push(Act::ScanFolder);
            }
            x += 34.0;
        }
        // right side: search, refresh, panel, settings
        let right = rect.max.x - 12.0;
        let sx = right - 3.0 * 34.0 - 8.0;
        let search_w = 380.0f32.min(sx - x - 20.0).max(200.0);
        let sr = Rect::from_min_size(pos2(sx - search_w - 6.0, rect.min.y + 10.0), vec2(search_w, 32.0));
        self.search_box(ui, sr);
        let mut bx = sx;
        let r1 = Rect::from_min_size(pos2(bx, rect.min.y + 11.0), vec2(30.0, 30.0));
        let resp = ui.put(r1, |ui: &mut Ui| widgets::icon_button(ui, &pal, Icon::Refresh, "Rescan (F5)", 30.0));
        if resp.clicked() {
            self.acts.push(Act::Rescan(self.cur));
        }
        bx += 34.0;
        let r3 = Rect::from_min_size(pos2(bx, rect.min.y + 11.0), vec2(30.0, 30.0));
        let resp = ui.put(r3, |ui: &mut Ui| widgets::icon_button(ui, &pal, Icon::Sidebar, "Show or hide insights (Ctrl+B)", 30.0));
        if resp.clicked() {
            self.toggle_side();
        }
        bx += 34.0;
        let r2 = Rect::from_min_size(pos2(bx, rect.min.y + 11.0), vec2(30.0, 30.0));
        let resp = ui.put(r2, |ui: &mut Ui| widgets::icon_button(ui, &pal, Icon::Settings, "Settings · keyboard shortcuts (F1)", 30.0));
        if resp.clicked() {
            self.show_settings = !self.show_settings;
        }
    }

    fn search_box(&mut self, ui: &mut Ui, r: Rect) {
        let pal = self.pal;
        let focused_id = egui::Id::unique("search-box");
        let has_focus = ui.memory(|m| m.has_focus(focused_id));
        ui.painter().rect(
            r,
            CornerRadius::same(8),
            if pal.dark { Color32::from_rgb(0x17, 0x17, 0x1A) } else { Color32::WHITE },
            Stroke::new(1.0, if has_focus { pal.accent } else { pal.border }),
            StrokeKind::Inside,
        );
        icons::paint(ui.painter(), Rect::from_min_size(pos2(r.min.x + 10.0, r.center().y - 8.0), vec2(16.0, 16.0)), Icon::Search, pal.text3);
        let inner = Rect::from_min_max(pos2(r.min.x + 34.0, r.min.y + 4.0), pos2(r.max.x - 30.0, r.max.y - 4.0));
        let resp = ui.put(
            inner,
            egui::TextEdit::singleline(&mut self.search.text)
                .id(focused_id)
                .frame(egui::Frame::NONE)
                .hint_text(egui::RichText::new("Search  ·  *.mp4 >1gb  type:model  older:1y").color(pal.text3))
                .font(font(13.0))
                .align(Align2::LEFT_CENTER)
                .desired_width(inner.width()),
        );
        if self.search.focus {
            resp.request_focus();
            self.search.focus = false;
        }
        if resp.changed() {
            self.search.active = !self.search.text.trim().is_empty();
            self.request_search();
        }
        if !self.search.text.is_empty() {
            let cr = Rect::from_min_size(pos2(r.max.x - 28.0, r.center().y - 11.0), vec2(22.0, 22.0));
            let c = ui.interact(cr, ui.scope_id().with("clear-search"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            icons::paint(ui.painter(), cr.shrink(5.0), Icon::Close, if c.hovered() { pal.text } else { pal.text3 });
            if c.clicked() {
                self.search.text.clear();
                self.search.active = false;
                self.request_search();
            }
        }
        if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.search.text.clear();
            self.search.active = false;
            self.request_search();
            resp.surrender_focus();
        }
        // syntax help while the box is focused and empty
        let over_help = self.search.help_rect.is_some_and(|hr| ui.input(|i| i.pointer.hover_pos().is_some_and(|p| hr.contains(p))));
        if (resp.has_focus() || over_help) && self.search.text.is_empty() {
            let examples: [(&str, &str); 9] = [
                ("node_modules", "name contains"),
                ("*.safetensors", "wildcards"),
                (">1gb", "files larger than"),
                ("type:model", "file type: video, model, code, log…"),
                ("older:1y", "not modified for (d, w, mo, y)"),
                ("ext:iso,img", "extensions"),
                ("path:cache", "a folder on the way contains"),
                ("linux: dir:", "inside WSL / folders only"),
                ("-tmp", "exclude"),
            ];
            let shown = egui::Area::new(egui::Id::unique("search-help")).order(egui::Order::Foreground).fixed_pos(pos2(r.min.x, r.max.y + 4.0)).show(ui.ctx(), |ui| {
                egui::Frame::new().fill(pal.raised).stroke(Stroke::new(1.0, pal.border)).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(10)).show(ui, |ui| {
                    ui.set_width(r.width() - 20.0);
                    ui.label(egui::RichText::new("Combine terms; all must match").font(font(11.5)).color(pal.text3));
                    ui.add_space(4.0);
                    for (ex, what) in examples {
                        let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(row, CornerRadius::same(4), pal.hover);
                        }
                        ui.painter().text(pos2(row.min.x + 6.0, row.center().y), Align2::LEFT_CENTER, ex, crate::theme::font_mono(12.0), pal.accent);
                        widgets::text_trunc(ui, pos2(row.min.x + 130.0, row.center().y), Align2::LEFT_CENTER, what, font(12.0), pal.text3, row.width() - 136.0);
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            self.search.text = format!("{ex} ");
                            self.search.active = true;
                            self.search.focus = true;
                            self.request_search();
                        }
                    }
                });
            });
            self.search.help_rect = Some(shown.response.rect);
        } else {
            self.search.help_rect = None;
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
        let p = ui.painter().clone();
        p.rect_filled(rect, CornerRadius::ZERO, pal.panel);
        p.hline(rect.x_range(), rect.min.y + 0.5, Stroke::new(1.0, pal.border_soft));
        let mut text = String::new();
        if let Some(v) = self.vol() {
            match (&v.scan, &v.tree) {
                (ScanState::Scanning { prog, started }, _) => {
                    let total = prog.total.load(Ordering::Relaxed);
                    let done = prog.done.load(Ordering::Relaxed);
                    if total > 0 {
                        let rate = done as f64 / started.elapsed().as_secs_f64().max(0.001);
                        let of = if v.kind == VolKind::Image { format!("inside {}", v.name) } else { v.name.clone() };
                        text = format!("Reading master file table {of}  ·  {} of {}  ·  {}/s", fmt::size(done), fmt::size(total), fmt::size(rate as u64));
                    } else {
                        text = format!(
                            "Scanning {}  ·  {} files  ·  {} folders  ·  {}",
                            v.name,
                            fmt::count(prog.files.load(Ordering::Relaxed)),
                            fmt::count(prog.dirs.load(Ordering::Relaxed)),
                            fmt::size(prog.bytes.load(Ordering::Relaxed))
                        );
                    }
                }
                (_, Some(t)) if v.view.multi.len() > 1 => {
                    let picked: Vec<u32> = v.view.multi.iter().copied().filter(|&n| !t.ancestors(n).any(|a| v.view.multi.contains(&a))).collect();
                    let bytes: u64 = picked.iter().map(|&n| t.node(n).alloc).sum();
                    text = format!("{} selected  ·  {}  ·  Del to delete, Esc to clear", v.view.multi.len(), fmt::size(bytes));
                }
                (_, Some(t)) => {
                    let r = t.node(t.root);
                    let method = match t.info.method {
                        strata_core::tree::ScanMethod::Mft => {
                            format!("raw MFT, {} read", fmt::size(t.info.bytes_read))
                        }
                        strata_core::tree::ScanMethod::Walk => "directory walk".to_string(),
                        strata_core::tree::ScanMethod::Image => format!("disk image read in place ({})", t.info.source),
                        _ => "snapshot".to_string(),
                    };
                    text = format!("{}  ·  scanned in {}  ·  {}", fmt::count_of(r.files as u64, "file", "files"), fmt::duration_ms(t.info.scan_ms), method);
                    if let Some(a) = &v.analysis {
                        text.push_str(&format!("  ·  insights in {} ms", a.ms));
                    }
                    if self.tm.render_ms > 0 {
                        text.push_str(&format!("  ·  treemap {} ms", self.tm.render_ms));
                    }
                }
                (ScanState::Failed(e), _) => text = format!("Scan failed: {e}"),
                _ => text = "Not scanned yet".into(),
            }
        }
        // inside WSL, scanned alongside the Windows volumes
        for (name, st) in &self.wsl_state {
            if let ScanState::Scanning { prog, started } = st {
                text.push_str(&format!("  ·  WSL {name}: {} files, {:.0} s", fmt::count(prog.files.load(Ordering::Relaxed)), started.elapsed().as_secs_f64()));
            }
        }
        match self.commands_running() {
            0 => {}
            n => text.push_str(&format!("  ·  {} running in a terminal", fmt::count_of(n as u64, "command", "commands"))),
        }
        // last, with a cross after it that stops it
        let rescanning = self.vol().and_then(|v| v.rescan.as_ref());
        if let Some(r) = rescanning {
            let (n, files, secs) = (r.count as u64, r.prog.files.load(Ordering::Relaxed), r.started.elapsed().as_secs_f64());
            text.push_str(&format!("  ·  Rescanning {}: {} files, {secs:.0} s", fmt::count_of(n, "location", "locations"), fmt::count(files)));
        }
        let rescanning = rescanning.is_some();
        // right: elevation state
        let mft = self.vol().and_then(|v| v.tree.as_ref()).map(|t| t.info.method == strata_core::tree::ScanMethod::Mft).unwrap_or(false);
        let label = if self.demo {
            "Demo data"
        } else if self.elevated && mft {
            "Administrator · raw MFT scan"
        } else if self.elevated {
            "Administrator"
        } else {
            "Standard user · click to restart as admin for ~10× faster scans"
        };
        let g = ui.fonts_mut(|f| f.layout_no_wrap(label.to_string(), font(12.0), Color32::PLACEHOLDER));
        let w = g.size().x + 26.0;
        let r = Rect::from_min_size(pos2(rect.max.x - w - 12.0, rect.min.y + 3.0), vec2(w, 20.0));
        let resp = ui.interact(r, ui.scope_id().with("elev"), if self.elevated || self.demo { Sense::hover() } else { Sense::click() });
        let col = if self.elevated {
            pal.safe
        } else if self.demo {
            pal.text3
        } else {
            pal.review
        };
        icons::paint(&p, Rect::from_min_size(pos2(r.min.x, r.center().y - 7.0), vec2(14.0, 14.0)), Icon::Shield, col);
        p.galley(pos2(r.min.x + 20.0, r.center().y - g.size().y / 2.0), g, if resp.hovered() { pal.text } else { pal.text3 });
        if resp.sense.senses_click() && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.acts.push(Act::RestartAdmin);
        }
        let mut left_end = self.rescan_offer_ui(ui, rect, r.min.x - 16.0);
        if !self.rescan_offer.is_empty() {
            left_end -= 12.0;
        }
        // more counted than is used: the opposite of the "Unaccounted space" row, which a tree cannot hold
        let check = self.vol().filter(|v| !v.scan.busy()).and_then(|v| v.tree.as_ref()?.info.check.as_ref());
        if let Some((more, note)) = check.and_then(|c| Some((c.surplus()?, c.surplus_note()?))) {
            let g = ui.fonts_mut(|f| f.layout_no_wrap(format!("{} counted too much", fmt::size(more)), font(12.0), Color32::PLACEHOLDER));
            let nr = Rect::from_min_size(pos2(left_end - g.size().x - 20.0, rect.min.y + 3.0), vec2(g.size().x + 20.0, 20.0));
            icons::paint(&p, Rect::from_min_size(pos2(nr.min.x, nr.center().y - 7.0), vec2(14.0, 14.0)), Icon::Warning, pal.review);
            p.galley(pos2(nr.min.x + 20.0, nr.center().y - g.size().y / 2.0), g, pal.review);
            ui.interact(nr, ui.scope_id().with("surplus"), Sense::hover()).on_hover_text(note);
            left_end = nr.min.x - 12.0;
        }
        // insights hidden on a narrow window: say what is waiting there
        if !self.side_visible(ui.ctx()) {
            let ready = self.ready_bytes(self.cur);
            if ready > 0 {
                let label = format!("{} ready to clean · show insights", fmt::size(ready));
                let g = ui.fonts_mut(|f| f.layout_no_wrap(label, font_semi(12.0), Color32::PLACEHOLDER));
                let pr = Rect::from_min_size(pos2(left_end - g.size().x - 18.0, rect.min.y + 3.0), vec2(g.size().x + 18.0, 20.0));
                let resp = ui.interact(pr, ui.scope_id().with("show-insights"), Sense::click());
                p.rect_filled(pr, CornerRadius::same(10), if resp.hovered() { with_alpha(pal.accent, 0.28) } else { with_alpha(pal.accent, 0.16) });
                p.galley(pos2(pr.min.x + 9.0, pr.center().y - g.size().y / 2.0), g, pal.accent);
                if resp.on_hover_text("Ctrl+B").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.toggle_side();
                    // the figure is the whole drive's, and so is the list it opens
                    self.tab = SideTab::Insights;
                    if let Some(t) = self.tree() {
                        self.unscope(self.cur, t.root);
                    }
                }
                left_end = pr.min.x - 12.0;
            }
        }
        let cross = if rescanning { 26.0 } else { 0.0 };
        let shown =
            widgets::text_trunc(ui, pos2(rect.min.x + 14.0, rect.center().y), Align2::LEFT_CENTER, &text, font(12.0), pal.text3, (left_end - rect.min.x - 14.0 - cross).max(40.0));
        if rescanning {
            let xr = Rect::from_center_size(pos2(shown.max.x + 13.0, rect.center().y), vec2(18.0, 18.0));
            let x = ui.interact(xr, ui.scope_id().with("rescan-stop"), Sense::click());
            if x.hovered() {
                p.rect_filled(xr, CornerRadius::same(5), pal.hover);
            }
            icons::paint(&p, xr.shrink(4.5), Icon::Close, if x.hovered() { pal.text } else { pal.text3 });
            if x.on_hover_text("Stop the rescan").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.acts.push(Act::CancelRescan(self.cur));
            }
        }
    }

    fn toasts_ui(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        self.toasts.retain(|t| t.until > now);
        if self.toasts.is_empty() {
            return;
        }
        let pal = self.pal;
        let screen = ctx.content_rect();
        let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("toasts")));
        let mut y = screen.max.y - 44.0;
        for t in self.toasts.iter().rev().take(3) {
            let g = p.layout_no_wrap(t.text.clone(), font(13.0), Color32::PLACEHOLDER);
            let w = g.size().x + 48.0;
            let alpha = ((t.until - now) / 0.4).clamp(0.0, 1.0) as f32;
            let r = Rect::from_min_size(pos2(screen.center().x - w / 2.0, y - 38.0), vec2(w, 38.0));
            p.rect(r, CornerRadius::same(10), with_alpha(pal.raised, alpha), Stroke::new(1.0, with_alpha(pal.border, alpha)), StrokeKind::Inside);
            let icon = Rect::from_min_size(pos2(r.min.x + 12.0, r.center().y - 8.0), vec2(16.0, 16.0));
            if t.spin {
                icons::spinner(&p, icon, pal.accent, now);
            } else {
                icons::paint(&p, icon, if t.good { Icon::Check } else { Icon::Warning }, with_alpha(if t.good { pal.safe } else { pal.review }, alpha));
            }
            p.galley(pos2(r.min.x + 36.0, r.center().y - g.size().y / 2.0), g, with_alpha(pal.text, alpha));
            y -= 46.0;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        // the address bar's edit counts as typing also in the frame Esc took its focus
        let typing = ctx.memory(|m| m.focused().is_some()) || self.addr.editing;
        let (ctrl_b, f1, ctrl_l) =
            ctx.input(|i| (i.modifiers.command && i.key_pressed(egui::Key::B), i.key_pressed(egui::Key::F1), i.modifiers.command && i.key_pressed(egui::Key::L)));
        if ctrl_l && !typing && !self.modal_open() {
            self.addr.start = true;
        }
        if ctrl_b {
            self.toggle_side();
        }
        if f1 {
            self.show_keys = !self.show_keys;
        }
        let (f5, shift_f5, ctrl_f, back, fwd, bksp, esc) = ctx.input(|i| {
            // Shift as it was at the key press: a quick Shift+F5 can be over within one frame
            let f5 = |shift: bool| i.events.iter().any(|e| matches!(e, egui::Event::Key { key: egui::Key::F5, pressed: true, modifiers, .. } if modifiers.shift == shift));
            (
                f5(false),
                f5(true),
                i.modifiers.command && i.key_pressed(egui::Key::F),
                i.pointer.button_pressed(egui::PointerButton::Extra1) || (i.modifiers.alt && i.key_pressed(egui::Key::ArrowLeft)),
                i.pointer.button_pressed(egui::PointerButton::Extra2) || (i.modifiers.alt && i.key_pressed(egui::Key::ArrowRight)),
                i.key_pressed(egui::Key::Backspace),
                i.key_pressed(egui::Key::Escape),
            )
        });
        if shift_f5 {
            self.rescan_selection();
        } else if f5 {
            self.acts.push(Act::Rescan(self.cur));
        }
        if ctrl_f {
            self.search.focus = true;
        }
        if back {
            self.acts.push(Act::Back);
        }
        if fwd {
            self.acts.push(Act::Forward);
        }
        if !typing && bksp {
            self.acts.push(Act::ZoomOut);
        }
        if !typing && esc && self.plan.is_none() {
            if self.search.active {
                self.search.text.clear();
                self.search.active = false;
                self.request_search();
            } else if self.tm.kind_filter.is_some() || self.tm.pin.is_some() {
                self.tm.kind_filter = None;
                self.tm.pin = None;
            } else if let Some(v) = self.vols.get_mut(self.cur) {
                v.view.multi.clear();
            }
        }
        if !typing {
            self.tree_keys(ctx);
        }
    }

    /// A dialog is up (cleanup plan, settings, keys, cleanup history).
    fn modal_open(&self) -> bool {
        self.plan.is_some() || self.show_settings || self.show_keys || self.cleanlog.open
    }

    fn check_theme(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        if now - self.last_theme_check < 2.0 {
            return;
        }
        self.last_theme_check = now;
        let want = match self.settings.theme {
            ThemeChoice::Dark => true,
            ThemeChoice::Light => false,
            ThemeChoice::System => platform::prefers_dark().unwrap_or(self.dark),
        };
        if want != self.dark {
            self.set_dark(want);
        }
    }

    pub(crate) fn set_dark(&mut self, dark: bool) {
        self.dark = dark;
        self.pal = Pal::new(dark, theme::system_accent());
        theme::apply_style(&self.ctx, &self.pal);
        self.ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
        if let Some(h) = self.hwnd {
            platform::set_dark_titlebar(h, dark);
        }
    }
}

/// Applies `batch` to `t`, generation `gen` of a volume's tree: whether node
/// ids may have changed (a graft replaced, a splice), whether it applied a
/// cleanup, and what rescans changed per place.
fn apply_batch(t: &mut Tree, batch: Vec<Mutation>, gen: u64) -> (bool, bool, Vec<crate::rescan::Effect>) {
    // a re-graft can hand out the ids of the old interior again
    let mut regrafted = false;
    let mut cleaned = false;
    let mut spliced = Vec::new();
    for m in batch {
        match m {
            Mutation::Graft { distro, vhdx, inner } => {
                if let Some(c) = t.resolve(&vhdx) {
                    regrafted |= t.grafts.iter().any(|g| g.container == c);
                    t.graft(c, &inner, &distro);
                }
            }
            Mutation::Clean { removed, gen: from, sid, free } => {
                cleaned = true;
                // ids hold only for the tree the plan ran against; a newer one is matched by path
                let removed: Vec<(u32, Dest)> = if from == gen && !regrafted {
                    removed.into_iter().map(|(n, _, d)| (n, d)).collect()
                } else {
                    removed.into_iter().filter_map(|(_, p, d)| t.resolve(&p).map(|n| (n, d))).collect()
                };
                apply_clean(t, &removed, sid.as_deref(), free)
            }
            Mutation::Splice { parts, free } => {
                // a splice numbers the tree anew
                regrafted = true;
                spliced.extend(crate::rescan::splice(t, &parts, free));
            }
        }
    }
    (regrafted, cleaned, spliced)
}

/// Removes deleted nodes and moves their bytes to where they went: free
/// space, the Recycle Bin, or the unused space of a WSL disk.
fn apply_clean(t: &mut Tree, removed: &[(u32, Dest)], sid: Option<&str>, free: Option<u64>) {
    for &(n, dest) in removed {
        if (n as usize) >= t.nodes.len() || t.node(n).flags & flags::DELETED != 0 {
            continue;
        }
        let to = match dest {
            Dest::Freed => t.children(t.root).iter().copied().find(|&c| t.node(c).flags & flags::FREE != 0),
            // into your own bin folder; with the account unknown the bytes just leave the tree
            Dest::Recycled => match (t.find_child_ci(t.root, "$Recycle.Bin"), sid) {
                (Some(b), Some(s)) => {
                    let f = t.find_child_ci(b, s).unwrap_or_else(|| t.add_pseudo_child(b, s, flags::DIR, 0));
                    Some(recycled_node(t, f))
                }
                _ => None,
            },
            Dest::InsideWsl => t.graft_of(n).map(|g| g.container).and_then(|c| t.children(c).iter().copied().find(|&k| t.node(k).flags & flags::SLACK != 0)),
            Dest::Gone => None,
        };
        let bytes = t.remove_subtree(n);
        if let Some(x) = to {
            if t.node(x).flags & flags::DELETED == 0 {
                t.credit(x, bytes);
            }
        }
    }
    let fr = t.children(t.root).iter().copied().find(|&c| t.node(c).flags & flags::FREE != 0);
    match (free, fr) {
        (Some(f), _) => {
            t.info.free_bytes = f;
            if let Some(fr) = fr {
                t.nodes[fr as usize].alloc = f;
                t.sort_children_of(t.root);
            }
        }
        // the drive's free space unknown: as much as was freed, which the growth card compares
        (None, Some(fr)) => t.info.free_bytes = t.node(fr).alloc,
        (None, None) => {}
    }
}

/// What Strata moved to the Recycle Bin, as one entry in the bin folder, so
/// emptying the bin later takes it away again.
fn recycled_node(t: &mut Tree, folder: u32) -> u32 {
    const NAME: &str = "Moved here by Strata";
    let existing = t.children(folder).iter().copied().find(|&c| t.node(c).flags & (flags::VIRTUAL | flags::DELETED) == flags::VIRTUAL && t.name(c) == NAME);
    existing.unwrap_or_else(|| t.add_pseudo_child(folder, NAME, 0, 0))
}

/// A folder as Strata keeps it: no trailing separator, except for a drive root ("C:\\").
fn normalize_folder(p: &str) -> String {
    let t = p.trim_end_matches(['\\', '/']);
    if t.len() == 2 && t.ends_with(':') {
        format!("{t}\\")
    } else {
        t.to_string()
    }
}

pub fn is_internal_distro(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("docker-desktop") || n.starts_with("rancher-desktop")
}

fn xxh(s: &str) -> u64 {
    xxhash_rust_lite(s.as_bytes())
}

fn xxhash_rust_lite(b: &[u8]) -> u64 {
    // FNV-1a, enough for a stable folder key
    let mut h: u64 = 0xcbf29ce484222325;
    for &x in b {
        h ^= x as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

impl eframe::App for StrataApp {
    /// Runs before each `ui`, and alone while the window is minimized: a
    /// start that hands places over brings the window back.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.take_handed(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.hover_node = None;
        if self.drawn {
            crash::test_point("window");
        }
        self.track_window(&ctx);
        self.process_msgs();
        self.pump_measures();
        self.check_theme(&ctx);
        if self.search.dirty && ctx.input(|i| i.time) - self.search.last_change > 0.12 {
            self.search.dirty = false;
            self.run_search();
        } else if self.search.dirty {
            ctx.request_repaint_after(std::time::Duration::from_millis(60));
        }
        self.shortcuts(&ctx);
        let dropped: Vec<String> = ctx.input(|i| {
            let paths = i.raw.dropped_files.iter().map(|f| f.path()).map(|p| (p.is_dir(), p.to_string_lossy().into_owned()));
            paths.filter(|(dir, p)| *dir || strata_core::image::is_image_name(p)).map(|(_, p)| p).collect()
        });
        for p in dropped {
            self.acts.push(Act::ScanPath(p));
        }

        let pal = self.pal;
        egui::Panel::top("top").frame(Frame::NONE).show(ui, |ui| self.top_bar(ui));
        self.crash_offer_ui(ui);
        egui::Panel::bottom("status").frame(Frame::NONE).show(ui, |ui| self.status_bar(ui));
        if self.side_visible(&ctx) {
            let max_w = (ctx.content_rect().width() * 0.5).max(320.0);
            let side = egui::Panel::right("side")
                .resizable(true)
                .default_size(self.settings.sidebar_w.min(max_w))
                .size_range(300.0..=max_w.min(720.0))
                .frame(Frame::new().fill(pal.panel).inner_margin(Margin::ZERO))
                .show(ui, |ui| self.sidebar(ui));
            let sw = side.response.rect.width();
            if (sw - self.settings.sidebar_w).abs() > 1.0 {
                self.settings.sidebar_w = sw;
            }
        }
        self.addr.drawn = false;
        egui::CentralPanel::no_frame().show(ui, |ui| {
            ui.painter().rect_filled(ui.max_rect(), CornerRadius::ZERO, pal.bg);
            self.center(ui);
        });
        // an edit the address bar no longer shows (the volume closed, its scan started over) ends
        if !self.addr.drawn {
            self.addr.editing = false;
            self.addr.start = false;
        }
        self.modals(&ctx);
        self.toasts_ui(&ctx);
        // folder dragged over the window
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let r = ctx.content_rect();
            let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop")));
            p.rect_filled(r, CornerRadius::ZERO, with_alpha(pal.bg, 0.82));
            p.rect_stroke(r.shrink(12.0), CornerRadius::same(14), Stroke::new(2.0, pal.accent), StrokeKind::Inside);
            p.text(r.center(), Align2::CENTER_CENTER, "Drop a folder or a disk image to scan it", font_semi(20.0), pal.text);
        }
        if let Some(i) = self.addr.swallow.take() {
            self.acts.truncate(i);
        }
        self.apply_acts();
        let busy = self.vols.iter().any(|v| v.scan.busy() || v.rescan.is_some() || v.analyzing || v.mutating || v.wsl.iter().any(|s| s.state.busy()))
            || self.wsl_state.values().any(|s| s.busy())
            || self.tm.pending.is_some()
            || self.search.running;
        if busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        if self.tm.anim.is_some() {
            ctx.request_repaint();
        }
        if !self.drawn {
            self.drawn = true;
            self.crash_offer = crash::window_up(self.hwnd);
            ctx.request_repaint();
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.settings.save();
        // a cleanup still running is stopped and recorded: its report if it comes
        // within two seconds, else what is known of it, marked as cut off
        let running = self.plan.as_ref().filter(|p| p.running).and_then(|p| Some((p.progress.clone()?, self.run_log(p), p.permanent)));
        if let Some((p, mut log, permanent)) = running {
            p.cancel.store(true, Ordering::Relaxed);
            let until = Instant::now() + std::time::Duration::from_secs(2);
            let mut reported = false;
            while let Ok(m) = self.rx.recv_deadline(until) {
                match m {
                    Msg::Cleaned(mut rep) => {
                        rep.run.closed = true;
                        self.cleanlog.add(rep.run);
                        reported = true;
                        break;
                    }
                    Msg::Window(run, _, seen) => self.cleanlog.update(&run, |r| r.take(&seen)),
                    _ => {}
                }
            }
            if !reported {
                let ms = p.started.elapsed().as_millis() as u64;
                (log.started, log.ended, log.ms) = (fmt::now_secs() - (ms / 1000) as i64, fmt::now_secs(), ms);
                (log.closed, log.cancelled, log.permanent, log.elevated, log.demo) = (true, true, permanent, self.elevated, self.demo);
                log.version = env!("CARGO_PKG_VERSION").into();
                log.errors.push(crate::cleanlog::ErrRec::new("cleanup", "Strata was closed while this cleanup ran; what it removed is not known (rescan to see)"));
                self.cleanlog.add(log);
            }
        }
        // commands that ended just now; how those still running end stays unknown
        while let Ok(m) = self.rx.try_recv() {
            if let Msg::Window(run, _, seen) = m {
                self.cleanlog.update(&run, |r| r.take(&seen));
            }
        }
        // runs still being written get two seconds of their own
        self.cleanlog.flush(Instant::now() + std::time::Duration::from_secs(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SXS: &str = "C:\\Windows\\WinSxS";

    /// The demo's component store as a rescan finds it after DISM's cleanup.
    fn sxs_rescanned(t: &Tree) -> Mutation {
        let fresh = strata_core::demo::rescan(t, &[SXS.to_string()]);
        let sub = fresh.find_child_exact(fresh.root, SXS);
        Mutation::Splice { parts: vec![RescanPart { fresh: Arc::new(fresh), places: vec![(SXS.to_string(), sub)], wsl: None }], free: None }
    }

    #[test]
    fn a_cleanup_after_a_splice_finds_its_places_by_path() {
        let (t0, _) = strata_core::demo::build(42);
        // a file the splice moves to another id, cleaned with the ids of the tree before it
        let mut alone = t0.clone();
        let (_, _, want_fx) = apply_batch(&mut alone, vec![sxs_rescanned(&t0)], 3);
        let old = (0..t0.len() as u32)
            .find(|&n| !t0.node(n).is_dir() && t0.node(n).flags & flags::VIRTUAL == 0 && (n as usize) < alone.len() && alone.resolve(&t0.path(n)).is_some_and(|m| m != n))
            .expect("a file whose id the splice changes");
        let path = t0.path(old);
        let clean = |n: u32| Mutation::Clean { removed: vec![(n, path.clone(), Dest::Freed)], gen: 3, sid: None, free: None };
        // the cleanup on its own, against the spliced tree
        let moved = alone.resolve(&path).unwrap();
        let (_, cleaned, _) = apply_batch(&mut alone, vec![clean(moved)], 3);
        assert!(cleaned && alone.resolve(&path).is_none());
        // both in one batch: the same tree, the same effect
        let mut t = t0.clone();
        let (regrafted, cleaned, fx) = apply_batch(&mut t, vec![sxs_rescanned(&t0), clean(old)], 3);
        assert!(regrafted && cleaned);
        assert_eq!(fx, want_fx);
        assert!(t.resolve(&path).is_none());
        assert_eq!((t.used(), t.info.free_bytes, t.node(t.root).files), (alone.used(), alone.info.free_bytes, alone.node(alone.root).files));
        let deleted = |t: &Tree| t.nodes.iter().filter(|n| n.flags & flags::DELETED != 0).count();
        assert_eq!(deleted(&t), deleted(&alone));
        // the other way round the ids still hold for the cleanup
        let mut t = t0.clone();
        apply_batch(&mut t, vec![clean(old), sxs_rescanned(&t0)], 3);
        assert!(t.resolve(&path).is_none());
        assert_eq!(t.used(), alone.used());
    }

    #[test]
    fn every_scan_of_a_drive_reads_its_free_space_again() {
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        let mut app = StrataApp::new(&cc, Opts { demo: true, no_autoscan: true, ..Default::default() });
        let dir = std::env::temp_dir().join(format!("strata-space-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.bin"), vec![1u8; 100_000]).unwrap();
        let root = dir.to_string_lossy().into_owned();
        // a drive listed with figures that no longer hold
        let dr = platform::Drive { letter: 'X', root: root.clone(), label: String::new(), fs: "test".into(), total: 5, free: 3, kind: DriveKind::Fixed, serial: 0 };
        let t = platform::scan_drive(&dr, false, &Progress::default()).unwrap();
        let c = t.info.check.clone().unwrap();
        let (before, after) = (c.before.unwrap(), c.after.unwrap());
        assert!(before.total == after.total && after.total > 5 && c.counted >= 100_000 && !c.elevated);
        assert_eq!((t.info.total_bytes, t.info.free_bytes), (after.total, after.free));
        // the tab takes them over
        app.vols.push(Volume::new("X:".into(), String::new(), Some(dr), VolKind::Drive, root.clone()));
        let i = app.vols.len() - 1;
        app.install_tree(i, t, false);
        let d = app.vols[i].drive.as_ref().unwrap();
        assert_eq!((d.total, d.free), (after.total, after.free));
        // the export compares drives; a folder has no used space of its own
        let sub = dir.join("sub").to_string_lossy().into_owned();
        std::fs::create_dir_all(&sub).unwrap();
        let f = app.open_tab(&sub).unwrap();
        let t = platform::scan_folder(&sub, &Progress::default()).unwrap();
        app.install_tree(f, t, false);
        let js = app.volumes_json();
        assert_eq!(js[i]["size_check"]["difference"].as_i64(), Some(c.counted as i64 - after.used() as i64));
        assert_eq!(js[i]["size_check"]["scan_method"], "Walk");
        assert!(js[f].get("size_check").is_none() && js[f]["total"].is_null() && js[f]["free"].is_null(), "{}", js[f]);
        // the demo's drive: 9 GB missing, 7 of them reserved
        let demo = &js[0]["size_check"];
        assert_eq!((demo["difference"].as_i64(), demo["unexplained"].as_i64()), (Some(-(9i64 << 30)), Some(-(2i64 << 30))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn places_other_starts_send_wait_while_enough_scans_run() {
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        let mut app = StrataApp::new(&cc, Opts { demo: true, no_autoscan: true, ..Default::default() });
        let dir = std::env::temp_dir().join(format!("strata-queue-{}", std::process::id()));
        let sub = |n: &str| {
            let d = dir.join(n);
            std::fs::create_dir_all(&d).unwrap();
            d.to_string_lossy().into_owned()
        };
        // as many scans as start by themselves are running (nothing will answer for them)
        let mut running = Vec::new();
        for n in ["a", "b", "c"] {
            let i = app.open_tab(&sub(n)).unwrap();
            app.vols[i].scan = ScanState::Scanning { prog: Arc::new(Progress::default()), started: Instant::now() };
            running.push(i);
        }
        assert_eq!(running.len(), SCANS_AT_ONCE);
        // a place sent now gets its tab, shown, and a turn
        let d = sub("d");
        app.scan_path(d.clone(), false);
        let i = app.cur;
        assert!(app.vols[i].root_path.eq_ignore_ascii_case(&d) && app.vols[i].kind == VolKind::Folder);
        assert!(!app.vols[i].scan.busy());
        assert_eq!(app.scan_queue, vec![i]);
        // sent again, with or without its last backslash: the same tab, one turn
        app.scan_path(format!("{d}\\"), false);
        assert_eq!((app.cur, &app.scan_queue), (i, &vec![i]));
        // one of the scans ends: its turn has come
        app.tx.send(Msg::Scanned(running[0], Err("cancelled".into()))).unwrap();
        app.process_msgs();
        assert!(app.vols[i].scan.busy() && app.scan_queue.is_empty());
        // a folder the user dropped or picked is scanned at once, whatever runs
        app.scan_path(sub("e"), true);
        assert!(app.vols[app.cur].scan.busy() && app.scan_queue.is_empty());
        // what is not a folder gets no tab
        let tabs = app.vols.len();
        app.scan_path(dir.join("missing").to_string_lossy().into_owned(), false);
        assert_eq!(app.vols.len(), tabs);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_on_a_scanned_drive_is_taken_from_its_tree() {
        use strata_core::tree::{TreeBuilder, TreeInfo, NONE};
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        let mut app = StrataApp::new(&cc, Opts { demo: true, no_autoscan: true, ..Default::default() });
        let drive_tree = |big: u64| {
            let mut b = TreeBuilder::new(true);
            let root = b.push(NONE, "X:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
            b.root = root;
            let data = b.push(root, "Data", flags::DIR, 0, 0, 0);
            b.push(data, "big.iso", 0, big, big, 0);
            b.push(root, "other.bin", 0, 7, 4096, 0);
            b.finalize(TreeInfo { root_path: "X:\\".into(), fs: "NTFS".into(), method: strata_core::tree::ScanMethod::Mft, ..Default::default() })
        };
        let dr = platform::Drive { letter: 'X', root: "X:\\".into(), label: String::new(), fs: "NTFS".into(), total: 0, free: 0, kind: DriveKind::Fixed, serial: 0 };
        app.vols.push(Volume::new("X:".into(), "Local Disk".into(), Some(dr), VolKind::Drive, "X:\\".into()));
        let d = app.vols.len() - 1;
        app.install_tree(d, drive_tree(1 << 20), false);
        // as Explorer writes it, in another case
        app.vols.push(Volume::new("data".into(), "x:\\data".into(), None, VolKind::Folder, "x:\\data".into()));
        let f = app.vols.len() - 1;
        // what arrives for the folder tab is handled, the demo's own messages are not
        let take = |app: &mut StrataApp| loop {
            match app.rx.recv_timeout(std::time::Duration::from_secs(60)) {
                Ok(Msg::Scanned(i, r)) if i == f => {
                    app.tx.send(Msg::Scanned(i, r)).unwrap();
                    app.process_msgs();
                    break app.vols[f].tree.clone().unwrap();
                }
                Ok(_) => {}
                Err(e) => panic!("{e}"),
            }
        };
        assert_eq!(app.drive_of(f), Some(d));
        app.start_scan(f);
        let t = take(&mut app);
        assert_eq!((t.info.method, t.node(t.root).size, t.info.root_path.as_str()), (strata_core::tree::ScanMethod::Mft, 1 << 20, "x:\\data"));
        assert!(t.resolve("x:\\data\\big.iso").is_some() && t.resolve("x:\\data\\other.bin").is_none());
        // a folder waiting for its drive gets its part of the new scan
        app.vols[f].scan = ScanState::Scanning { prog: Arc::new(Progress::default()), started: Instant::now() };
        app.on_drive.push((f, d));
        app.tx.send(Msg::Scanned(d, Ok(drive_tree(2 << 20)))).unwrap();
        app.process_msgs();
        assert!(app.on_drive.is_empty());
        assert_eq!(take(&mut app).node(app.vols[f].tree.as_ref().unwrap().root).size, 2 << 20);
        // cancelled while waiting: the drive's scan goes on
        let prog = Arc::new(Progress::default());
        app.vols[d].scan = ScanState::Scanning { prog: prog.clone(), started: Instant::now() };
        app.vols[f].scan = ScanState::Scanning { prog: prog.clone(), started: Instant::now() };
        app.on_drive.push((f, d));
        app.acts.push(Act::Cancel(f));
        app.apply_acts();
        assert!(!prog.cancelled() && app.on_drive.is_empty() && !app.vols[f].scan.busy() && app.vols[d].scan.busy());
        // a folder on no drive tab is walked
        assert_eq!(app.drive_of(0), None);
    }

    #[test]
    fn work_that_breaks_off_leaves_nothing_waiting() {
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        let mut app = StrataApp::new(&cc, Opts { demo: true, no_autoscan: true, ..Default::default() });
        while !matches!(app.rx.recv_timeout(std::time::Duration::from_secs(120)), Ok(Msg::Analyzed(..)) | Err(_)) {}
        let gen = app.vols[0].gen;
        let send = |app: &mut StrataApp, m: Msg| {
            app.tx.send(m).unwrap();
            app.process_msgs();
        };
        let broke = |w: Work| Msg::Broke(w, "internal error: x".into());
        // the analysis: said so in its place, until the next one
        assert!(app.vols[0].analyzing);
        send(&mut app, broke(Work::Analysis(0, gen)));
        assert!(!app.vols[0].analyzing && app.vols[0].analysis_error.is_some());
        app.run_analysis(0);
        assert!(app.vols[0].analyzing && app.vols[0].analysis_error.is_none());
        // asked for again while it ran: that one still runs
        app.run_analysis(0);
        send(&mut app, broke(Work::Analysis(0, gen)));
        assert!(app.vols[0].analyzing && !app.vols[0].analysis_dirty);
        app.vols[0].analyzing = false;
        // the duplicates of this tree: not looked for again
        app.vols[0].dupes_running = true;
        assert!(app.vols[0].dupes_gen != gen);
        send(&mut app, broke(Work::Dupes(0, gen)));
        assert!(!app.vols[0].dupes_running && !app.dupes_due(0));
        // a report does not take the sets of an earlier tree for its result
        app.vols[0].dupes = Some(Default::default());
        assert!(matches!(app.dupe_state(0), crate::report::DupeState::Stopped(_)));
        app.vols[0].dupes = None;
        // the search shown
        app.search.running = true;
        let search = app.search.gen;
        send(&mut app, broke(Work::Search(search)));
        assert!(!app.search.running);
        // a scan: failed, and the next one can start
        app.vols[0].scan = ScanState::Scanning { prog: Arc::new(Progress::default()), started: Instant::now() };
        send(&mut app, Msg::Scanned(0, crash::scan("scan of a test".into(), || panic!("bad record"))));
        assert!(matches!(&app.vols[0].scan, ScanState::Failed(e) if e == "internal error: bad record"));
        app.rescan_volume(0);
        assert!(app.vols[0].scan.busy());
    }

    #[test]
    fn duplicates_found_for_an_older_tree_are_looked_for_again() {
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        let mut app = StrataApp::new(&cc, Opts { demo: true, no_autoscan: true, ..Default::default() });
        // the first analysis arrives (and is left unhandled: no run of duplicates starts here)
        while !matches!(app.rx.recv_timeout(std::time::Duration::from_secs(120)), Ok(Msg::Analyzed(..)) | Err(_)) {}
        let stale = |app: &mut StrataApp, analyzing: bool| {
            // a cleanup changed the tree while duplicates were looked for
            let v = &mut app.vols[0];
            v.gen += 1;
            (v.analyzing, v.dupes_running) = (analyzing, true);
            let old = v.gen - 1;
            app.tx.send(Msg::Dupes(0, old, Default::default())).unwrap();
            app.process_msgs();
            (app.vols[0].dupes.is_none(), app.vols[0].dupes_running)
        };
        // its analysis still runs: that one starts the next run when it is done
        assert_eq!(stale(&mut app, true), (true, false));
        // analyzed already: nothing else would, so the result that came too late starts it
        assert_eq!(stale(&mut app, false), (true, true));
    }

    /// A VMDK (a descriptor and its flat extent) holding a 1 MiB ext4 volume:
    /// /etc/hostname, /home/sam with a dot file, a cache and a symlink, and
    /// /var/log/syslog with a hard link. Made with `mkfs.ext4 -b 1024 -d`.
    fn tiny_image(dir: &std::path::Path) -> String {
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib(include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/tiny-ext4.img.zlib"))).unwrap();
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("tiny-flat.vmdk"), &raw).unwrap();
        let desc =
            format!("# Disk DescriptorFile\nversion=1\nCID=fffffffe\nparentCID=ffffffff\ncreateType=\"monolithicFlat\"\n\nRW {} FLAT \"tiny-flat.vmdk\" 0\n", raw.len() / 512);
        std::fs::write(dir.join("tiny.vmdk"), desc).unwrap();
        dir.join("tiny.vmdk").to_string_lossy().into_owned()
    }

    /// Takes messages until volume `i` is done scanning and analyzing.
    fn settle_scan(app: &mut StrataApp, i: usize) {
        let t0 = Instant::now();
        while (app.vols[i].scan.busy() || app.vols[i].analyzing) && t0.elapsed().as_secs() < 30 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            app.process_msgs();
        }
    }

    #[test]
    fn a_disk_image_gets_a_tab_that_is_only_looked_at() {
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        let mut app = StrataApp::new(&cc, Opts { demo: true, no_autoscan: true, ..Default::default() });
        let dir = std::env::temp_dir().join(format!("strata-image-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = tiny_image(&dir);
        app.scan_path(path.clone(), true);
        let i = app.cur;
        assert_eq!((&app.vols[i].kind, app.vols[i].name.as_str(), app.vols[i].title.as_str()), (&VolKind::Image, "tiny.vmdk", "tiny.vmdk"));
        assert!(app.vols[i].root_path.eq_ignore_ascii_case(&path));
        settle_scan(&mut app, i);
        let t = app.vols[i].tree.clone().unwrap_or_else(|| panic!("{:?}", matches!(&app.vols[i].scan, ScanState::Failed(e) if { eprintln!("{e}"); true })));
        assert_eq!((t.info.method, t.info.source.as_str(), t.info.fs.as_str(), t.info.linux), (strata_core::tree::ScanMethod::Image, "VMDK, monolithicFlat", "ext4", true));
        let names: FxHashSet<&str> = t.children(t.root).iter().map(|&c| t.name(c)).collect();
        for n in ["etc", "home", "var", "lost+found", "Free space", "Filesystem metadata & reserved"] {
            assert!(names.contains(n), "{n} in {names:?}");
        }
        let bashrc = t.resolve_from(t.root, &["home", "sam", ".bashrc"]).unwrap();
        assert_eq!((t.node(bashrc).size, t.node(bashrc).flags & flags::HIDDEN != 0), (3771, true));
        assert_eq!(t.node(t.root).files, 6);
        // nothing of this PC is mixed in, nothing is compared or kept for cleaning
        assert!(app.vols[i].wsl.is_empty() && !app.dupes_due(i));
        assert!(app.vols[i].analysis.as_ref().is_some_and(|a| a.insights.iter().all(|ins| ins.cmds.is_empty() && ins.items.iter().all(|it| it.clean == Clean::None))));
        assert!(app.history_key(i).is_some_and(|k| k.starts_with("image-")));

        // what is inside is no file on this PC: nothing opens, deletes or cleans it
        let inside = t.path(bashrc);
        assert!(app.inside_image(&inside) && app.inside_image(&inside.to_ascii_uppercase()));
        assert!(!app.inside_image(&path) && !app.inside_image(&format!("{path}2\\x")) && !app.inside_image(&dir.to_string_lossy()));
        for act in [Act::Explorer(inside.clone()), Act::Open(inside.clone()), Act::Terminal(inside.clone()), Act::Properties(inside.clone()), Act::Delete(i, vec![bashrc], true)] {
            assert!(app.image_refusal(&act).is_some());
        }
        let plan = CleanPlan::new("x".into(), PlanKind::Delete, vec![app.entry_for(i, &t, bashrc, 0, "x".into(), Clean::Delete, None, false)], true);
        assert!(app.image_refusal(&Act::Clean(plan)).is_some());
        // the image file itself is one, and so is what other tabs show
        for act in [Act::Explorer(path.clone()), Act::Properties(path.clone()), Act::Open("ms-settings:storagesense".into()), Act::Delete(0, vec![1], true), Act::Rescan(i)] {
            assert!(app.image_refusal(&act).is_none());
        }
        let toasts = app.toasts.len();
        app.acts.push(Act::Delete(i, vec![bashrc], true));
        app.apply_acts();
        assert!(app.plan.is_none() && app.toasts.len() == toasts + 1);
        assert!(!t.rescannable(bashrc));

        // sent again: the same tab; a restart as administrator names it
        app.cur = 0;
        app.scan_path(format!("{path}\\"), false);
        assert_eq!(app.cur, i);
        settle_scan(&mut app, i);
        assert!(app.takeover_args().iter().any(|a| a.eq_ignore_ascii_case(&path)));

        // a file that is no image gets no tab; one that only has the name of one says why it is not read
        let tabs = app.vols.len();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        assert!(app.open_tab(&dir.join("notes.txt").to_string_lossy()).is_none());
        assert!(app.open_tab(&dir.join("missing.vhdx").to_string_lossy()).is_none());
        assert_eq!(app.vols.len(), tabs);
        std::fs::write(dir.join("broken.vhdx"), vec![0x42u8; 70_000]).unwrap();
        app.scan_path(dir.join("broken.vhdx").to_string_lossy().into_owned(), true);
        let b = app.cur;
        settle_scan(&mut app, b);
        assert!(matches!(&app.vols[b].scan, ScanState::Failed(e) if e.starts_with("Not a VHDX image")), "{}", app.vols[b].tree.is_some());
        // a tab of an image closes like a folder's
        app.acts.push(Act::CloseVolume(i));
        app.apply_acts();
        assert!(app.vols[i].hidden && app.vols[i].tree.is_none() && !app.inside_image(&inside));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
