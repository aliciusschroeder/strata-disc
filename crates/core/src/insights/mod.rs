//! Recommendation engine: turns a scanned tree into ranked, explained,
//! hard-link-aware cleanup suggestions and a "what is this?" knowledge base.

pub mod kb;
mod winupdate;

use crate::fmt;
use crate::kind::Kind;
use crate::tree::{flags, Tree, NONE};
use kb::{Group, LocRule, Marker, NameRule, Scope};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use winupdate::{State, Update};

pub use winupdate::RunningWindows;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Safety {
    /// Regenerated automatically by the owning tool; deleting is harmless.
    Safe,
    /// Recreated by reinstalling or rebuilding (a command away).
    Rebuild,
    /// Possibly valuable: look before deleting.
    Review,
    /// Not directly deletable; settings or commands only.
    Info,
}

impl Safety {
    pub fn label(self) -> &'static str {
        match self {
            Safety::Safe => "Safe to clean",
            Safety::Rebuild => "Rebuildable",
            Safety::Review => "Review first",
            Safety::Info => "Good to know",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Category {
    DevArtifacts,
    PackageCaches,
    AiModels,
    AppCaches,
    System,
    Wsl,
    Downloads,
    Installers,
    Duplicates,
    ColdData,
    Growth,
    LargeFiles,
    VirtualMachines,
    Games,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Category::DevArtifacts => "Build artifacts & dependencies",
            Category::PackageCaches => "Package & tool caches",
            Category::AiModels => "AI models & datasets",
            Category::AppCaches => "App & browser caches",
            Category::System => "Windows",
            Category::Wsl => "WSL & Docker",
            Category::Downloads => "Downloads",
            Category::Installers => "Installers",
            Category::Duplicates => "Duplicates",
            Category::ColdData => "Cold data",
            Category::Growth => "Growth",
            Category::LargeFiles => "Large files",
            Category::VirtualMachines => "Virtual machines & emulators",
            Category::Games => "Games",
        }
    }
}

/// How an item is cleaned.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Clean {
    /// Delete the node (file or whole folder).
    Delete,
    /// Delete everything inside the folder, keep the folder.
    Contents,
    /// Delete direct children older than N days.
    OlderThan(u32),
    /// Only a command can clean this properly.
    Command,
    /// Nothing to delete.
    None,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub node: u32,
    /// Bytes deleting this would actually free (hard-link aware).
    pub bytes: u64,
    /// Allocated size as displayed in the tree.
    pub size: u64,
    pub label: String,
    pub note: String,
    /// Last activity (minutes since epoch).
    pub mtime: u32,
    pub selected: bool,
    pub clean: Clean,
    /// Specific command for this item (overrides the group command).
    pub cmd: Option<Cmd>,
    /// Deleting needs administrator rights.
    pub admin: bool,
    /// Bytes inside that are hard links shared with other places (not freed).
    pub shared: u64,
    /// Short name of the item's own clean mode when `alts` offers others ("prune unused").
    #[serde(default)]
    pub mode_label: String,
    /// Other ways to clean this item; see `mode`.
    #[serde(default)]
    pub alts: Vec<Alt>,
    /// Nodes inside the item that cleaning always leaves in place (the
    /// Visual Studio Installer's instance records in its cache folder).
    #[serde(default)]
    pub keep: Vec<u32>,
    /// Duplicates: every copy, in order: the one kept by default (none when
    /// copies inside duplicate folders stand for it), those deleted by default
    /// (`node` is the first), then the copies inside duplicate folders, which
    /// stay. The note reads `<n> copies · <places>`.
    #[serde(default)]
    pub copies: Vec<DupCopy>,
    /// The rule that found it, as the inventory names it (`{local}\\npm-cache`,
    /// `node_modules`); empty for what the analysis finds by itself.
    #[serde(default)]
    pub rule: String,
}

/// One copy of a duplicate item (see `Item::copies`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DupCopy {
    pub node: u32,
    /// The shortest end of its folder's path that tells it from the other
    /// copies ("Downloads", "Documents\\ISOs", "Ubuntu-24.04 isos").
    pub place: String,
    /// Cleaning leaves it by default: the copy kept, one inside a duplicate
    /// folder, one that frees nothing (hard linked elsewhere), or one in or
    /// around a path excluded from insights.
    pub keep: bool,
    /// Inside a copy of a duplicate folder: that folder's card handles it,
    /// so it is listed here but never deleted from here.
    pub inside: bool,
    /// Bytes deleting this copy frees (hard-link aware).
    pub bytes: u64,
}

/// Another way to clean an item, which the user can pick instead of the
/// item's own (e.g. deleting the whole pnpm store instead of pruning it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Alt {
    /// Short name of the mode ("delete entire store").
    pub label: String,
    /// What to expect when picking it.
    pub note: String,
    pub clean: Clean,
    /// The command for `Clean::Command`, in the item's shell.
    pub cmd: Option<Cmd>,
    /// Bytes this mode frees (an upper bound for commands).
    pub bytes: u64,
}

impl Item {
    /// Clean mode `i`: 0 (or any index past the alternatives) is the item's
    /// own (clean, cmd, bytes), 1.. its alternatives in order.
    pub fn mode(&self, i: usize) -> (Clean, Option<Cmd>, u64) {
        match i.checked_sub(1).and_then(|k| self.alts.get(k)) {
            Some(a) => (a.clean.clone(), a.cmd.clone(), a.bytes),
            None => (self.clean.clone(), self.cmd.clone(), self.bytes),
        }
    }

    /// Short name of clean mode `i`; empty for an item without alternatives.
    pub fn mode_name(&self, i: usize) -> &str {
        match i.checked_sub(1).and_then(|k| self.alts.get(k)) {
            Some(a) => &a.label,
            None => &self.mode_label,
        }
    }

    /// The size the item counts with against the size threshold: what cleaning
    /// it frees, or its size on disk where that is unknown (a command without a
    /// known yield, an item kept in place).
    pub fn shown_bytes(&self) -> u64 {
        match self.clean {
            Clean::Command | Clean::None if self.bytes == 0 => self.size,
            _ => self.bytes,
        }
    }

    /// Whether the item is worth suggesting on its own at threshold `min` (`Env::min_bytes`);
    /// smaller ones can be together (see `hide_small`).
    pub fn big_enough(&self, min: u64) -> bool {
        self.shown_bytes() >= min
    }
}

/// Leaves out the items smaller than `min` (`Env::min_bytes`) unless the small ones on their
/// side (`side`: Windows, each distro) add up to it: one 9 MB build folder left over is no
/// suggestion, forty node_modules of 50 MB are 2 GB of one. Returns what it left out, as
/// (node, size counted).
pub fn hide_small<S: Eq + std::hash::Hash>(items: &mut Vec<Item>, min: u64, side: impl Fn(&Item) -> S) -> Vec<(u32, u64)> {
    let sides: Vec<S> = items.iter().map(side).collect();
    let mut small: FxHashMap<&S, u64> = FxHashMap::default();
    for (it, s) in items.iter().zip(&sides) {
        if !it.big_enough(min) {
            *small.entry(s).or_default() += it.shown_bytes();
        }
    }
    let keep: Vec<bool> = items.iter().zip(&sides).map(|(it, s)| it.big_enough(min) || small.get(s).is_some_and(|&b| b >= min)).collect();
    let mut hidden = Vec::new();
    let mut k = keep.into_iter();
    items.retain(|it| {
        let keep = k.next().unwrap_or(true);
        if !keep {
            hidden.push((it.node, it.shown_bytes()));
        }
        keep
    });
    hidden
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cmd {
    /// What the user sees on the button / copies.
    pub text: String,
    /// "powershell" (Windows) or "wsl:<distro>" (Linux shell inside a distro).
    pub shell: String,
    pub admin: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Insight {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub what: String,
    pub how: String,
    pub category: Category,
    pub safety: Safety,
    pub bytes: u64,
    pub items: Vec<Item>,
    /// The card's command: the first of `cmds`.
    pub cmd: Option<Cmd>,
    /// The card's command for every side its items are on (Windows first, then
    /// each distro), each in that side's shell.
    #[serde(default)]
    pub cmds: Vec<Cmd>,
    /// ms-settings: URI or URL with the right switch.
    pub link: Option<(String, String)>,
    /// Ranking score (bytes adjusted by safety).
    pub score: f64,
    /// The WSL distro this card is about; None for Windows cards and for
    /// cards that mix Windows and WSL items.
    #[serde(default)]
    pub distro: Option<String>,
}

impl Insight {
    pub fn selected_bytes(&self) -> u64 {
        self.items.iter().filter(|i| i.selected).map(|i| i.bytes).sum()
    }

    /// Whether the card is worth suggesting at threshold `min` (`Env::min_bytes`):
    /// its items add up to `min` (see `Item::shown_bytes`). "Good to know" cards always are.
    pub fn big_enough(&self, min: u64) -> bool {
        self.safety == Safety::Info || self.items.iter().map(Item::shown_bytes).sum::<u64>() >= min
    }

    /// The title without the " · WSL <distro>" a per-distro card ends with,
    /// for views that show `distro` as a badge.
    pub fn plain_title(&self) -> &str {
        match &self.distro {
            Some(d) => self.title.strip_suffix(format!(" · WSL {d}").as_str()).unwrap_or(&self.title),
            None => &self.title,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WslDistro {
    pub name: String,
    pub vhdx: String,
    pub version: u8,
    pub running: bool,
    pub default: bool,
    pub sparse: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DockerDf {
    pub images: u64,
    pub images_reclaimable: u64,
    pub containers: u64,
    pub containers_reclaimable: u64,
    pub volumes: u64,
    pub volumes_reclaimable: u64,
    pub build_cache: u64,
    pub build_cache_reclaimable: u64,
}

impl DockerDf {
    /// What Docker keeps inside its data disk.
    pub fn total(&self) -> u64 {
        self.images + self.containers + self.volumes + self.build_cache
    }

    /// What pruning everything unused would free.
    pub fn reclaimable(&self) -> u64 {
        self.images_reclaimable + self.containers_reclaimable + self.volumes_reclaimable + self.build_cache_reclaimable
    }
}

#[derive(Clone, Debug, Default)]
pub struct Env {
    pub now: u32,
    pub ram_bytes: u64,
    pub wsl: Vec<WslDistro>,
    pub docker: Option<DockerDf>,
    /// Smallest suggestion worth showing: items below it are left out unless
    /// the small ones on their side of a card add up to it (see `hide_small`),
    /// and so is a card left without items. "Good to know" cards always show in full.
    pub min_bytes: u64,
    /// Windows user profile folder name of the person running the app.
    pub user: Option<String>,
    /// String SID of the person running the app (names their Recycle Bin folder).
    pub user_sid: Option<String>,
    /// The Windows Strata runs on: tells its folder in a scan of part of it,
    /// and which downloaded updates it already has.
    pub windows: Option<RunningWindows>,
    /// Paths (lowercase, as shown) the user excluded from insights.
    pub excluded: Vec<String>,
    /// Large-file threshold.
    pub large_file: u64,
    /// Installed Steam games from the library manifests (read by the app).
    pub games: Vec<Game>,
    /// Whether WSL items get cards of their own or share them with Windows items.
    pub wsl_cards: WslCards,
}

/// How insight cards treat items inside WSL distros.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WslCards {
    /// One card for the Windows items and one per distro (`<id>@wsl:<distro>`).
    #[default]
    Separate,
    /// One card per kind for Windows and WSL items together. Cards about WSL
    /// itself (Category::Wsl) stay one per distro.
    Merged,
}

/// One installed Steam game, from `steamapps/appmanifest_<appid>.acf`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Game {
    /// The library's `steamapps` folder.
    pub library: String,
    pub installdir: String,
    pub appid: u32,
    pub name: String,
    /// Unix seconds; 0 when Steam has not recorded a play.
    pub last_played: i64,
}

const DAY: u32 = 60 * 24;

/// Per-profile template variables (Windows) or home dirs (Linux).
#[derive(Clone, Debug)]
struct Profile {
    /// Node of the home directory.
    home: u32,
    local: Option<u32>,
    roaming: Option<u32>,
    temp: Option<u32>,
    name: String,
}

struct Ctx<'a> {
    t: &'a Tree,
    env: &'a Env,
    windows_root: Option<u32>,
    /// The tree is a scan of the running Windows' folder or of one inside it:
    /// the folders from there down to the tree's root.
    below_windows: Option<Vec<String>>,
    profiles: Vec<Profile>,
    /// For each Linux filesystem root: (fs_root, distro, homes)
    linux: Vec<(u32, String, Vec<Profile>)>,
    claimed: FxHashSet<u32>,
    /// Hugging Face hub caches found anywhere on the volume.
    hubs: Vec<u32>,
    /// Docker Desktop is installed (its distro or data disk exists).
    docker_desktop: bool,
    groups: FxHashMap<&'static str, Vec<Item>>,
    /// Special analyzers' cards, cut per side by `finish` once nested items
    /// are counted, each with what fills in its bytes and summary then.
    extra: Vec<(Insight, Fill<'a>)>,
    /// node -> knowledge reference, for explain()
    pub known: FxHashMap<u32, Known>,
}

/// Fills in what a special card's figures depend on (bytes, summary) from the
/// items it is left with.
type Fill<'a> = Box<dyn Fn(&Ctx<'a>, &mut Insight) + 'a>;

#[derive(Clone, Copy, Debug)]
pub enum Known {
    Loc(usize),
    Name(usize),
}

/// Result of analysis: ranked insights plus a node → rule index.
#[derive(Default, Clone)]
pub struct Analysis {
    pub insights: Vec<Insight>,
    pub known: FxHashMap<u32, Known>,
    pub ms: u64,
    /// Items the size threshold left out (`hide_small`), and what they hold.
    pub hidden: (usize, u64),
    /// Those items as (node, size counted), each once (`add_hidden`).
    pub hidden_items: Vec<(u32, u64)>,
}

impl Analysis {
    /// Adds items the size threshold left out to `hidden`. An item hidden by
    /// two cards counts once, one inside another hidden item is in its size already.
    pub fn add_hidden(&mut self, t: &Tree, more: impl IntoIterator<Item = (u32, u64)>) {
        let mut hidden = std::mem::take(&mut self.hidden_items);
        hidden.extend(more);
        hidden.sort_unstable();
        hidden.dedup_by_key(|h| h.0);
        let set: FxHashSet<u32> = hidden.iter().map(|h| h.0).collect();
        hidden.retain(|h| !t.ancestors(h.0).any(|a| set.contains(&a)));
        self.hidden = (hidden.len(), hidden.iter().map(|h| h.1).sum());
        self.hidden_items = hidden;
    }
}

/// Makes an analysis one that only informs: nothing in it can be ticked,
/// cleaned or run. For what is out of reach from this PC (the inside of a
/// disk image): the cards still say what is there and how large it is. A
/// Linux volume in an image is no WSL distro, so its cards are not named after one.
pub fn inform_only(a: &mut Analysis) {
    for ins in &mut a.insights {
        if let Some(d) = ins.distro.take() {
            if let Some(plain) = ins.title.strip_suffix(format!(" \u{b7} WSL {d}").as_str()) {
                ins.title = plain.to_string();
            }
        }
        ins.cmd = None;
        ins.cmds.clear();
        ins.link = None;
        for it in &mut ins.items {
            it.selected = false;
            it.clean = Clean::None;
            it.cmd = None;
            it.admin = false;
            it.alts.clear();
            it.mode_label.clear();
        }
    }
}

pub fn analyze(t: &Tree, env: &Env) -> Analysis {
    let t0 = std::time::Instant::now();
    let mut cx = Ctx::new(t, env);
    cx.discover();
    cx.location_rules();
    cx.name_rules();
    cx.special();
    let mut out = cx.finish();
    out.ms = t0.elapsed().as_millis() as u64;
    out
}

fn lower(s: &str) -> String {
    s.to_ascii_lowercase()
}

/// Whether `path` (lowercase) is one of the `excluded` paths (lowercase, as
/// `Env::excluded`) or inside one: "…\\web" does not exclude "…\\webapp".
pub fn is_excluded(path: &str, excluded: &[String]) -> bool {
    excluded.iter().any(|e| {
        let e = e.trim_end_matches(['\\', '/']);
        path.starts_with(e) && path[e.len()..].chars().next().is_none_or(|c| c == '\\' || c == '/')
    })
}

fn trim_sep(p: &str) -> &str {
    p.trim_end_matches(['\\', '/'])
}

/// Whether two Windows paths are the same folder.
fn same_path(a: &str, b: &str) -> bool {
    trim_sep(a).eq_ignore_ascii_case(trim_sep(b))
}

/// The folders from `dir` down to `path`: none when they are the same, None
/// when `path` is not in `dir`.
fn path_below(path: &str, dir: &str) -> Option<Vec<String>> {
    let (path, dir) = (trim_sep(path), trim_sep(dir));
    let rest = path.get(dir.len()..).filter(|_| !dir.is_empty() && path[..dir.len()].eq_ignore_ascii_case(dir))?;
    (rest.is_empty() || rest.starts_with('\\')).then(|| rest.split('\\').filter(|c| !c.is_empty()).map(str::to_string).collect())
}

/// Simple glob for one path component: '*' matches any run of characters.
pub fn glob_match(pat: &str, name: &str) -> bool {
    let p = pat.as_bytes();
    let n = name.as_bytes();
    let (mut pi, mut ni, mut star, mut mark) = (0usize, 0usize, usize::MAX, 0usize);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&n[ni])) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = pi;
            mark = ni;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

impl<'a> Ctx<'a> {
    fn new(t: &'a Tree, env: &'a Env) -> Ctx<'a> {
        Ctx {
            t,
            env,
            windows_root: None,
            below_windows: None,
            profiles: Vec::new(),
            linux: Vec::new(),
            claimed: FxHashSet::default(),
            hubs: Vec::new(),
            docker_desktop: env.wsl.iter().any(|d| d.name.eq_ignore_ascii_case("docker-desktop")),
            groups: FxHashMap::default(),
            extra: Vec::new(),
            known: FxHashMap::default(),
        }
    }

    fn live(&self, id: u32) -> bool {
        self.t.node(id).flags & (flags::DELETED | flags::VIRTUAL) == 0
    }

    fn excluded(&self, id: u32) -> bool {
        if self.env.excluded.is_empty() {
            return false;
        }
        // a virtual row (a WSL disk's unused space) goes with the node it belongs to
        let id = if self.t.node(id).flags & flags::VIRTUAL != 0 { self.t.parent(id).unwrap_or(id) } else { id };
        is_excluded(&lower(&self.t.path(id)), &self.env.excluded)
    }

    /// Finds Windows profiles and Linux homes.
    fn discover(&mut self) {
        let t = self.t;
        if !t.info.linux {
            if let Some(w) = t.find_child_ci(t.root, "Windows") {
                if t.find_child_ci(w, "System32").is_some() {
                    self.windows_root = Some(w);
                }
            }
            if self.windows_root.is_none() {
                self.below_windows = self.env.windows.as_ref().and_then(|w| path_below(&t.info.root_path, &w.dir));
            }
            if let Some(users) = t.find_child_ci(t.root, "Users") {
                for &u in t.children(users) {
                    let nm = t.name(u);
                    let ln = lower(nm);
                    if !t.is_dir(u) || matches!(ln.as_str(), "public" | "default" | "default user" | "all users") {
                        continue;
                    }
                    let appdata = t.find_child_ci(u, "AppData");
                    let local = appdata.and_then(|a| t.find_child_ci(a, "Local"));
                    let roaming = appdata.and_then(|a| t.find_child_ci(a, "Roaming"));
                    let temp = local.and_then(|l| t.find_child_ci(l, "Temp"));
                    if appdata.is_none() && t.node(u).alloc < (1 << 20) {
                        continue;
                    }
                    self.profiles.push(Profile { home: u, local, roaming, temp, name: nm.to_string() });
                }
                // the current user first
                if let Some(me) = &self.env.user {
                    self.profiles.sort_by_key(|p| !p.name.eq_ignore_ascii_case(me));
                }
            }
        }
        // Linux roots: native Linux tree or grafted disks
        let mut roots: Vec<(u32, String)> = Vec::new();
        if t.info.linux {
            roots.push((t.root, t.info.label.clone()));
        }
        for g in &t.grafts {
            roots.push((g.fs_root, g.distro.clone()));
        }
        for (r, distro) in roots {
            let mut homes = Vec::new();
            if let Some(h) = t.find_child_exact(r, "home") {
                for &u in t.children(h) {
                    if t.is_dir(u) {
                        homes.push(Profile { home: u, local: None, roaming: None, temp: None, name: t.name(u).to_string() });
                    }
                }
            }
            if let Some(rt) = t.find_child_exact(r, "root") {
                homes.push(Profile { home: rt, local: None, roaming: None, temp: None, name: "root".into() });
            }
            self.linux.push((r, distro, homes));
        }
    }

    /// Resolves a template to nodes; supports '*' components.
    fn resolve_template(&self, tpl: &str, scope: Scope) -> Vec<(u32, Option<String>)> {
        self.resolve_template_star(tpl, scope).into_iter().map(|(n, w, _)| (n, w)).collect()
    }

    /// Like `resolve_template`, also returning the name matched by the first wildcard.
    fn resolve_template_star(&self, tpl: &str, scope: Scope) -> Vec<(u32, Option<String>, Option<String>)> {
        let t = self.t;
        let mut starts: Vec<(u32, Option<String>)> = Vec::new();
        let (head, mut rest) = match tpl.find(['\\', '/']) {
            Some(i) => (&tpl[..i], &tpl[i + 1..]),
            None => (tpl, ""),
        };
        match (scope, head) {
            (Scope::Windows, "{home}") => starts.extend(self.profiles.iter().map(|p| (p.home, Some(p.name.clone())))),
            (Scope::Windows, "{local}") => starts.extend(self.profiles.iter().filter_map(|p| p.local.map(|l| (l, Some(p.name.clone()))))),
            (Scope::Windows, "{roaming}") => starts.extend(self.profiles.iter().filter_map(|p| p.roaming.map(|l| (l, Some(p.name.clone()))))),
            (Scope::Windows, "{temp}") => starts.extend(self.profiles.iter().filter_map(|p| p.temp.map(|l| (l, Some(p.name.clone()))))),
            (Scope::Windows, "{windir}") => {
                if let Some(w) = self.windows_root {
                    starts.push((w, None));
                } else if let Some(below) = &self.below_windows {
                    // the template's folders above the tree's root are in the root's own path
                    for b in below {
                        let (c, r) = rest.split_once('\\').unwrap_or((rest, ""));
                        if c.is_empty() || !glob_match(c, b) {
                            return Vec::new();
                        }
                        rest = r;
                    }
                    let star = below.iter().zip(tpl.split('\\').skip(1)).find(|(_, c)| c.contains('*')).map(|(b, _)| b.clone());
                    return self.descend(vec![(t.root, None, star)], rest);
                }
            }
            (Scope::Windows, "{pd}") => {
                if self.windows_root.is_some() {
                    if let Some(p) = t.find_child_ci(t.root, "ProgramData") {
                        starts.push((p, None));
                    }
                }
            }
            (Scope::Windows, "{sys}") => {
                if self.windows_root.is_some() {
                    starts.push((t.root, None));
                }
            }
            (Scope::Windows, "{root}") => {
                if !t.info.linux {
                    starts.push((t.root, None));
                }
            }
            (Scope::Windows, "{pf}") => {
                if let Some(p) = t.find_child_ci(t.root, "Program Files") {
                    starts.push((p, None));
                }
            }
            (Scope::Linux, "~") => {
                let many = self.linux.len() > 1;
                for (_, distro, homes) in &self.linux {
                    let users = homes.iter().filter(|h| h.name != "root").count() > 1;
                    starts.extend(homes.iter().map(|h| {
                        let who = match (many, users) {
                            (true, true) => format!("WSL {distro} · {}", h.name),
                            (true, false) => format!("WSL {distro}"),
                            (false, true) => h.name.clone(),
                            (false, false) => String::new(),
                        };
                        (h.home, Some(who))
                    }));
                }
            }
            (Scope::Linux, "") => {
                let many = self.linux.len() > 1;
                for (r, distro, _) in &self.linux {
                    starts.push((*r, Some(if many { format!("WSL {distro}") } else { String::new() })));
                }
            }
            _ => return Vec::new(),
        }
        self.descend(starts.into_iter().map(|(n, w)| (n, w, None)).collect(), rest)
    }

    /// The nodes the path `rest` ('*' components allowed) leads to from each of
    /// `cur`: (node, whose it is, what the first wildcard matched).
    fn descend(&self, mut cur: Vec<(u32, Option<String>, Option<String>)>, rest: &str) -> Vec<(u32, Option<String>, Option<String>)> {
        let t = self.t;
        let comps: Vec<&str> = rest.split(['\\', '/']).filter(|c| !c.is_empty()).collect();
        for c in comps {
            let mut next = Vec::new();
            for (n, who, star) in cur {
                if c.contains('*') || c.contains('?') {
                    for &ch in t.children(n) {
                        if self.live(ch) && glob_match(c, t.name(ch)) {
                            let st = star.clone().or_else(|| Some(t.name(ch).to_string()));
                            next.push((ch, who.clone(), st));
                        }
                    }
                } else if let Some(ch) = t.find_child_ci(n, c) {
                    next.push((ch, who, star));
                }
            }
            cur = next;
            if cur.is_empty() {
                break;
            }
        }
        cur
    }

    /// Bytes cleaning `node` this way frees (an upper bound for commands).
    fn freed(&self, node: u32, clean: &Clean) -> u64 {
        let t = self.t;
        match clean {
            Clean::OlderThan(days) => older_than(t, node, *days, self.env.now).into_iter().map(|c| t.exclusive_alloc(c)).sum(),
            Clean::None => 0,
            _ => t.exclusive_alloc(node),
        }
    }

    fn item(&self, node: u32, clean: Clean, label: String, note: String, selected: bool) -> Item {
        let nd = self.t.node(node);
        let bytes = self.freed(node, &clean);
        let shared = match clean {
            Clean::Delete | Clean::Contents => nd.alloc.saturating_sub(bytes),
            _ => 0,
        };
        Item {
            node,
            bytes,
            size: nd.alloc,
            label,
            note,
            mtime: nd.mtime,
            selected,
            clean,
            cmd: None,
            admin: false,
            shared,
            mode_label: String::new(),
            alts: Vec::new(),
            keep: Vec::new(),
            copies: Vec::new(),
            rule: String::new(),
        }
    }

    fn location_rules(&mut self) {
        for (ri, r) in kb::LOCATIONS.iter().enumerate() {
            if r.scope == Scope::Linux && self.linux.is_empty() {
                continue;
            }
            if r.scope == Scope::Windows && (self.t.info.linux) {
                continue;
            }
            let hits = self.resolve_template_star(r.path, r.scope);
            for (node, who, star) in hits {
                if !self.live(node) || self.claimed.contains(&node) || self.excluded(node) {
                    continue;
                }
                if r.group == "user-scratch" && !scratch_name(self.t.name(node)) {
                    continue;
                }
                self.known.entry(node).or_insert(Known::Loc(ri));
                if r.group.is_empty() {
                    continue; // knowledge only
                }
                let updates = if r.path == kb::UPDATE_DOWNLOADS { self.downloaded_updates(node) } else { Vec::new() };
                // the folder a tab was opened on is no item of that tab, what is in it can be
                if node != self.t.root {
                    let mut it = self.loc_item(r, node, who, star);
                    if it.bytes == 0 && it.size == 0 {
                        continue;
                    }
                    self.keep_pending(&mut it, &updates);
                    self.claim(node);
                    self.groups.entry(r.group).or_default().push(it);
                }
                for u in updates.iter().filter(|u| u.state == State::Installed) {
                    if self.excluded(u.node) {
                        continue;
                    }
                    let (build, revision) = u.version;
                    let mut note = u.kbs.join(", ");
                    if !note.is_empty() {
                        note.push_str(" \u{b7} ");
                    }
                    note.push_str("already installed");
                    let mut it = self.item(u.node, Clean::Delete, format!("Installed update {build}.{revision}"), note, true);
                    it.admin = r.admin;
                    self.claim(u.node);
                    self.groups.entry(r.group).or_default().push(it);
                }
            }
        }
    }

    /// The cumulative updates in Windows Update's download folder; none on
    /// another Windows' drive, whose updates this one's version says nothing about.
    fn downloaded_updates(&self, dir: u32) -> Vec<Update> {
        let running = |w: &&RunningWindows| match self.windows_root {
            Some(r) => same_path(&self.t.path(r), &w.dir),
            None => self.below_windows.is_some(),
        };
        self.env.windows.as_ref().filter(running).map(|w| winupdate::updates(self.t, dir, w)).unwrap_or_default()
    }

    /// Makes cleaning the download folder `it` go around the updates Windows has yet to install.
    fn keep_pending(&self, it: &mut Item, updates: &[Update]) {
        for u in updates.iter().filter(|u| u.state == State::Pending) {
            it.keep.push(u.node);
            it.bytes = it.bytes.saturating_sub(self.t.exclusive_alloc(u.node));
            let keeps = format!("keeps update {}.{}, not installed yet", u.version.0, u.version.1);
            it.note = if it.note.is_empty() { keeps } else { format!("{} \u{b7} {keeps}", it.note) };
        }
    }

    fn loc_item(&self, r: &LocRule, node: u32, who: Option<String>, star: Option<String>) -> Item {
        let label = if r.label.contains('{') {
            fill_label(r.label, star.as_deref(), self.t.name(node))
        } else if !r.label.is_empty() {
            r.label.to_string()
        } else if r.path.contains('*') {
            let nm = self.t.name(node);
            match star {
                Some(st) if st != nm => format!("{st} \u{203a} {nm}"),
                _ => nm.to_string(),
            }
        } else {
            self.t.name(node).to_string()
        };
        let mut note = String::new();
        if let Some(w) = who {
            if r.scope == Scope::Linux || self.profiles.len() > 1 {
                note = w;
            }
        }
        let idle_days = self.env.now.saturating_sub(self.t.node(node).mtime) / DAY;
        let selected = match r.safety {
            Safety::Safe => r.clean != Clean::None,
            Safety::Rebuild => idle_days >= 60,
            _ => false,
        };
        let mut it = self.item(node, r.clean.clone(), label, note, selected);
        it.admin = r.admin;
        it.rule = r.path.to_string();
        // commands name the item's own location, quoted for their shell
        let linux = r.scope == Scope::Linux;
        let shell = if linux { format!("wsl:{}", self.distro_of(node).unwrap_or_default()) } else { "powershell".to_string() };
        let path = if linux { self.t.linux_path(node).unwrap_or_default() } else { self.t.path(node) };
        let vals = [("name", self.t.name(node)), ("path", path.as_str()), ("envpath", path.as_str())];
        let cmd = |c: &str| fill_cmd(c, linux, &vals).map(|text| Cmd { text, shell: shell.clone(), admin: r.admin });
        // only a command that cleans is kept: on other rules `cmd` names the tool's own equivalent
        let mut withheld = false;
        if r.clean == Clean::Command {
            if let Some(c) = r.cmd.filter(|c| !c.is_empty()) {
                it.cmd = cmd(c);
                withheld = it.cmd.is_none();
            }
        }
        if withheld {
            // a location the shell could misread: nothing runs for it
            (it.clean, it.bytes, it.selected) = (Clean::None, 0, false);
            it.note = if it.note.is_empty() { "no command for this location".into() } else { format!("{} · no command for this location", it.note) };
        }
        it.alts = r
            .alts
            .iter()
            .filter_map(|a| {
                // an alternative whose command cannot be built is not offered
                let c = match a.cmd {
                    Some(c) if a.clean == Clean::Command => Some(cmd(c)?),
                    _ => None,
                };
                Some(Alt { label: a.label.to_string(), note: a.note.to_string(), clean: a.clean.clone(), cmd: c, bytes: self.freed(node, &a.clean) })
            })
            .collect();
        if !it.alts.is_empty() {
            it.mode_label = if withheld { "no command for this location".into() } else { r.mode.to_string() };
        }
        // children that always stay, whether excluded from insights or tiny:
        // the cleanup goes around them and the item does not count them
        it.keep = r.keep.iter().filter_map(|k| self.t.find_child_ci(node, k)).filter(|&c| self.live(c)).collect();
        let mut names: Vec<&str> = it.keep.iter().map(|&c| self.t.name(c)).collect();
        let newest: Vec<u32> = r.keep_newest.iter().filter_map(|g| self.newest_file(node, g)).filter(|c| !it.keep.contains(c)).collect();
        if !newest.is_empty() {
            names.push("the newest");
            it.keep.extend(newest);
        }
        if !it.keep.is_empty() {
            let kept: u64 = it.keep.iter().map(|&c| self.t.exclusive_alloc(c)).sum();
            let sweeps = |c: &Clean| matches!(c, Clean::Delete | Clean::Contents);
            if sweeps(&it.clean) {
                it.bytes = it.bytes.saturating_sub(kept);
            }
            for a in it.alts.iter_mut().filter(|a| sweeps(&a.clean)) {
                a.bytes = a.bytes.saturating_sub(kept);
            }
            let keeps = format!("keeps {}", names.join(", "));
            it.note = if it.note.is_empty() { keeps } else { format!("{} · {keeps}", it.note) };
        }
        it
    }

    /// The newest file directly in `dir` that matches `glob`. Times are whole
    /// minutes, so files of the same minute go by name, which holds the time
    /// a trace was started.
    fn newest_file(&self, dir: u32, glob: &str) -> Option<u32> {
        let t = self.t;
        let files = t.children(dir).iter().copied().filter(|&c| !t.is_dir(c) && self.live(c) && glob_match(glob, t.name(c)));
        files.max_by_key(|&c| (t.node(c).mtime, t.name_bytes(c)))
    }

    /// Which side of the machine an item is on: None on Windows, the distro
    /// inside WSL. The unused space trapped in a WSL disk is the .vhdx file's,
    /// so it counts as Windows space.
    fn side(&self, node: u32) -> Option<String> {
        if self.t.node(node).flags & flags::SLACK != 0 {
            return None;
        }
        self.distro_of(node)
    }

    fn distro_of(&self, node: u32) -> Option<String> {
        if self.t.info.linux {
            return Some(self.t.info.label.clone());
        }
        self.t.graft_of(node).map(|g| g.distro.clone())
    }

    fn claim(&mut self, node: u32) {
        self.claimed.insert(node);
    }

    fn is_claimed_or_inside(&self, node: u32) -> bool {
        if self.claimed.is_empty() {
            return false;
        }
        let mut cur = Some(node);
        while let Some(c) = cur {
            if self.claimed.contains(&c) {
                return true;
            }
            cur = self.t.parent(c);
        }
        false
    }

    fn has_sibling(&self, dir: u32, names: &[&str]) -> bool {
        let Some(p) = self.t.parent(dir) else { return false };
        self.t.children(p).iter().any(|&c| names.iter().any(|n| self.t.name(c).eq_ignore_ascii_case(n)))
    }

    fn has_sibling_ext(&self, dir: u32, exts: &[&str]) -> bool {
        let Some(p) = self.t.parent(dir) else { return false };
        self.t.children(p).iter().any(|&c| {
            let nm = self.t.name(c);
            exts.iter().any(|e| nm.len() > e.len() && nm[nm.len() - e.len()..].eq_ignore_ascii_case(e))
        })
    }

    fn has_child(&self, dir: u32, names: &[&str]) -> bool {
        self.t.children(dir).iter().any(|&c| names.iter().any(|n| glob_match(n, self.t.name(c))))
    }

    fn marker_ok(&self, dir: u32, m: &Marker) -> bool {
        match m {
            Marker::None => true,
            Marker::Sibling(n) => self.has_sibling(dir, n),
            Marker::SiblingExt(e) => self.has_sibling_ext(dir, e),
            Marker::Child(n) => self.has_child(dir, n),
            Marker::SiblingOrChild(s, c) => self.has_sibling(dir, s) || self.has_child(dir, c),
            Marker::SiblingAndChild(s, c) => self.has_sibling(dir, s) && self.has_child(dir, c),
            Marker::Parent(n) => self.t.parent(dir).map(|p| n.iter().any(|x| self.t.name(p).eq_ignore_ascii_case(x))).unwrap_or(false),
            Marker::ParentWithSibling(n, s) => self.t.parent(dir).map(|p| n.iter().any(|x| self.t.name(p).eq_ignore_ascii_case(x)) && self.has_sibling(p, s)).unwrap_or(false),
        }
    }

    /// Project activity: newest file in the project outside artifact folders.
    fn project_activity(&self, artifact: u32) -> u32 {
        let t = self.t;
        let Some(p) = t.parent(artifact) else { return t.node(artifact).mtime };
        let mut m = 0u32;
        for &c in t.children(p) {
            if c == artifact {
                continue;
            }
            let ln = lower(t.name(c));
            if kb::ARTIFACT_NAMES.contains(&ln.as_str()) {
                continue;
            }
            m = m.max(t.node(c).mtime);
        }
        if m == 0 {
            t.node(artifact).mtime
        } else {
            m
        }
    }

    /// Folders the name rules never look into: the OS, installed programs,
    /// global package installs and editor extensions, where a matching name
    /// (node_modules next to package.json, __pycache__…) belongs to software
    /// that would break if it were deleted.
    fn no_descend(&self) -> FxHashSet<u32> {
        let t = self.t;
        let mut skip = FxHashSet::default();
        if !t.info.linux {
            for n in [
                "Windows",
                "Program Files",
                "Program Files (x86)",
                "ProgramData",
                "$Recycle.Bin",
                "System Volume Information",
                "Recovery",
                "$WinREAgent",
                "Windows.old",
                "$Windows.~BT",
                "$Windows.~WS",
            ] {
                if let Some(c) = t.find_child_ci(t.root, n) {
                    skip.insert(c);
                }
            }
            for p in &self.profiles {
                for rel in [
                    &["AppData", "Local", "Programs"][..],
                    &["AppData", "Local", "Microsoft"],
                    &["AppData", "Local", "nvm"],
                    &["AppData", "Local", "Volta"],
                    &["AppData", "Local", "pnpm"],
                    &["AppData", "Local", "JetBrains"],
                    &["AppData", "Roaming", "npm"],
                    &["AppData", "Roaming", "nvm"],
                    &[".vscode", "extensions"],
                    &[".vscode-insiders", "extensions"],
                    &[".cursor", "extensions"],
                    &[".windsurf", "extensions"],
                    &[".antigravity", "extensions"],
                    &["scoop", "apps"],
                    &[".rustup"],
                    &[".nvm"],
                    &[".volta"],
                    &[".bun", "install", "global"],
                    &[".pyenv"],
                ] {
                    if let Some(n) = t.resolve_from(p.home, rel) {
                        skip.insert(n);
                    }
                }
            }
        }
        for (root, _, homes) in &self.linux {
            for n in ["usr", "lib", "lib32", "lib64", "bin", "sbin", "snap", "boot", "etc", "proc", "sys", "dev", "run", "opt", "mnt", "srv"] {
                if let Some(c) = t.find_child_exact(*root, n) {
                    skip.insert(c);
                }
            }
            if let Some(c) = t.resolve_from(*root, &["var", "lib"]) {
                skip.insert(c);
            }
            for h in homes {
                for rel in [
                    &[".nvm"][..],
                    &[".npm-global"],
                    &[".local", "lib"],
                    &[".local", "share", "pnpm", "global"],
                    &[".local", "share", "JetBrains"],
                    &[".bun", "install", "global"],
                    &[".vscode-server", "extensions"],
                    &[".vscode-server-insiders", "extensions"],
                    &[".cursor-server"],
                    &[".windsurf-server"],
                    &[".rustup"],
                    &[".pyenv"],
                    &[".volta"],
                    &[".deno"],
                ] {
                    if let Some(n) = t.resolve_from(h.home, rel) {
                        skip.insert(n);
                    }
                }
            }
        }
        skip
    }

    fn name_rules(&mut self) {
        let t = self.t;
        let mut by_name: FxHashMap<&'static str, Vec<usize>> = FxHashMap::default();
        for (i, r) in kb::NAMES.iter().enumerate() {
            for n in r.names {
                by_name.entry(n).or_default().push(i);
            }
        }
        let venv_rule = kb::NAMES.iter().position(|r| r.group == "python-venv");
        let skip = self.no_descend();
        // iterative DFS over directories (and virtual disks with a grafted filesystem)
        let mut stack: Vec<u32> = vec![t.root];
        let mut lname = String::with_capacity(64);
        while let Some(d) = stack.pop() {
            let nd = t.node(d);
            if nd.flags & (flags::DELETED | flags::MOUNT) != 0 {
                continue;
            }
            for &c in t.children(d) {
                let cn = t.node(c);
                let container = cn.flags & flags::CONTAINER != 0;
                if (!cn.is_dir() && !container) || cn.flags & (flags::DELETED | flags::REPARSE | flags::VIRTUAL) != 0 {
                    continue;
                }
                if skip.contains(&c) || self.claimed.contains(&c) {
                    continue;
                }
                if container {
                    stack.push(c);
                    continue;
                }
                lname.clear();
                lname.push_str(t.name(c));
                lname.make_ascii_lowercase();
                // Hugging Face hub anywhere (HF_HOME / HF_HUB_CACHE moved to another drive)
                if is_hf_hub(t, c) {
                    self.hubs.push(c);
                    continue;
                }
                let mut matched = false;
                let mut rules: Vec<usize> = by_name.get(lname.as_str()).cloned().unwrap_or_default();
                if rules.is_empty() {
                    if let Some(v) = venv_rule {
                        if cn.child_count > 0 && t.children(c).iter().any(|&k| t.name_bytes(k).eq_ignore_ascii_case(b"pyvenv.cfg")) {
                            rules.push(v);
                        }
                    }
                }
                for ri in rules {
                    let r = &kb::NAMES[ri];
                    let marker_ok = if r.group == "python-venv" { self.has_child(c, &["pyvenv.cfg"]) } else { self.marker_ok(c, &r.marker) };
                    if !marker_ok {
                        continue;
                    }
                    if self.excluded(c) {
                        matched = true;
                        break;
                    }
                    self.known.entry(c).or_insert(Known::Name(ri));
                    if cn.alloc < r.min_item {
                        // too small to report; keep looking inside
                        break;
                    }
                    let it = self.name_item(r, c);
                    self.groups.entry(r.group).or_default().push(it);
                    self.claimed.insert(c);
                    matched = true;
                    break;
                }
                if !matched && cn.child_count > 0 {
                    stack.push(c);
                }
            }
        }
    }

    fn name_item(&self, r: &NameRule, node: u32) -> Item {
        let t = self.t;
        let act = if r.project { self.project_activity(node) } else { t.node(node).mtime };
        let idle_days = self.env.now.saturating_sub(act) / DAY;
        let project = t.parent(node).map(|p| t.name(p).to_string()).unwrap_or_default();
        let label = if r.project { project } else { t.name(node).to_string() };
        let note = if act == 0 {
            String::new()
        } else if r.project {
            format!("project touched {}", fmt::age(act, self.env.now))
        } else {
            format!("modified {}", fmt::age(act, self.env.now))
        };
        let selected = match r.safety {
            Safety::Safe => true,
            Safety::Rebuild => idle_days >= 60,
            _ => false,
        };
        let mut it = self.item(node, r.clean.clone(), label, note, selected);
        it.mtime = act;
        it.rule = r.names.join(" ");
        it
    }

    /// Removes bytes of items nested inside other items from the outer item,
    /// so totals never double count (e.g. a node_modules inside a scratch folder).
    fn dedupe_nested(&mut self) {
        let t = self.t;
        let mut idx: FxHashMap<u32, (u8, usize, usize)> = FxHashMap::default();
        let mut keys: Vec<&'static str> = self.groups.keys().copied().collect();
        keys.sort();
        for (gi, k) in keys.iter().enumerate() {
            for (ii, it) in self.groups[k].iter().enumerate() {
                idx.entry(it.node).or_insert((0, gi, ii));
            }
        }
        for (ei, (ins, _)) in self.extra.iter().enumerate() {
            if ins.category == Category::LargeFiles {
                continue;
            }
            for (ii, it) in ins.items.iter().enumerate() {
                idx.entry(it.node).or_insert((1, ei, ii));
            }
        }
        // every clean mode of the outer item that sweeps the inner one counts it out
        let now = self.env.now;
        let sweeps = |c: &Clean, mtime: u32| match c {
            Clean::Delete | Clean::Contents => true,
            Clean::OlderThan(days) => mtime < now.saturating_sub(days * DAY),
            _ => false,
        };
        // (outer item, bytes, mtime of the outer's child the inner item sits in)
        let mut deductions: Vec<((u8, usize, usize), u64, u32)> = Vec::new();
        for (&node, &loc) in &idx {
            // the nearest item around this one first: most items have none
            let mut prev = node;
            let mut cur = t.parent(node);
            let outer = loop {
                let Some(a) = cur else { break None };
                if let Some(&o) = idx.get(&a) {
                    break Some(o);
                }
                prev = a;
                cur = t.parent(a);
            };
            let Some(outer) = outer else { continue };
            let mtime = t.node(prev).mtime;
            let Some(oi) = self.item_at(&keys, outer) else { continue };
            if !sweeps(&oi.clean, mtime) && !oi.alts.iter().any(|a| sweeps(&a.clean, mtime)) {
                continue;
            }
            let Some(i) = self.item_at(&keys, loc) else { continue };
            // a kept item (nothing to clean) stays behind when the folder around it is
            // swept; its size takes a walk of the subtree when it has hard links
            let mut bytes = if i.clean == Clean::None && i.bytes == 0 { t.exclusive_alloc(i.node) } else { i.bytes };
            // so does what a listed item always keeps (one with less to free is dropped, see finish)
            if bytes >= 1 << 20 {
                bytes += i.keep.iter().map(|&c| t.exclusive_alloc(c)).sum::<u64>();
            }
            if bytes > 0 {
                deductions.push((outer, bytes, mtime));
            }
        }
        for (loc, b, mtime) in deductions {
            let it = match loc.0 {
                0 => self.groups.get_mut(keys[loc.1]).and_then(|v| v.get_mut(loc.2)),
                _ => self.extra.get_mut(loc.1).and_then(|i| i.0.items.get_mut(loc.2)),
            };
            if let Some(it) = it {
                if sweeps(&it.clean, mtime) {
                    it.bytes = it.bytes.saturating_sub(b);
                }
                for a in it.alts.iter_mut().filter(|a| sweeps(&a.clean, mtime)) {
                    a.bytes = a.bytes.saturating_sub(b);
                }
            }
        }
        for (ins, _) in self.extra.iter_mut() {
            if ins.category != Category::LargeFiles && ins.items.iter().all(|i| i.clean != Clean::Command) {
                let sel: u64 = ins.items.iter().filter(|i| i.selected).map(|i| i.bytes).sum();
                let all: u64 = ins.items.iter().map(|i| i.bytes).sum();
                if ins.bytes > 0 {
                    let _ = sel;
                    ins.bytes = all;
                }
            }
        }
    }

    fn item_at(&self, keys: &[&'static str], loc: (u8, usize, usize)) -> Option<&Item> {
        match loc.0 {
            0 => self.groups.get(keys[loc.1]).and_then(|v| v.get(loc.2)),
            _ => self.extra.get(loc.1).and_then(|i| i.0.items.get(loc.2)),
        }
    }

    fn finish(mut self) -> Analysis {
        // items below the size threshold are left out before nested sizes are
        // counted, so the folder around a hidden one still counts it
        let min = self.env.min_bytes;
        let mut hidden: Vec<(u32, u64)> = Vec::new();
        let mut groups = std::mem::take(&mut self.groups);
        for (gid, items) in groups.iter_mut() {
            if kb::GROUPS.iter().any(|g| g.id == *gid && g.safety != Safety::Info) {
                hidden.extend(hide_small(items, min, |i| self.side(i.node)));
            }
        }
        self.groups = groups;
        let mut extra = std::mem::take(&mut self.extra);
        for (ins, _) in extra.iter_mut().filter(|(i, _)| i.safety != Safety::Info) {
            hidden.extend(hide_small(&mut ins.items, min, |i| self.side(i.node)));
        }
        self.extra = extra;
        self.dedupe_nested();
        let mut out: Vec<Insight> = Vec::new();
        let groups = std::mem::take(&mut self.groups);
        for (gid, mut items) in groups {
            let Some(g) = kb::GROUPS.iter().find(|g| g.id == gid) else { continue };
            // a folder already emptied leaves only its own few KB behind
            items.retain(|i| i.size > 0 && (matches!(i.clean, Clean::None | Clean::Command) || i.bytes >= 1 << 20));
            if items.is_empty() {
                continue;
            }
            items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(b.size.cmp(&a.size)));
            let mut ins = Insight {
                id: g.id.to_string(),
                title: g.title.to_string(),
                summary: String::new(),
                what: g.what.to_string(),
                how: g.how.to_string(),
                category: g.cat,
                safety: g.safety,
                bytes: 0,
                items,
                cmd: g.cmd.map(|c| Cmd { text: c.to_string(), shell: g.shell.to_string(), admin: g.admin }),
                cmds: Vec::new(),
                link: g.link.map(|(a, b)| (a.to_string(), b.to_string())),
                score: 0.0,
                distro: None,
            };
            if gid == "docker-linux" && self.docker_desktop {
                // With Docker Desktop's WSL integration the distro's `docker` talks to
                // Docker Desktop, so /var/lib/docker belongs to a separate engine.
                ins.title = "Leftover Docker Engine data".into();
                ins.what = "Data of a Docker Engine installed inside the distro. Docker Desktop is installed too, and the `docker` command in WSL talks to Docker Desktop, so this engine is usually a leftover.".into();
                ins.how = "Check with `systemctl is-active docker`. If it is inactive: `apt purge docker-ce docker-ce-cli containerd.io`, then delete /var/lib/docker and /var/lib/containerd. Running `docker system prune` here would prune Docker Desktop instead.".into();
                ins.cmd = None;
                for it in ins.items.iter_mut() {
                    it.cmd = None;
                    it.clean = Clean::Delete;
                    it.selected = false;
                    it.note = "only if the engine above is not in use".into();
                }
            }
            // again: the items nested in an item can have taken it below the threshold
            if ins.safety != Safety::Info {
                hidden.extend(hide_small(&mut ins.items, min, |i| self.side(i.node)));
                if ins.items.is_empty() {
                    continue;
                }
            }
            for mut p in self.split(ins) {
                p.bytes = p.items.iter().map(|i| i.bytes).sum();
                p.summary = group_summary(g, &p.items, self.env.now);
                out.push(p);
            }
        }
        for (mut ins, fill) in std::mem::take(&mut self.extra) {
            if ins.safety != Safety::Info {
                hidden.extend(hide_small(&mut ins.items, min, |i| self.side(i.node)));
                if ins.items.is_empty() {
                    continue;
                }
            }
            for mut p in self.split(ins) {
                fill(&self, &mut p);
                out.push(p);
            }
        }
        for i in out.iter_mut() {
            let w = match i.safety {
                Safety::Safe => 1.0,
                Safety::Rebuild => 0.8,
                Safety::Review => 0.5,
                Safety::Info => 0.3,
            };
            i.score = i.bytes.max(i.items.iter().map(|x| x.size).sum::<u64>() / 4) as f64 * w;
        }
        out.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        let mut a = Analysis { insights: out, known: self.known, ..Default::default() };
        a.add_hidden(self.t, hidden);
        a
    }

    /// Cuts a card into the cards `Env::wsl_cards` asks for. Separate: the
    /// Windows items keep the card's id and each distro's items get a card
    /// `<id>@wsl:<distro>`. Merged: one card for both sides (the app tags the
    /// WSL items); when sides mix, the card's command moves to the items that need it
    /// in each item's own shell, so a Linux command never runs in PowerShell or
    /// the other way round. Cards about WSL itself (Category::Wsl) are one per
    /// distro either way. Bytes and summary are left to the caller.
    fn split(&self, mut ins: Insight) -> Vec<Insight> {
        let template = ins.cmd.take();
        let sides: Vec<Option<String>> = ins.items.iter().map(|i| self.side(i.node)).collect();
        let mut kinds: Vec<Option<String>> = sides.clone();
        kinds.sort();
        kinds.dedup();
        let separate = ins.category == Category::Wsl || self.env.wsl_cards == WslCards::Separate;
        if kinds.len() < 2 || !separate {
            // one card: a command for each side its items are on
            let on: Vec<Option<String>> = if kinds.is_empty() { vec![None] } else { kinds.clone() };
            ins.cmds = template.iter().flat_map(|c| on.iter().filter_map(|s| cmd_on(c, s))).collect();
            ins.cmd = ins.cmds.first().cloned();
            for (it, side) in ins.items.iter_mut().zip(&sides) {
                if kinds.len() > 1 {
                    // the card's command for this item's side goes with the item
                    if it.clean == Clean::Command && it.cmd.is_none() {
                        it.cmd = template.as_ref().and_then(|c| cmd_on(c, side));
                    }
                }
                runnable(it, &ins.cmd, side);
            }
            match kinds.as_slice() {
                [Some(d)] => {
                    if separate {
                        ins.id = format!("{}@wsl:{d}", ins.id);
                    }
                    ins.title = format!("{} · WSL {d}", ins.title);
                    ins.link = None;
                    if ins.category != Category::Wsl {
                        ins.how = with_space_note(&ins.how);
                    }
                    ins.distro = Some(d.clone());
                }
                [_, _, ..] => ins.how = with_space_note(&ins.how),
                _ => {}
            }
            return vec![ins];
        }
        let items = std::mem::take(&mut ins.items);
        kinds
            .into_iter()
            .map(|side| {
                let mut p = ins.clone();
                p.items = items.iter().zip(&sides).filter(|(_, s)| **s == side).map(|(i, _)| i.clone()).collect();
                p.cmds = template.iter().filter_map(|c| cmd_on(c, &side)).collect();
                p.cmd = p.cmds.first().cloned();
                for it in p.items.iter_mut() {
                    runnable(it, &p.cmd, &side);
                }
                if let Some(d) = side {
                    p.id = format!("{}@wsl:{d}", ins.id);
                    p.title = format!("{} · WSL {d}", ins.title);
                    // Windows settings pages say nothing about a distro
                    p.link = None;
                    if p.category != Category::Wsl {
                        p.how = with_space_note(&p.how);
                    }
                    p.distro = Some(d);
                }
                p
            })
            .collect()
    }

    // ------------------------------------------------------------------
    // Special analyzers
    // ------------------------------------------------------------------

    fn special(&mut self) {
        self.wsl_disks();
        self.windows_specials();
        self.model_caches();
        self.toolchains();
        self.downloads();
        self.large_files();
        self.cold_data();
        self.games();
        self.linux_specials();
    }

    fn push(&mut self, ins: Insight) {
        self.push_split(ins, |_, _| {});
    }

    /// Adds a special analyzer's card, cut per side as `split` does once
    /// `finish` has left out the items below the size threshold; `fill`
    /// computes what depends on the items (bytes, summary) for each card then.
    fn push_split(&mut self, mut ins: Insight, fill: impl Fn(&Self, &mut Insight) + 'a) {
        if ins.items.is_empty() && ins.safety != Safety::Info {
            return;
        }
        // excluded items never show (the analyzers leave most out before counting);
        // a card about nothing but excluded items goes with them
        if !self.env.excluded.is_empty() && !ins.items.is_empty() {
            ins.items.retain(|it| !self.excluded(it.node));
            if ins.items.is_empty() {
                return;
            }
        }
        self.extra.push((ins, Box::new(fill)));
    }

    fn mk(&self, id: &str, title: String, cat: Category, safety: Safety, what: &str, how: &str) -> Insight {
        Insight {
            id: id.to_string(),
            title,
            summary: String::new(),
            what: what.to_string(),
            how: how.to_string(),
            category: cat,
            safety,
            bytes: 0,
            items: Vec::new(),
            cmd: None,
            cmds: Vec::new(),
            link: None,
            score: 0.0,
            distro: None,
        }
    }

    fn wsl_disks(&mut self) {
        let t = self.t;
        if t.info.linux {
            return;
        }
        // all .vhdx files on this volume
        let mut vhdx: Vec<u32> = Vec::new();
        big_files(t, t.root, 64 << 20, false, |id| {
            let nm = t.name_bytes(id);
            if nm.len() > 5 && nm[nm.len() - 5..].eq_ignore_ascii_case(b".vhdx") && t.node(id).flags & flags::LINUX == 0 {
                vhdx.push(id);
            }
        });
        // the current user's AppData\Local: WSL disks of other accounts are not ours to judge
        let my_local = self.profiles.first().filter(|p| self.env.user.as_deref().is_none_or(|u| p.name.eq_ignore_ascii_case(u))).and_then(|p| p.local);
        let vol_prefix = lower(&t.info.root_path);
        let mut registered: FxHashMap<u32, &WslDistro> = FxHashMap::default();
        for d in &self.env.wsl {
            let p = lower(&d.vhdx.replace("\\\\?\\", ""));
            if !p.starts_with(&vol_prefix) {
                continue;
            }
            if let Some(n) = t.resolve(&d.vhdx.replace("\\\\?\\", "")) {
                registered.insert(n, d);
            }
        }
        for id in vhdx {
            let nd = *t.node(id);
            let path = t.path(id);
            let lp = lower(&path);
            let fname = lower(t.name(id));
            let is_docker = fname == "docker_data.vhdx" || (lp.contains("\\docker\\wsl\\") && fname == "ext4.vhdx");
            self.known.entry(id).or_insert(Known::Loc(usize::MAX));
            if let Some(d) = registered.get(&id).copied() {
                let graft = t.grafts.iter().find(|g| g.container == id);
                let mut ins = self.mk("wsl-disk", format!("WSL disk: {}", d.name), Category::Wsl, Safety::Info, kb::WSL_DISK_WHAT, "");
                ins.id = format!("wsl-disk:{}", d.name);
                ins.distro = Some(d.name.clone());
                let sparse = d.sparse.unwrap_or(nd.flags & flags::SPARSE != 0);
                if let Some(g) = graft {
                    // the unused-space node grows when Strata deletes inside the distro
                    let slack = t
                        .children(id)
                        .iter()
                        .copied()
                        .find(|&c| t.node(c).flags & flags::SLACK != 0 && t.node(c).flags & flags::DELETED == 0)
                        .map(|c| t.node(c).alloc)
                        .unwrap_or_else(|| nd.alloc.saturating_sub(g.fs_used));
                    let used_inside = nd.alloc.saturating_sub(slack);
                    ins.summary = format!("{} file on disk · {} used inside · {} unused space trapped in the file", fmt::size(nd.alloc), fmt::size(used_inside), fmt::size(slack));
                    if slack > (4 << 30) && slack * 10 > nd.alloc {
                        ins.safety = Safety::Safe;
                        ins.title = format!("Compact WSL disk \"{}\"", d.name);
                        ins.bytes = slack;
                        ins.how = if sparse {
                            format!("This disk is sparse, so Windows gets space back once Linux discards freed blocks: the command runs `fstrim -av` as root inside {}.", d.name)
                        } else {
                            "Deleted files inside Linux do not shrink the .vhdx. The command trims the filesystem, quits Docker Desktop, runs `wsl --shutdown` (stopping every distro) and compacts the file with diskpart. Sparse disks (`wsl --manage <distro> --set-sparse true`) shrink without compaction but are still experimental in current WSL releases.".to_string()
                        };
                        let script = if sparse { format!("wsl -d {} -u root -- fstrim -av", ps_arg(&d.name)) } else { compact_script(&d.name, &path) };
                        ins.cmd = Some(Cmd { text: script, shell: "powershell".into(), admin: !sparse });
                        // Point at the slack pseudo node so the cleanup lens highlights only the trapped space.
                        let slack_node = t.children(id).iter().copied().find(|&c| t.node(c).flags & flags::SLACK != 0).unwrap_or(id);
                        let mut it = self.item(
                            slack_node,
                            Clean::Command,
                            format!("{} (unused space)", d.name),
                            if sparse { "trims inside the distro".into() } else { "stops WSL and Docker Desktop while it runs".into() },
                            false,
                        );
                        it.bytes = slack;
                        it.size = slack;
                        it.shared = 0;
                        ins.items.push(it);
                    } else {
                        ins.how = "Nothing to compact right now; the virtual disk is reasonably tight.".into();
                        let mut it = self.item(id, Clean::None, d.name.clone(), String::new(), false);
                        it.bytes = 0;
                        ins.items.push(it);
                    }
                } else {
                    ins.summary = format!("{} on disk · {} · open it in Strata to see what is inside", fmt::size(nd.alloc), if d.running { "running" } else { "stopped" });
                    let mut it = self.item(id, Clean::None, d.name.clone(), "not scanned inside yet".into(), false);
                    it.bytes = 0;
                    ins.items.push(it);
                }
                self.push(ins);
                let idle = self.env.now.saturating_sub(nd.mtime) / DAY;
                if idle >= 180 && !d.running && nd.mtime > 0 {
                    let mut st = self.mk(
                        "wsl-stale",
                        format!("Unused WSL distro \"{}\"", d.name),
                        Category::Wsl,
                        Safety::Review,
                        "A registered distro whose disk has not changed in months.",
                        "Export it to an archive first if you may need it again, then unregister it; `wsl --unregister` deletes the virtual disk.",
                    );
                    st.id = format!("wsl-stale:{}", d.name);
                    st.distro = Some(d.name.clone());
                    let mut it = self.item(id, Clean::Command, d.name.clone(), format!("last used {}", fmt::age(nd.mtime, self.env.now)), false);
                    it.cmd = Some(Cmd {
                        // a dated archive name never overwrites an earlier backup
                        text: format!(
                            "$f = \"$env:USERPROFILE\\{1}-backup-$(Get-Date -Format yyyyMMdd-HHmmss).tar\"; wsl --export {0} $f; if ($? -and (Test-Path -LiteralPath $f)) {{ wsl --unregister {0} }}",
                            ps_arg(&d.name),
                            ps_dq_escape(&d.name.chars().map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '_' } else { c }).collect::<String>())
                        ),
                        shell: "powershell".into(),
                        admin: false,
                    });
                    st.bytes = it.bytes;
                    st.summary = format!("{} disk untouched for {} months", fmt::size(nd.alloc), idle / 30);
                    st.items.push(it);
                    self.push(st);
                }
            } else if is_docker {
                self.docker_desktop = true;
                let mut ins = self.mk("docker-disk", "Docker Desktop data disk".into(), Category::Wsl, Safety::Review, kb::DOCKER_WHAT, kb::DOCKER_HOW);
                // an older layout's disk can sit next to the current one
                ins.id = format!("docker-disk:{lp}");
                let ps = |text: &str| Some(Cmd { text: text.to_string(), shell: "powershell".into(), admin: false });
                if let Some(df) = self.env.docker.clone() {
                    for (label, bytes, cmd, note) in [
                        ("Build cache", df.build_cache_reclaimable, "docker builder prune -f", "rebuilt by the next docker build"),
                        ("Unused images", df.images_reclaimable, "docker image prune -a -f", "images no container uses; pulled again when needed"),
                        ("Stopped containers", df.containers_reclaimable, "docker container prune -f", "their writable layers are lost"),
                        ("Unused volumes", df.volumes_reclaimable, "docker volume prune -a -f", "named volumes can hold databases and other data"),
                    ] {
                        if bytes < (32 << 20) {
                            continue;
                        }
                        let mut it = self.item(id, Clean::Command, label.into(), note.into(), false);
                        it.bytes = bytes;
                        it.size = bytes;
                        it.shared = 0;
                        it.cmd = ps(cmd);
                        ins.items.push(it);
                    }
                    ins.summary = format!(
                        "{} file · images {} ({} unused) · build cache {} · volumes {}",
                        fmt::size(nd.alloc),
                        fmt::size(df.images),
                        fmt::size(df.images_reclaimable),
                        fmt::size(df.build_cache),
                        fmt::size(df.volumes)
                    );
                } else {
                    ins.summary = format!("{} virtual disk with images, containers, volumes and build cache · start Docker Desktop for a breakdown", fmt::size(nd.alloc));
                }
                let mut it = self.item(id, Clean::Command, "Compact the disk".into(), "returns space freed inside it to Windows; quits Docker Desktop".into(), false);
                it.bytes = 0;
                it.shared = 0;
                it.cmd = Some(Cmd { text: compact_script("", &path), shell: "powershell".into(), admin: true });
                ins.items.push(it);
                ins.cmd = ps("docker system df -v");
                self.push_split(ins, |_, ins| ins.bytes = ins.items.iter().map(|i| i.bytes).sum());
            } else if fname == "ext4.vhdx" && my_local.is_some_and(|l| t.is_ancestor(l, id)) {
                // A WSL disk in this user's profile that no registered distro uses
                let mut ins = self.mk(
                    "wsl-orphan",
                    "Orphaned WSL disk".into(),
                    Category::Wsl,
                    Safety::Review,
                    kb::WSL_ORPHAN_WHAT,
                    "If `wsl -l -v` does not list a distro using this file, it is a leftover from an uninstalled or unregistered distro. You can import it back with `wsl --import-in-place <Name> <path>` or delete it.",
                );
                // named by its path, so the id survives a rescan and two disks never share it;
                // a Store distro's disk sits in <package>\\LocalState
                ins.id = format!("wsl-orphan:{lp}");
                let parent = t.parent(id).unwrap_or(id);
                let folder = if t.name(parent).eq_ignore_ascii_case("LocalState") { t.parent(parent).unwrap_or(parent) } else { parent };
                let it = self.item(id, Clean::Delete, t.name(folder).to_string(), fmt::age(nd.mtime, self.env.now), false);
                ins.bytes = it.bytes;
                ins.summary = format!("{} not registered with WSL, last modified {}", fmt::size(nd.alloc), fmt::age(nd.mtime, self.env.now));
                ins.items.push(it);
                if !self.env.wsl.is_empty() {
                    self.push(ins);
                }
            }
        }
    }

    fn windows_specials(&mut self) {
        let t = self.t;
        if t.info.linux || self.windows_root.is_none() {
            return;
        }
        let root = t.root;
        // Hibernation file
        if let Some(h) = t.find_child_ci(root, "hiberfil.sys") {
            let a = t.node(h).alloc;
            if a > (1 << 30) {
                let mut ins = self.mk("hiberfil", "Hibernation file".into(), Category::System, Safety::Info, kb::HIBERFIL_WHAT, kb::HIBERFIL_HOW);
                ins.summary = format!(
                    "{} reserved for hibernate / Fast Startup{}",
                    fmt::size(a),
                    if self.env.ram_bytes > 0 { format!(" ({}% of RAM)", a * 100 / self.env.ram_bytes.max(1)) } else { String::new() }
                );
                // the reduced type keeps about 20% of RAM
                ins.bytes = if self.env.ram_bytes > 0 { a.saturating_sub(self.env.ram_bytes / 5) } else { a / 2 };
                let mut it = self.item(h, Clean::Command, "hiberfil.sys".into(), "powercfg".into(), false);
                it.bytes = ins.bytes;
                ins.items.push(it);
                ins.cmd = Some(Cmd { text: "powercfg /h /type reduced".into(), shell: "powershell".into(), admin: true });
                self.push(ins);
            }
        }
        // WinSxS truth
        if let Some(w) = self.windows_root.and_then(|w| t.find_child_ci(w, "WinSxS")) {
            let shown = t.node(w).alloc;
            let excl = t.exclusive_alloc(w);
            let mut ins = self.mk("winsxs", "Windows component store (WinSxS)".into(), Category::System, Safety::Info, kb::WINSXS_WHAT, kb::WINSXS_HOW);
            let shared = t.shared_alloc(w);
            ins.summary = format!("Counted here: {} · hard links shared with System32 (counted there): {} · exclusive: {}", fmt::size(shown), fmt::size(shared), fmt::size(excl));
            ins.bytes = excl / 5; // typical StartComponentCleanup yield
            let mut it = self.item(w, Clean::Command, "WinSxS".into(), String::new(), false);
            it.bytes = ins.bytes;
            ins.items.push(it);
            ins.cmd = Some(Cmd { text: "Dism.exe /Online /Cleanup-Image /StartComponentCleanup".into(), shell: "powershell".into(), admin: true });
            if excl > (2 << 30) {
                self.push(ins);
            }
        }
        // Old NVIDIA/AMD driver packages in the DriverStore
        if let Some(fr) = self.windows_root.and_then(|w| t.resolve_from(w, &["System32", "DriverStore", "FileRepository"])) {
            let mut fams: FxHashMap<String, Vec<u32>> = FxHashMap::default();
            for &c in t.children(fr) {
                let ln = lower(t.name(c));
                let fam = ln.split("_amd64_").next().unwrap_or(&ln).to_string();
                if t.node(c).alloc > (100 << 20) {
                    fams.entry(fam).or_default().push(c);
                }
            }
            let mut ins = self.mk("driverstore", "Superseded driver packages".into(), Category::System, Safety::Review, kb::DRIVERSTORE_WHAT, kb::DRIVERSTORE_HOW);
            for (fam, mut v) in fams {
                if v.len() < 2 {
                    continue;
                }
                v.sort_by_key(|&c| std::cmp::Reverse(t.node(c).mtime));
                for &old in &v[1..] {
                    if self.excluded(old) {
                        continue;
                    }
                    let mut it = self.item(old, Clean::Command, fam.clone(), format!("older package, {}", fmt::age(t.node(old).mtime, self.env.now)), false);
                    it.bytes = t.node(old).alloc;
                    ins.items.push(it);
                }
            }
            if !ins.items.is_empty() {
                ins.cmd = Some(Cmd { text: "pnputil /enum-drivers /class Display".into(), shell: "powershell".into(), admin: true });
                self.push_split(ins, |_, ins| {
                    ins.bytes = ins.items.iter().map(|i| i.bytes).sum();
                    ins.summary = format!("{} old driver versions still staged (graphics drivers are ~1 GB each)", ins.items.len());
                });
            }
        }
        // Recycle bins
        if let Some(rb) = t.find_child_ci(root, "$Recycle.Bin") {
            let a = t.node(rb).alloc;
            if a > (100 << 20) {
                let mut ins = self.mk(
                    "recycle",
                    "Recycle Bin".into(),
                    Category::System,
                    Safety::Safe,
                    kb::RECYCLE_WHAT,
                    "Emptying is permanent. Strata empties it through the shell, the same as Explorer.",
                );
                for &u in t.children(rb) {
                    if t.node(u).alloc > 0 && !self.excluded(u) {
                        let sid = t.name(u);
                        let mine = self.env.user_sid.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(sid));
                        let label = if mine { "Your Recycle Bin".to_string() } else { format!("Recycle Bin of another account ({})", sid.rsplit('-').next().unwrap_or(sid)) };
                        let mut it = self.item(u, Clean::Contents, label, if mine { String::new() } else { "emptying it needs admin rights".into() }, mine);
                        it.admin = !mine;
                        ins.items.push(it);
                    }
                }
                ins.cmd = Some(Cmd { text: "Clear-RecycleBin -Force".into(), shell: "powershell".into(), admin: false });
                self.push_split(ins, |_, ins| {
                    ins.bytes = ins.items.iter().map(|i| i.bytes).sum();
                    ins.summary = format!("{} of deleted files waiting to be emptied", fmt::size(ins.bytes));
                });
            }
        }
        // Restore points / shadow copies
        if let Some(svi) = t.find_child_ci(root, "System Volume Information") {
            let a = t.node(svi).alloc;
            if a > (2 << 30) {
                let mut ins = self.mk("shadow", "System Restore & shadow copies".into(), Category::System, Safety::Info, kb::SHADOW_WHAT, kb::SHADOW_HOW);
                ins.summary = format!("{} used by restore points and volume shadow copies", fmt::size(a));
                let mut it = self.item(svi, Clean::Command, "System Volume Information".into(), String::new(), false);
                it.bytes = a / 2;
                ins.bytes = it.bytes;
                ins.items.push(it);
                ins.cmd = Some(Cmd { text: "vssadmin list shadowstorage".into(), shell: "powershell".into(), admin: true });
                ins.link = Some(("Open System Protection".into(), "SystemPropertiesProtection.exe".into()));
                self.push(ins);
            }
        }
        // Previous Windows installation
        if let Some(wo) = t.find_child_ci(root, "Windows.old") {
            let a = t.exclusive_alloc(wo);
            if a > (1 << 30) {
                let days = self.env.now.saturating_sub(t.node(wo).mtime) / DAY;
                let mut ins = self.mk(
                    "windows-old",
                    "Previous Windows installation".into(),
                    Category::System,
                    if days < 10 { Safety::Review } else { Safety::Safe },
                    "The previous Windows version, kept after an upgrade so you can go back. Windows removes it automatically after 10 days.",
                    "Remove it in Settings › System › Storage › Temporary files › Previous Windows installation(s). Its files are owned by the system, so deleting the folder directly fails.",
                );
                let mut it = self.item(wo, Clean::None, "Windows.old".into(), format!("from an upgrade {}", fmt::age(t.node(wo).mtime, self.env.now)), false);
                it.bytes = a;
                ins.bytes = a;
                ins.summary = format!("{} you can go back to for {} more days", fmt::size(a), 10u32.saturating_sub(days));
                if days >= 10 {
                    ins.summary = format!("{} left over from a Windows upgrade", fmt::size(a));
                }
                ins.items.push(it);
                ins.link = Some(("Open Temporary files".into(), "ms-settings:storagesense".into()));
                self.push(ins);
            }
        }
        // Pagefile
        if let Some(pf) = t.find_child_ci(root, "pagefile.sys") {
            let a = t.node(pf).alloc;
            if self.env.ram_bytes > 0 && a > self.env.ram_bytes.max(16 << 30) {
                let mut ins = self.mk("pagefile", "Large page file".into(), Category::System, Safety::Info, kb::PAGEFILE_WHAT, kb::PAGEFILE_HOW);
                ins.summary = format!("{} page file on a machine with {} RAM", fmt::size(a), fmt::size(self.env.ram_bytes));
                let it = self.item(pf, Clean::None, "pagefile.sys".into(), String::new(), false);
                ins.items.push(it);
                ins.link = Some(("Open performance options".into(), "SystemPropertiesPerformance.exe".into()));
                self.push(ins);
            }
        }
    }

    fn model_caches(&mut self) {
        let t = self.t;
        // Hugging Face hubs (found by the folder scan, wherever HF_HOME points)
        let hubs = self.hubs.clone();
        if !hubs.is_empty() {
            let mut ins = self.mk("hf-hub", "Hugging Face model cache".into(), Category::AiModels, Safety::Review, kb::HF_WHAT, kb::HF_HOW);
            let mut revs = self.mk(
                "hf-old-revisions",
                "Old Hugging Face model revisions".into(),
                Category::AiModels,
                Safety::Safe,
                "Earlier snapshots of repos you have since updated. Without symlinks (Windows without Developer Mode) every revision is a full copy of the weights.",
                "`hf cache prune -y` removes revisions no branch or tag points to. Code that pins an old revision downloads it again.",
            );
            // repo id -> [(linux, bytes)]
            let mut sides: FxHashMap<String, Vec<(bool, u64)>> = FxHashMap::default();
            // item node -> repo id
            let mut repo_of: FxHashMap<u32, String> = FxHashMap::default();
            for hub in hubs {
                let side = self.distro_of(hub);
                let linux = side.is_some();
                let shell = shell_of(&side);
                for &m in t.children(hub) {
                    let nm = t.name(m);
                    let (kind, rest) = if let Some(r) = nm.strip_prefix("models--") {
                        ("model", r)
                    } else if let Some(r) = nm.strip_prefix("datasets--") {
                        ("dataset", r)
                    } else if let Some(r) = nm.strip_prefix("spaces--") {
                        ("space", r)
                    } else {
                        continue;
                    };
                    if self.excluded(m) {
                        continue;
                    }
                    let repo = rest.replacen("--", "/", 1);
                    let id = format!("{kind}/{repo}");
                    let nd = t.node(m);
                    let mut it = self.item(m, Clean::Delete, repo.clone(), format!("{kind} · downloaded {}", fmt::age(nd.mtime, self.env.now)), false);
                    // the folder name goes into a command line: only plain repo ids
                    if plain_token(&id) {
                        it.cmd = Some(Cmd { text: format!("hf cache rm {id} -y"), shell: shell.clone(), admin: false });
                    }
                    sides.entry(id.clone()).or_default().push((linux, it.bytes));
                    repo_of.insert(m, id);
                    ins.items.push(it);
                    // superseded snapshots that hold real files (no-symlink layout)
                    if let Some(snaps) = t.find_child_exact(m, "snapshots") {
                        let kids: Vec<u32> = t.children(snaps).iter().copied().filter(|&k| t.is_dir(k)).collect();
                        if kids.len() >= 2 {
                            let newest = kids.iter().copied().max_by_key(|&k| t.node(k).mtime).unwrap_or(kids[0]);
                            for &k in &kids {
                                if k == newest || t.node(k).alloc < (64 << 20) || self.excluded(k) {
                                    continue;
                                }
                                let short: String = t.name(k).chars().take(7).collect();
                                let mut r = self.item(
                                    k,
                                    Clean::Delete,
                                    format!("{repo} @ {short}"),
                                    format!("superseded revision · downloaded {}", fmt::age(t.node(k).mtime, self.env.now)),
                                    true,
                                );
                                r.cmd = Some(Cmd { text: "hf cache prune -y".into(), shell: shell.clone(), admin: false });
                                revs.items.push(r);
                            }
                        }
                    }
                }
                self.claim(hub);
            }
            // the same repo cached on both sides
            for it in ins.items.iter_mut() {
                let Some(v) = repo_of.get(&it.node).and_then(|id| sides.get(id)) else { continue };
                let linux = self.distro_of(it.node).is_some();
                if let Some((_, b)) = v.iter().find(|(l, _)| *l != linux) {
                    it.note = format!("{} · also {} ({})", it.note, if linux { "on Windows" } else { "in WSL" }, fmt::size(*b));
                }
            }
            ins.items.sort_by(|a, b| b.bytes.cmp(&a.bytes));
            ins.cmd = Some(Cmd { text: "hf cache ls".into(), shell: "any".into(), admin: false });
            let both: FxHashSet<String> = sides.into_iter().filter(|(_, v)| v.iter().any(|x| x.0) && v.iter().any(|x| !x.0)).map(|(k, _)| k).collect();
            self.push_split(ins, move |cx, ins| {
                ins.bytes = ins.items.iter().map(|i| i.bytes).sum();
                let n = ins.items.len();
                let mut dual: Vec<&String> = ins.items.iter().filter_map(|i| repo_of.get(&i.node)).filter(|r| both.contains(*r)).collect();
                dual.sort();
                dual.dedup();
                let linux = ins.items.iter().filter(|i| cx.distro_of(i.node).is_some()).count();
                ins.summary = match dual.len() {
                    0 => format!("{n} cached repos"),
                    k if linux == 0 => format!("{n} cached repos · {k} also in WSL"),
                    k if linux == n => format!("{n} cached repos · {k} also on Windows"),
                    k => format!("{n} cached repos · {k} cached both on Windows and in WSL"),
                };
            });
            if !revs.items.is_empty() {
                revs.items.sort_by(|a, b| b.bytes.cmp(&a.bytes));
                self.push_split(revs, |_, ins| {
                    ins.bytes = ins.items.iter().map(|i| i.bytes).sum();
                    ins.summary = format!("{} superseded revisions stored as full copies", ins.items.len());
                });
            }
        }
        // Ollama
        let mut ollama: Vec<u32> = self.resolve_template("{home}\\.ollama\\models", Scope::Windows).into_iter().map(|x| x.0).collect();
        ollama.extend(self.resolve_template("~/.ollama/models", Scope::Linux).into_iter().map(|x| x.0));
        ollama.extend(self.resolve_template("/usr/share/ollama/.ollama/models", Scope::Linux).into_iter().map(|x| x.0));
        // one card for every model store; split per side like the rest
        let mut ins = self.mk("ollama", "Ollama models".into(), Category::AiModels, Safety::Review, kb::OLLAMA_WHAT, kb::OLLAMA_HOW);
        let mut names_of: FxHashMap<u32, Vec<String>> = FxHashMap::default();
        for om in ollama {
            let blobs = t.find_child_ci(om, "blobs").map(|b| t.node(b).alloc).unwrap_or(0);
            if blobs < (512 << 20) || self.excluded(om) {
                continue;
            }
            let mut names: Vec<String> = Vec::new();
            if let Some(man) = t.find_child_ci(om, "manifests") {
                // manifests/<registry>/<namespace>/<model>/<tag>
                for &reg in t.children(man) {
                    for &ns in t.children(reg) {
                        for &model in t.children(ns) {
                            for &tag in t.children(model) {
                                let nsn = t.name(ns);
                                let mn = t.name(model);
                                names.push(if nsn == "library" { format!("{mn}:{}", t.name(tag)) } else { format!("{nsn}/{mn}:{}", t.name(tag)) });
                            }
                        }
                    }
                }
            }
            let mut it = self.item(om, Clean::Command, "Ollama model store".into(), fmt::count_of(names.len() as u64, "model", "models"), false);
            it.bytes = blobs;
            ins.items.push(it);
            names_of.insert(om, names);
            self.claim(om);
        }
        if !ins.items.is_empty() {
            ins.cmd = Some(Cmd { text: "ollama list   # then: ollama rm <model>".into(), shell: "any".into(), admin: false });
            self.push_split(ins, move |_, ins| {
                ins.bytes = ins.items.iter().map(|i| i.bytes).sum();
                let mut names: Vec<&String> = ins.items.iter().filter_map(|i| names_of.get(&i.node)).flatten().collect();
                names.sort();
                names.dedup();
                ins.summary = if names.is_empty() {
                    format!("{} of model blobs", fmt::size(ins.bytes))
                } else {
                    let first: Vec<&str> = names.iter().take(6).map(|s| s.as_str()).collect();
                    format!("{}: {}", fmt::count_of(names.len() as u64, "model", "models"), first.join(", "))
                };
            });
        }
        // LM Studio and loose GGUF / safetensors collections
        let mut lm: Vec<u32> = Vec::new();
        for tpl in ["{home}\\.lmstudio\\models", "{home}\\.cache\\lm-studio\\models"] {
            lm.extend(self.resolve_template(tpl, Scope::Windows).into_iter().map(|x| x.0));
        }
        if !lm.is_empty() {
            let mut ins = self.mk(
                "lmstudio",
                "LM Studio models".into(),
                Category::AiModels,
                Safety::Review,
                kb::LMSTUDIO_WHAT,
                "Delete models you no longer load from LM Studio's My Models tab, or delete their folders here.",
            );
            for root in lm {
                for &publisher in t.children(root) {
                    for &repo in t.children(publisher) {
                        if !t.is_dir(repo) || self.excluded(repo) {
                            continue;
                        }
                        let nd = t.node(repo);
                        let mut it =
                            self.item(repo, Clean::Delete, format!("{}/{}", t.name(publisher), t.name(repo)), format!("modified {}", fmt::age(nd.mtime, self.env.now)), false);
                        it.selected = false;
                        ins.items.push(it);
                    }
                }
                self.claim(root);
            }
            ins.items.sort_by(|a, b| b.bytes.cmp(&a.bytes));
            self.push_split(ins, |_, ins| {
                ins.bytes = ins.items.iter().map(|i| i.bytes).sum();
                ins.summary = format!("{} downloaded", fmt::count_of(ins.items.len() as u64, "model", "models"));
            });
        }
    }

    fn toolchains(&mut self) {
        let t = self.t;
        // rustup toolchains
        let mut tcs: Vec<(u32, bool)> = self.resolve_template("{home}\\.rustup\\toolchains", Scope::Windows).into_iter().map(|x| (x.0, false)).collect();
        tcs.extend(self.resolve_template("~/.rustup/toolchains", Scope::Linux).into_iter().map(|x| (x.0, true)));
        // one card for every toolchain folder; split per side like the rest
        let mut ins = self.mk("rustup", "Extra Rust toolchains".into(), Category::PackageCaches, Safety::Rebuild, kb::RUSTUP_WHAT, kb::RUSTUP_HOW);
        let mut installed: FxHashMap<u32, usize> = FxHashMap::default();
        for (tc, linux) in tcs {
            let kids: Vec<u32> = t.children(tc).iter().copied().filter(|&c| t.is_dir(c)).collect();
            if kids.len() < 2 {
                continue;
            }
            // the only stable toolchain is the one in use
            let lone_stable = ins_count_stable(&kids, t) < 2;
            for &k in &kids {
                let nm = t.name(k);
                let stable = nm.starts_with("stable-");
                if (stable && lone_stable) || self.excluded(k) {
                    continue;
                }
                let note = if stable { "stable channel".into() } else { format!("installed {}", fmt::age(t.node(k).mtime, self.env.now)) };
                let mut it = self.item(k, Clean::Command, nm.to_string(), note, !stable && self.env.now.saturating_sub(t.node(k).mtime) > 60 * DAY);
                // RUSTUP_HOME names this installation, not the rustup on PATH
                let home = t.parent(tc).map(|h| if linux { t.linux_path(h).unwrap_or_default() } else { t.path(h) }).unwrap_or_default();
                let text = if linux {
                    "RUSTUP_HOME={envpath} rustup toolchain uninstall {name}"
                } else {
                    "$env:RUSTUP_HOME = {envpath}; rustup toolchain uninstall {name}; Remove-Item Env:RUSTUP_HOME"
                };
                match fill_cmd(text, linux, &[("envpath", &home), ("name", nm)]) {
                    Some(text) => it.cmd = Some(Cmd { text, shell: shell_of(&self.distro_of(k)), admin: false }),
                    None => (it.clean, it.bytes, it.selected, it.note) = (Clean::None, 0, false, format!("{} · no command for this toolchain", it.note)),
                }
                ins.items.push(it);
            }
            installed.insert(tc, kids.len());
            self.claim(tc);
        }
        if !installed.is_empty() {
            ins.items.sort_by(|a, b| b.bytes.cmp(&a.bytes));
            self.push_split(ins, move |cx, ins| {
                ins.bytes = ins.items.iter().filter(|i| i.selected).map(|i| i.bytes).sum();
                let mut dirs: Vec<u32> = ins.items.iter().filter_map(|i| cx.t.parent(i.node)).collect();
                dirs.sort();
                dirs.dedup();
                let n: usize = dirs.iter().filter_map(|d| installed.get(d)).sum();
                ins.summary = format!("{} installed", fmt::count_of(n as u64, "toolchain", "toolchains"));
            });
        }
        // VS Code / Cursor server builds inside WSL: one card per editor
        for (id, editor, tpls) in [
            ("vscode-server", "VS Code", &["~/.vscode-server/bin", "~/.vscode-server/cli/servers"][..]),
            ("vscode-server:insiders", "VS Code Insiders", &["~/.vscode-server-insiders/bin"]),
            ("vscode-server:cursor", "Cursor", &["~/.cursor-server/bin"]),
            ("vscode-server:windsurf", "Windsurf", &["~/.windsurf-server/bin"]),
        ] {
            let mut ins = self.mk(id, format!("Old {editor} server builds"), Category::Wsl, Safety::Safe, kb::VSCODE_SERVER_WHAT, "Every editor update installs a new server build into WSL and leaves the old one behind. Keeping the newest is enough; the editor reinstalls a missing build on the next connection.");
            for tpl in tpls {
                for (bin, _) in self.resolve_template(tpl, Scope::Linux) {
                    let mut kids: Vec<u32> = t.children(bin).iter().copied().filter(|&c| t.is_dir(c)).collect();
                    if kids.len() < 2 {
                        continue;
                    }
                    kids.sort_by_key(|&c| std::cmp::Reverse(t.node(c).mtime));
                    for &k in &kids[1..] {
                        if self.excluded(k) {
                            continue;
                        }
                        let commit: String = t.name(k).chars().take(7).collect();
                        ins.items.push(self.item(
                            k,
                            Clean::Delete,
                            format!("build {} ({commit})", fmt::date(t.node(k).mtime)),
                            format!("installed {}", fmt::age(t.node(k).mtime, self.env.now)),
                            true,
                        ));
                    }
                    self.claim(bin);
                }
            }
            if !ins.items.is_empty() {
                self.push_split(ins, |_, ins| {
                    ins.bytes = ins.items.iter().map(|i| i.bytes).sum();
                    ins.summary = format!("{} superseded builds (newest kept)", ins.items.len());
                });
            }
        }
        // JetBrains: old version folders, one card for every profile
        let many = self.profiles.len() > 1;
        let mut ins = self.mk(
            "jetbrains-old",
            "Caches of old JetBrains IDE versions".into(),
            Category::AppCaches,
            Safety::Safe,
            kb::JETBRAINS_WHAT,
            "Each IDE upgrade copies settings to a new versioned folder and leaves the old caches and indexes behind. Folders for versions you no longer run can be deleted.",
        );
        for (jb, who) in self.resolve_template("{local}\\JetBrains", Scope::Windows) {
            let mut by_product: FxHashMap<String, Vec<u32>> = FxHashMap::default();
            for &c in t.children(jb) {
                let nm = t.name(c);
                let product: String = nm.chars().take_while(|ch| !ch.is_ascii_digit()).collect();
                if product.len() < nm.len() && !product.is_empty() {
                    by_product.entry(product).or_default().push(c);
                }
            }
            for (_, mut v) in by_product {
                if v.len() < 2 {
                    continue;
                }
                v.sort_by(|&a, &b| t.name(b).cmp(t.name(a)));
                for &old in &v[1..] {
                    if self.excluded(old) {
                        continue;
                    }
                    let used = format!("last used {}", fmt::age(t.node(old).mtime, self.env.now));
                    let note = match who.as_deref().filter(|_| many) {
                        Some(w) => format!("{w} · {used}"),
                        None => used,
                    };
                    ins.items.push(self.item(old, Clean::Delete, t.name(old).to_string(), note, true));
                }
            }
        }
        if !ins.items.is_empty() {
            self.push_split(ins, |_, ins| {
                ins.bytes = ins.items.iter().map(|i| i.bytes).sum();
                ins.summary = format!("{} outdated version folders", ins.items.len());
            });
        }
        // Squirrel-updated apps (Discord, Slack, Postman, GitHub Desktop…) keep old app-x.y.z folders
        let locals: Vec<u32> = self.profiles.iter().filter_map(|p| p.local).collect();
        for local in locals {
            for &app in t.children(local) {
                if !t.is_dir(app) || !t.children(app).iter().any(|&c| t.name(c).eq_ignore_ascii_case("Update.exe")) {
                    continue;
                }
                let mut vers: Vec<(Vec<u64>, u32)> = t
                    .children(app)
                    .iter()
                    .copied()
                    .filter(|&c| t.is_dir(c) && t.name(c).to_ascii_lowercase().starts_with("app-"))
                    .map(|c| (version_key(&t.name(c)[4..]), c))
                    .collect();
                if vers.len() < 2 {
                    continue;
                }
                vers.sort();
                let app_name = t.name(app).to_string();
                for (_, k) in &vers[..vers.len() - 1] {
                    if self.claimed.contains(k) || self.excluded(*k) {
                        continue;
                    }
                    let it = self.item(*k, Clean::Delete, format!("{app_name} {}", &t.name(*k)[4..]), "older version; the newest is kept".into(), true);
                    self.claim(*k);
                    self.groups.entry("old-app-versions").or_default().push(it);
                }
            }
        }
        // Android: superseded NDKs (one card for every profile) and settings folders of old Android Studio versions
        let homes: Vec<(Option<u32>, Option<u32>, String)> = self.profiles.iter().map(|p| (p.local, p.roaming, p.name.clone())).collect();
        let mut ndks = self.mk("android-ndk", "Old Android NDK versions".into(), Category::VirtualMachines, Safety::Review, "Every NDK version Android Studio installed, 1-3 GB each.", "Projects that pin `ndkVersion` need that exact version; others use the newest. Remove old ones in Android Studio › SDK Manager › SDK Tools › NDK (Show Package Details).");
        let mut newest: Vec<String> = Vec::new();
        for (local, roaming, who) in homes {
            let Some(local) = local else { continue };
            if let Some(ndk) = t.resolve_from(local, &["Android", "Sdk", "ndk"]) {
                let mut v: Vec<(Vec<u64>, u32)> = t.children(ndk).iter().copied().filter(|&c| t.is_dir(c)).map(|c| (version_key(t.name(c)), c)).collect();
                v.sort();
                if v.len() >= 2 {
                    for (_, k) in &v[..v.len() - 1] {
                        if self.excluded(*k) {
                            continue;
                        }
                        let installed = format!("installed {}", fmt::age(t.node(*k).mtime, self.env.now));
                        let note = if many { format!("{who} · {installed}") } else { installed };
                        ndks.items.push(self.item(*k, Clean::Delete, format!("NDK {}", t.name(*k)), note, false));
                    }
                    newest.push(t.name(v[v.len() - 1].1).to_string());
                    self.claim(ndk);
                }
            }
            for base in [t.find_child_ci(local, "Google"), roaming.and_then(|r| t.find_child_ci(r, "Google"))].into_iter().flatten() {
                let mut v: Vec<(Vec<u64>, u32)> =
                    t.children(base).iter().copied().filter(|&c| t.is_dir(c) && t.name(c).starts_with("AndroidStudio")).map(|c| (version_key(t.name(c)), c)).collect();
                v.sort();
                if v.len() >= 2 {
                    for (_, k) in &v[..v.len() - 1] {
                        if self.claimed.contains(k) || self.is_claimed_or_inside(*k) || self.excluded(*k) {
                            continue;
                        }
                        let it = self.item(*k, Clean::Delete, t.name(*k).to_string(), "settings and caches of an older Android Studio".into(), true);
                        self.claim(*k);
                        self.groups.entry("android").or_default().push(it);
                    }
                }
            }
        }
        if !ndks.items.is_empty() {
            self.push_split(ndks, move |_, ins| {
                ins.bytes = ins.items.iter().map(|i| i.bytes).sum();
                ins.summary = match newest.as_slice() {
                    [one] => format!("{} older NDKs next to {one}", ins.items.len()),
                    _ => format!("{} older NDKs", ins.items.len()),
                };
            });
        }
    }

    /// Installers in Downloads get a card of their own; archives and disk
    /// images there share the Downloads card.
    fn downloads(&mut self) {
        let t = self.t;
        let dl: Vec<(u32, Option<String>)> = self.resolve_template("{home}\\Downloads", Scope::Windows);
        if dl.is_empty() {
            return;
        }
        let mut setups = self.mk("installers", "Installers in Downloads".into(), Category::Installers, Safety::Review, kb::INSTALLERS_WHAT, kb::INSTALLERS_HOW);
        let mut ins = self.mk("downloads-old", "Archives and disk images in Downloads".into(), Category::Downloads, Safety::Review, kb::DOWNLOADS_WHAT, kb::DOWNLOADS_HOW);
        let cutoff = self.env.now.saturating_sub(30 * DAY);
        for (d, _) in dl {
            let names: FxHashSet<String> = t.children(d).iter().filter(|&&c| t.is_dir(c)).map(|&c| lower(t.name(c))).collect();
            let mut stack = vec![d];
            while let Some(x) = stack.pop() {
                for &c in t.children(x) {
                    let nd = t.node(c);
                    if nd.is_dir() {
                        if x == d {
                            stack.push(c);
                        }
                        continue;
                    }
                    let k = t.kind(c);
                    let nm = t.name(c);
                    let ln = lower(nm);
                    // setup programs are .exe files (Programs & libraries elsewhere)
                    let installer = k == Kind::Installer || ln.ends_with(".exe");
                    let archive = k == Kind::Archive;
                    if !(installer || archive || k == Kind::DiskImage) || nd.alloc < (8 << 20) || self.excluded(c) {
                        continue;
                    }
                    let stem = ln.rsplit_once('.').map(|x| x.0).unwrap_or(&ln).trim_end_matches(".tar").to_string();
                    let extracted = archive && names.contains(&stem);
                    let note = if extracted { format!("extracted copy exists · {}", fmt::age(nd.mtime, self.env.now)) } else { fmt::age(nd.mtime, self.env.now) };
                    let it = self.item(c, Clean::Delete, nm.to_string(), note, false);
                    if installer {
                        setups.items.push(it);
                    } else {
                        ins.items.push(it);
                    }
                }
            }
        }
        for (mut card, one, many) in [(setups, "installer", "installers"), (ins, "file", "files")] {
            if card.items.is_empty() {
                continue;
            }
            card.items.sort_by(|a, b| b.bytes.cmp(&a.bytes));
            card.items.truncate(200);
            self.push_split(card, move |_, ins| {
                ins.bytes = ins.items.iter().map(|i| i.bytes).sum();
                let old = ins.items.iter().filter(|i| i.mtime < cutoff).count();
                ins.summary = format!("{} · {} older than 30 days", fmt::count_of(ins.items.len() as u64, one, many), old);
            });
        }
    }

    fn large_files(&mut self) {
        let t = self.t;
        let thr = if self.env.large_file > 0 { self.env.large_file } else { 1 << 30 };
        let mut v: Vec<u32> = Vec::new();
        big_files(t, t.root, thr, true, |id| {
            if t.node(id).flags & (flags::SYSTEM | flags::VIRTUAL | flags::LINK_DUP) == 0 {
                v.push(id);
            }
        });
        v.sort_by_key(|&id| std::cmp::Reverse(t.node(id).alloc));
        // excluded files make room for the next ones
        let v: Vec<u32> = v.into_iter().filter(|&id| !self.excluded(id)).take(40).collect();
        if v.is_empty() {
            return;
        }
        let mut ins = self.mk(
            "large-files",
            "Largest files".into(),
            Category::LargeFiles,
            Safety::Info,
            "The biggest individual files on this drive, excluding Windows system files.",
            "Open the folder to decide; nothing is selected automatically.",
        );
        for id in v {
            let nd = t.node(id);
            let name = t.name(id);
            let ln = lower(name);
            let wsl_disk = nd.flags & flags::CONTAINER != 0
                || t.grafts.iter().any(|g| g.container == id)
                || self.env.wsl.iter().any(|d| !d.vhdx.is_empty() && d.vhdx.to_ascii_lowercase().ends_with(&lower(&t.path(id))));
            let (clean, note) = if wsl_disk {
                (Clean::None, "WSL disk in use; remove the distro with `wsl --unregister` instead".to_string())
            } else if ln == "docker_data.vhdx" {
                (Clean::None, "Docker Desktop data disk; clean it from Docker".to_string())
            } else if nd.flags & flags::SYSTEM != 0 || ln == "pagefile.sys" || ln == "hiberfil.sys" || ln == "swapfile.sys" {
                (Clean::None, "managed by Windows".to_string())
            } else {
                (Clean::Delete, format!("{} · modified {}", t.kind(id).label(), fmt::age(nd.mtime, self.env.now)))
            };
            let mut it = self.item(id, clean, name.to_string(), note, false);
            it.bytes = nd.alloc;
            it.selected = false;
            ins.items.push(it);
        }
        self.push_split(ins, move |_, ins| {
            ins.summary = format!("{} over {}", fmt::count_of(ins.items.len() as u64, "file", "files"), fmt::size(thr));
            ins.bytes = 0;
        });
    }

    fn cold_data(&mut self) {
        let t = self.t;
        let year_ago = self.env.now.saturating_sub(365 * DAY);
        let mut ins = self.mk(
            "cold",
            "Untouched for over a year".into(),
            Category::ColdData,
            Safety::Review,
            kb::COLD_WHAT,
            "Move them to another drive or cloud storage. NTFS compression (`compact /c /s`) helps text-heavy project folders; photos, videos and archives are already compressed.",
        );
        let mut roots: Vec<u32> = Vec::new();
        for p in &self.profiles {
            for sub in ["Documents", "Desktop", "Videos", "Pictures", "Music", "source", "github-projects", "projects", "dev", "repos", "code", "src"] {
                if let Some(n) = t.find_child_ci(p.home, sub) {
                    roots.push(n);
                }
            }
        }
        for (_, _, homes) in &self.linux {
            for h in homes {
                roots.push(h.home);
            }
        }
        let mut cands: Vec<u32> = Vec::new();
        for r in roots {
            // look two levels down for big cold folders
            let mut stack = vec![(r, 0u8)];
            while let Some((d, depth)) = stack.pop() {
                for &c in t.children(d) {
                    let nd = t.node(c);
                    // an excluded folder is left out with everything in it
                    if !nd.is_dir() || nd.alloc < (1 << 30) || self.is_claimed_or_inside(c) || self.excluded(c) {
                        continue;
                    }
                    if nd.mtime > 0 && nd.mtime < year_ago && !t.name(c).starts_with('.') {
                        cands.push(c);
                    } else if depth < 2 {
                        stack.push((c, depth + 1));
                    }
                }
            }
        }
        if cands.is_empty() {
            return;
        }
        cands.sort_by_key(|&c| std::cmp::Reverse(t.node(c).alloc));
        for c in cands.into_iter().take(30) {
            let rel = t.path(c);
            let it = self.item(c, Clean::Delete, t.name(c).to_string(), format!("newest file {} · {}", fmt::age(t.node(c).mtime, self.env.now), rel), false);
            ins.items.push(it);
        }
        self.push_split(ins, |_, ins| {
            ins.bytes = ins.items.iter().map(|i| i.bytes).sum();
            ins.summary = format!("{} large folders where nothing changed in a year", ins.items.len());
        });
    }

    /// Installed games from Steam, Epic, GOG, EA, Ubisoft and Xbox, biggest
    /// first, with when each was last played; Steam caches in the libraries.
    fn games(&mut self) {
        let t = self.t;
        if t.info.linux {
            return;
        }
        let now = self.env.now;
        // Steam libraries: the ones Steam reported, plus the usual places
        let mut libs: Vec<u32> = Vec::new();
        for g in &self.env.games {
            if let Some(n) = t.resolve(&g.library) {
                if !libs.contains(&n) {
                    libs.push(n);
                }
            }
        }
        for rel in [
            "Program Files (x86)\\Steam\\steamapps",
            "Program Files\\Steam\\steamapps",
            "SteamLibrary\\steamapps",
            "Steam\\steamapps",
            "Games\\SteamLibrary\\steamapps",
            "Games\\Steam\\steamapps",
        ] {
            let comps: Vec<&str> = rel.split('\\').collect();
            if let Some(n) = t.resolve_from(t.root, &comps) {
                if !libs.contains(&n) {
                    libs.push(n);
                }
            }
        }
        let mut items: Vec<Item> = Vec::new();
        for &lib in &libs {
            // shader caches and leftover downloads (the name rules skip Program Files)
            for (name, label) in [("shadercache", "Steam shader cache"), ("downloading", "Unfinished Steam downloads"), ("temp", "Steam temp files")] {
                if let Some(c) = t.find_child_ci(lib, name) {
                    if t.node(c).alloc >= (1 << 20) && !self.claimed.contains(&c) && !self.excluded(c) {
                        let it = self.item(c, Clean::Contents, label.to_string(), String::new(), true);
                        self.claim(c);
                        self.groups.entry("steam").or_default().push(it);
                    }
                }
            }
            let Some(common) = t.find_child_ci(lib, "common") else { continue };
            let lib_path = t.path(lib);
            for &g in t.children(common) {
                let nd = t.node(g);
                if !nd.is_dir() || nd.alloc < (1 << 30) || self.excluded(g) {
                    continue;
                }
                let dir = t.name(g);
                let m = self
                    .env
                    .games
                    .iter()
                    .find(|x| x.installdir.eq_ignore_ascii_case(dir) && x.library.trim_end_matches('\\').eq_ignore_ascii_case(lib_path.trim_end_matches('\\')));
                let label = m.map(|x| x.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| dir.to_string());
                let played = m.map(|x| (x.last_played.max(0) / 60) as u32).unwrap_or(0);
                let note = if played > 0 { format!("last played {}", fmt::age(played, now)) } else { format!("files last changed {}", fmt::age(nd.mtime, now)) };
                let mut it = match m {
                    Some(x) if x.appid > 0 => {
                        let mut it = self.item(g, Clean::Command, label, note, false);
                        it.cmd = Some(Cmd { text: format!("steam://uninstall/{}", x.appid), shell: "url".into(), admin: false });
                        it
                    }
                    _ => self.item(g, Clean::None, label, format!("{note} · uninstall it in Steam"), false),
                };
                it.mtime = if played > 0 { played } else { nd.mtime };
                items.push(it);
            }
        }
        // other launchers install one folder per game
        let others: [(&str, &str); 7] = [
            ("Program Files\\Epic Games", "the Epic Games Launcher"),
            ("Program Files (x86)\\GOG Galaxy\\Games", "GOG Galaxy"),
            ("GOG Games", "GOG Galaxy or Settings › Apps"),
            ("Program Files\\EA Games", "the EA app"),
            ("Program Files (x86)\\Ubisoft\\Ubisoft Game Launcher\\games", "Ubisoft Connect"),
            ("XboxGames", "Settings › Apps or the Xbox app"),
            ("Program Files\\ModifiableWindowsApps", "Settings › Apps or the Xbox app"),
        ];
        for (rel, how) in others {
            let comps: Vec<&str> = rel.split('\\').collect();
            let Some(dir) = t.resolve_from(t.root, &comps) else { continue };
            for &g in t.children(dir) {
                let nd = t.node(g);
                let name = t.name(g);
                // claimed: an engine (UE_5.x) has a card of its own
                if !nd.is_dir()
                    || nd.alloc < (1 << 30)
                    || name.eq_ignore_ascii_case("Launcher")
                    || name.eq_ignore_ascii_case("DirectXRedist")
                    || self.claimed.contains(&g)
                    || self.excluded(g)
                {
                    continue;
                }
                let note = format!("files last changed {} · uninstall it in {how}", fmt::age(nd.mtime, now));
                items.push(self.item(g, Clean::None, name.to_string(), note, false));
            }
        }
        if items.is_empty() {
            return;
        }
        items.sort_by_key(|i| std::cmp::Reverse(i.size));
        let half_year = now.saturating_sub(180 * DAY);
        let mut ins = self.mk(
            "games",
            "Installed games".into(),
            Category::Games,
            Safety::Review,
            "Games installed through Steam, Epic, GOG, EA, Ubisoft or Xbox. A single modern game often takes 50-150 GB, more than everything else in a profile.",
            "Uninstall in the launcher, so it knows the game is gone; for Steam games Strata opens Steam's uninstall dialog. Saves usually live in the cloud or in Documents / Saved Games and survive an uninstall; reinstalling only costs download time.",
        );
        for it in &items {
            self.claimed.insert(it.node);
        }
        ins.items = items;
        self.push_split(ins, move |_, ins| {
            let n = fmt::count_of(ins.items.len() as u64, "game", "games");
            let idle = ins.items.iter().filter(|i| i.mtime > 0 && i.mtime < half_year).count();
            ins.summary = if idle > 0 { format!("{n} · {idle} not played or updated in 6+ months") } else { n };
            ins.bytes = ins.items.iter().map(|i| i.bytes).sum();
        });
    }

    fn linux_specials(&mut self) {
        let t = self.t;
        let linux = self.linux.clone();
        for (root, distro, _) in linux {
            // snap: disabled revisions are numbered .snap files beyond the newest two
            if let Some(snaps) = t.resolve_from(root, &["var", "lib", "snapd", "snaps"]) {
                let mut by: FxHashMap<String, Vec<u32>> = FxHashMap::default();
                for &c in t.children(snaps) {
                    let nm = t.name(c);
                    if let Some((name, _)) = nm.trim_end_matches(".snap").rsplit_once('_') {
                        by.entry(name.to_string()).or_default().push(c);
                    }
                }
                let mut ins = self.mk(
                    "snap-old",
                    "Old snap revisions".into(),
                    Category::Wsl,
                    Safety::Safe,
                    "Snap keeps previous revisions of every package for rollback.",
                    "Remove disabled revisions with `snap remove <name> --revision=<rev>`; `sudo snap set system refresh.retain=2` limits how many are kept.",
                );
                for (_, mut v) in by {
                    if v.len() < 2 {
                        continue;
                    }
                    v.sort_by_key(|&c| std::cmp::Reverse(t.name(c).trim_end_matches(".snap").rsplit('_').next().and_then(|r| r.parse::<u64>().ok()).unwrap_or(0)));
                    for &old in v[1..].iter().filter(|&&x| !self.excluded(x)) {
                        ins.items.push(self.item(old, Clean::Command, t.name(old).to_string(), String::new(), true));
                    }
                }
                if !ins.items.is_empty() {
                    ins.cmd = Some(Cmd {
                        text: "snap list --all | awk '/disabled/{print $1, $3}' | while read n r; do snap remove \"$n\" --revision=\"$r\"; done".into(),
                        shell: format!("wsl:{distro}"),
                        admin: true,
                    });
                    self.push_split(ins, |_, ins| {
                        ins.bytes = ins.items.iter().map(|i| i.bytes).sum();
                        ins.summary = format!("{} superseded snap revisions", ins.items.len());
                    });
                }
            }
        }
    }
}

/// A rule label with `{star}` (what the rule's first `*` component matched)
/// and `{name}` (the node's own name) filled in.
fn fill_label(label: &str, star: Option<&str>, name: &str) -> String {
    subst(label, |k| match k {
        "star" => Some(star.unwrap_or(name).to_string()),
        "name" => Some(name.to_string()),
        _ => None,
    })
}

/// Replaces every `{key}` that `f` knows in one pass, so a value that itself
/// holds `{…}` is never filled in again; unknown keys stay as written.
fn subst(text: &str, mut f: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len() + 32);
    let mut rest = text;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        match tail.find('}').and_then(|j| f(&tail[1..j]).map(|v| (v, j))) {
            Some((v, j)) => {
                out.push_str(&v);
                rest = &tail[j + 1..];
            }
            None => {
                out.push('{');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Characters cmd.exe acts on when PowerShell hands a bare argument to a
/// .cmd shim (pnpm, npm, conda…): such a value cannot be passed safely.
const CMD_META: &[char] = &['&', '|', '<', '>', '^', '%', '!', '"', '(', ')'];

/// A command for one shell with its placeholders filled in one pass, each
/// value quoted for that shell (`vals`: key → value). `{name}` and `{path}`
/// are arguments of the tool; `{envpath}` is the value of a variable naming
/// one directory, which never reaches a shim. None when a value cannot be
/// passed safely: a leading '-' reads as an option, an argument on Windows
/// must not hold characters cmd.exe acts on, and a variable must not hold
/// list separators (`CONDA_PKGS_DIRS=a,b` names two directories).
pub fn fill_cmd(text: &str, linux: bool, vals: &[(&str, &str)]) -> Option<String> {
    let mut ok = true;
    let out = subst(text, |k| {
        let v = vals.iter().find(|x| x.0 == k)?.1;
        let bad = v.is_empty() || v.starts_with('-') || if k == "envpath" { v.contains([',', ';']) } else { !linux && v.contains(CMD_META) };
        ok &= !bad;
        Some(if linux { sh_arg(v) } else { ps_arg(v) })
    });
    ok.then_some(out)
}

/// What the first wildcard component of a location rule matched for `node`
/// (the rule's components after the template map onto `node`'s ancestors).
fn rule_star(t: &Tree, r: &LocRule, node: u32) -> Option<String> {
    let rest = r.path.split_once(['\\', '/']).map(|x| x.1).unwrap_or("");
    let comps: Vec<&str> = rest.split(['\\', '/']).filter(|c| !c.is_empty()).collect();
    let i = comps.iter().position(|c| c.contains(['*', '?']))?;
    let mut n = node;
    for up in i + 1..comps.len() {
        n = match t.parent(n) {
            Some(p) => p,
            // above the root of a folder scan: in the root's own path
            None => return trim_sep(&t.info.root_path).rsplit(['\\', '/']).nth(comps.len() - up).map(str::to_string),
        };
    }
    Some(t.name(n).to_string())
}

/// The shell for commands on one side: PowerShell on Windows, bash in a distro.
fn shell_of(side: &Option<String>) -> String {
    match side {
        Some(d) => format!("wsl:{d}"),
        None => "powershell".into(),
    }
}

/// The card command `c` as it runs for items on `side`, or None when its
/// shell cannot reach that side: "powershell" is Windows only, "wsl" any
/// distro, "wsl:<distro>" that one, "any" either.
fn cmd_on(c: &Cmd, side: &Option<String>) -> Option<Cmd> {
    let shell = match (c.shell.as_str(), side) {
        ("url", _) | ("powershell", None) => c.shell.clone(),
        ("any", s) => shell_of(s),
        ("wsl", Some(d)) => format!("wsl:{d}"),
        (sh, Some(d)) if sh.strip_prefix("wsl:") == Some(d.as_str()) => c.shell.clone(),
        _ => return None,
    };
    Some(Cmd { shell, ..c.clone() })
}

/// A command item no command reaches is not offered: the card's command
/// (`card`) stands in only for items on its own side.
fn runnable(it: &mut Item, card: &Option<Cmd>, side: &Option<String>) {
    let reached = it.cmd.is_some() || card.as_ref().is_some_and(|c| c.shell == "url" || c.shell == shell_of(side));
    if it.clean == Clean::Command && !reached {
        (it.clean, it.selected) = (Clean::None, false);
    }
}

/// A card's how-to with the reminder that WSL space needs a compaction.
fn with_space_note(how: &str) -> String {
    if how.is_empty() {
        kb::WSL_SPACE_NOTE.to_string()
    } else {
        format!("{how} {}", kb::WSL_SPACE_NOTE)
    }
}

/// Direct children of `dir` not modified for `days`, skipping entries that
/// belong to running sessions in Linux temp folders (tmux, ssh-agent,
/// systemd private dirs, X11 sockets).
pub fn older_than(t: &Tree, dir: u32, days: u32, now: u32) -> Vec<u32> {
    let cutoff = now.saturating_sub(days * DAY);
    let linux = t.info.linux || t.node(dir).flags & flags::LINUX != 0;
    t.children(dir)
        .iter()
        .copied()
        .filter(|&c| {
            let nd = t.node(c);
            if nd.flags & (flags::DELETED | flags::VIRTUAL) != 0 || nd.mtime >= cutoff {
                return false;
            }
            if linux {
                let n = t.name(c);
                const KEEP: &[&str] = &["tmux-", "ssh-", "systemd-private-", "snap-private-tmp", "vscode-", "wsl", "pulse-", "dbus-", "krb5cc", "runtime-"];
                if n.starts_with('.') || KEEP.iter().any(|k| n.starts_with(k)) || n.ends_with(".sock") || n.ends_with(".pid") || n.ends_with(".lock") {
                    return false;
                }
            }
            true
        })
        .collect()
}

/// A Hugging Face hub cache: holds `models--org--name` / `datasets--…`
/// folders with `snapshots` inside.
fn is_hf_hub(t: &Tree, dir: u32) -> bool {
    t.children(dir).iter().any(|&c| {
        let nm = t.name_bytes(c);
        (nm.starts_with(b"models--") || nm.starts_with(b"datasets--")) && t.find_child_exact(c, "snapshots").is_some()
    })
}

/// tmp, temp, scratch, optionally followed by a digit, '-', '_' or space
/// (so "templates" and "temperature" don't match).
fn scratch_name(n: &str) -> bool {
    let l = n.to_ascii_lowercase();
    ["scratch", "temp", "tmp"]
        .iter()
        .any(|p| l.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '_' || c == ' ')))
}

/// Calls `f` for every file of at least `min` allocated bytes below `root`.
/// Children are sorted by size, so the walk stops at the first smaller one.
fn big_files(t: &Tree, root: u32, min: u64, descend_containers: bool, mut f: impl FnMut(u32)) {
    let mut stack = vec![root];
    while let Some(d) = stack.pop() {
        for &c in t.children(d) {
            let nd = t.node(c);
            if nd.alloc < min && nd.flags & flags::NO_TOTALS == 0 {
                break;
            }
            if nd.flags & (flags::DELETED | flags::VIRTUAL) != 0 || nd.alloc < min {
                continue;
            }
            if nd.child_count > 0 && (nd.is_dir() || descend_containers) {
                stack.push(c);
            }
            if !nd.is_dir() {
                f(c);
            }
        }
    }
}

/// Numeric-aware version key: "1.0.9186" → [1, 0, 9186].
fn version_key(v: &str) -> Vec<u64> {
    v.split(|c: char| !c.is_ascii_digit()).filter(|x| !x.is_empty()).map(|x| x.parse().unwrap_or(0)).collect()
}

fn ins_count_stable(kids: &[u32], t: &Tree) -> usize {
    kids.iter().filter(|&&k| t.name(k).starts_with("stable-")).count()
}

fn group_summary(g: &Group, items: &[Item], now: u32) -> String {
    let n = items.len();
    let mut s = if n == 1 {
        items[0].label.clone()
    } else {
        // the biggest few by name ("Chrome › Default › …" counts as Chrome), so the card says what is inside
        let mut seen: FxHashSet<&str> = FxHashSet::default();
        let mut names: Vec<&str> = Vec::new();
        for it in items {
            let l = it.label.split(" \u{203a} ").next().unwrap_or(&it.label);
            if seen.insert(l) && names.len() < 3 {
                names.push(l);
            }
        }
        let more = seen.len() - names.len();
        if more > 0 {
            format!("{} and {more} more", names.join(", "))
        } else {
            names.join(", ")
        }
    };
    if g.project_based {
        let idle = items.iter().filter(|i| now.saturating_sub(i.mtime) >= 60 * DAY).count();
        if idle > 0 {
            s.push_str(&format!(" · {idle} untouched for 2+ months"));
        }
    }
    let shared: u64 = items.iter().map(|i| i.shared).sum();
    if shared > (128 << 20) {
        s.push_str(&format!(" · {} hard-linked elsewhere (not freed)", fmt::size(shared)));
    }
    s
}

/// Trim (when a distro is given), stop Docker Desktop and WSL, then compact
/// the virtual disk with diskpart. Runs elevated.
pub fn compact_script(distro: &str, path: &str) -> String {
    compact_script_all(&[(distro.to_string(), path.to_string())])
}

/// Compacts several disks in one go: every trim first, one shutdown, then
/// diskpart for each disk in turn (WSL must stay down while it runs).
pub fn compact_script_all(disks: &[(String, String)]) -> String {
    let each: Vec<String> = disks.iter().map(|d| compact_disk(&d.1)).collect();
    format!("{}; {}", compact_prepare(disks), each.join("; "))
}

/// What comes before `compact_disk`: the trims of the disks with a distro,
/// then Docker Desktop and WSL are stopped.
pub fn compact_prepare(disks: &[(String, String)]) -> String {
    let mut s = String::new();
    for (d, _) in disks {
        if !d.is_empty() {
            s.push_str(&format!("wsl -d {} -u root -- fstrim -av; ", ps_arg(d)));
        }
    }
    s.push_str("Get-Process 'Docker Desktop','com.docker.backend','com.docker.build' -ErrorAction SilentlyContinue | Stop-Process -Force; wsl --shutdown");
    s
}

/// Compacts one virtual disk with diskpart, once nothing uses it.
pub fn compact_disk(path: &str) -> String {
    // a fresh temp file per disk, so two windows never share a diskpart script
    format!(
        "$s = New-TemporaryFile; Set-Content -Encoding ascii $s \"select vdisk file=`\"{}`\"`nattach vdisk readonly`ncompact vdisk`ndetach vdisk\"; diskpart /s $s; Remove-Item $s",
        ps_dq_escape(path)
    )
}

/// Only letters, digits and `._-/`: safe to put on any command line as is
/// (Hugging Face repo ids, WSL distro names).
pub fn plain_token(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
}

/// One PowerShell argument: as is when plain, single-quoted otherwise (also
/// with a leading '-', which PowerShell would read as a parameter name).
pub fn ps_arg(s: &str) -> String {
    if plain_token(s) && !s.starts_with('-') {
        s.to_string()
    } else {
        ps_single_quoted(s)
    }
}

/// One POSIX shell argument: as is when plain, single-quoted otherwise.
pub fn sh_arg(s: &str) -> String {
    if plain_token(s) && !s.starts_with('-') {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Text for inside a PowerShell "…" string: backtick-escapes every character
/// PowerShell treats as special there, typographic quotes included.
pub fn ps_dq_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        if matches!(ch, '`' | '$' | '"' | '\u{201C}' | '\u{201D}' | '\u{201E}') {
            out.push('`');
        }
        out.push(ch);
    }
    out
}

/// A PowerShell '…' literal: every single-quote character, typographic ones
/// included, is doubled.
pub fn ps_single_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(ch);
        }
        out.push(ch);
    }
    out.push('\'');
    out
}

/// Knowledge for a single node ("What is this?").
#[derive(Clone, Debug, Default)]
pub struct Explanation {
    pub title: String,
    pub what: String,
    pub how: String,
    pub safety: Option<Safety>,
}

pub fn explain(t: &Tree, id: u32, a: &Analysis) -> Option<Explanation> {
    if let Some(k) = a.known.get(&id) {
        match *k {
            Known::Loc(i) if i < kb::LOCATIONS.len() => {
                let r = &kb::LOCATIONS[i];
                let g = kb::GROUPS.iter().find(|g| g.id == r.group);
                let title = if r.label.is_empty() {
                    g.map(|g| g.title).unwrap_or("").to_string()
                } else if r.label.contains('{') {
                    fill_label(r.label, rule_star(t, r, id).as_deref(), t.name(id))
                } else {
                    r.label.to_string()
                };
                return Some(Explanation {
                    title,
                    what: if r.what.is_empty() { g.map(|g| g.what).unwrap_or("").to_string() } else { r.what.to_string() },
                    how: if r.how.is_empty() { g.map(|g| g.how).unwrap_or("").to_string() } else { r.how.to_string() },
                    safety: Some(r.safety),
                });
            }
            Known::Name(i) => {
                let r = &kb::NAMES[i];
                let g = kb::GROUPS.iter().find(|g| g.id == r.group);
                return Some(Explanation {
                    title: g.map(|g| g.title).unwrap_or(r.group).to_string(),
                    what: g.map(|g| g.what).unwrap_or("").to_string(),
                    how: g.map(|g| g.how).unwrap_or("").to_string(),
                    safety: Some(r.safety),
                });
            }
            _ => {}
        }
    }
    let nd = t.node(id);
    if nd.flags & flags::SLACK != 0 {
        return Some(Explanation { title: "Unused space inside the virtual disk".into(), what: kb::SLACK_WHAT.into(), how: kb::SLACK_HOW.into(), safety: Some(Safety::Safe) });
    }
    if nd.flags & flags::META != 0 {
        return Some(Explanation { title: "Filesystem metadata".into(), what: kb::META_WHAT.into(), how: String::new(), safety: Some(Safety::Info) });
    }
    if nd.flags & flags::FREE != 0 {
        return Some(Explanation { title: "Free space".into(), what: "Unallocated space on this volume.".into(), how: String::new(), safety: None });
    }
    if nd.flags & flags::UNACCOUNTED != 0 && t.info.method == crate::tree::ScanMethod::Image && t.name(id) != "Unaccounted space" {
        return Some(Explanation { title: "Partition not read".into(), what: kb::UNREAD_VOLUME_WHAT.into(), how: String::new(), safety: Some(Safety::Info) });
    }
    if nd.flags & flags::UNACCOUNTED != 0 {
        return Some(Explanation { title: "Not attributed to files".into(), what: kb::UNACCOUNTED_WHAT.into(), how: String::new(), safety: Some(Safety::Info) });
    }
    let nm = t.name(id);
    let ln = lower(nm);
    let at_root = t.parent(id) == Some(t.root) && !t.info.linux && nd.flags & flags::LINUX == 0;
    for e in kb::NAMED {
        if e.root_only && !at_root {
            continue;
        }
        if glob_match(e.name, &ln) {
            return Some(Explanation { title: e.title.to_string(), what: e.what.to_string(), how: e.how.to_string(), safety: Some(e.safety) });
        }
    }
    if nd.flags & flags::CONTAINER != 0 || ln.ends_with(".vhdx") {
        return Some(Explanation { title: "Virtual hard disk".into(), what: kb::WSL_DISK_WHAT.into(), how: String::new(), safety: Some(Safety::Info) });
    }
    if nd.flags & flags::HARDLINK != 0 {
        return Some(Explanation {
            title: "Hard-linked file".into(),
            what: "This file has several names. Its bytes are stored once and counted at one location only, so deleting just this name frees nothing while another name remains."
                .into(),
            how: String::new(),
            safety: None,
        });
    }
    if nd.flags & flags::CLOUD != 0 {
        return Some(Explanation {
            title: "Cloud placeholder".into(),
            what: "This file lives in the cloud (OneDrive or another sync provider) and takes little or no local space until opened.".into(),
            how: String::new(),
            safety: None,
        });
    }
    let k = t.kind(id);
    if !nd.is_dir() && k == Kind::Model {
        return Some(Explanation { title: "Model weights".into(), what: kb::MODEL_FILE_WHAT.into(), how: String::new(), safety: Some(Safety::Review) });
    }
    None
}

/// Directory names treated as build artifacts when computing project activity.
pub fn is_artifact_name(n: &str) -> bool {
    kb::ARTIFACT_NAMES.contains(&lower(n).as_str())
}

pub fn node_label(t: &Tree, id: u32) -> String {
    if id == NONE {
        return String::new();
    }
    t.name(id).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::{TreeBuilder, TreeInfo};

    const MB: u64 = 1 << 20;

    fn env() -> Env {
        Env { now: 30_000_000, min_bytes: 1, user: Some("me".into()), large_file: 1 << 30, ..Default::default() }
    }

    fn file(b: &mut TreeBuilder, p: u32, n: &str, sz: u64) {
        b.push(p, n, 0, sz, sz, 20_000_000);
    }

    fn dir(b: &mut TreeBuilder, p: u32, n: &str) -> u32 {
        b.push(p, n, flags::DIR, 0, 0, 20_000_000)
    }

    fn ids(a: &Analysis) -> Vec<&str> {
        a.insights.iter().map(|i| i.id.as_str()).collect()
    }

    #[test]
    fn data_drive_root_is_not_system() {
        // D:\AMD and D:\ESD on a data volume are user folders, not installer leftovers
        let mut b = TreeBuilder::new(true);
        let r = b.push(NONE, "D:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        let amd = dir(&mut b, r, "AMD");
        file(&mut b, amd, "rocm.zip", 900 * MB);
        let esd = dir(&mut b, r, "ESD");
        file(&mut b, esd, "data.csv", 300 * MB);
        let t = b.finalize(TreeInfo { root_path: "D:\\".into(), ..Default::default() });
        let a = analyze(&t, &env());
        assert!(!ids(&a).contains(&"driver-leftovers"), "{:?}", ids(&a));
        assert!(!ids(&a).contains(&"windows-update"), "{:?}", ids(&a));
    }

    #[test]
    fn installed_apps_are_left_alone() {
        let mut b = TreeBuilder::new(true);
        let r = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        let w = dir(&mut b, r, "Windows");
        dir(&mut b, w, "System32");
        let u = dir(&mut b, r, "Users");
        let me = dir(&mut b, u, "me");
        let ad = dir(&mut b, me, "AppData");
        let local = dir(&mut b, ad, "Local");
        let progs = dir(&mut b, local, "Programs");
        let app = dir(&mut b, progs, "cursor");
        let res = dir(&mut b, app, "resources");
        let appd = dir(&mut b, res, "app");
        file(&mut b, appd, "package.json", 1000);
        let nm = dir(&mut b, appd, "node_modules");
        file(&mut b, nm, "big.node", 200 * MB);
        // a real project next to it
        let code = dir(&mut b, me, "code");
        let proj = dir(&mut b, code, "web");
        file(&mut b, proj, "package.json", 1000);
        let pnm = dir(&mut b, proj, "node_modules");
        file(&mut b, pnm, "lib.js", 50 * MB);
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let a = analyze(&t, &env());
        let nmi = a.insights.iter().find(|i| i.id == "node_modules").expect("node_modules insight");
        assert_eq!(nmi.items.len(), 1);
        assert_eq!(nmi.items[0].label, "web");
    }

    #[test]
    fn finds_artifacts_inside_wsl() {
        let mut b = TreeBuilder::new(true);
        let r = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        let d = dir(&mut b, r, "wsl");
        file(&mut b, d, "ext4.vhdx", 2048 * MB);
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let vhdx = t.resolve("wsl\\ext4.vhdx").unwrap();
        let mut lb = TreeBuilder::new(false);
        let lr = lb.push(NONE, "/", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        lb.root = lr;
        let home = lb.push(lr, "home", flags::DIR, 0, 0, 0);
        let me = lb.push(home, "me", flags::DIR, 0, 0, 0);
        let p = lb.push(me, "api", flags::DIR, 0, 0, 0);
        lb.push(p, "Cargo.toml", 0, 1000, 4096, 20_000_000);
        let tg = lb.push(p, "target", flags::DIR, 0, 0, 20_000_000);
        lb.push(tg, "app.rlib", 0, 900 * MB, 900 * MB, 20_000_000);
        let info = crate::codec::HelperInfo { total_bytes: 1 << 40, free_bytes: (1 << 40) - (1 << 30), used_bytes: 1 << 30, ..Default::default() };
        t.graft(vhdx, &crate::wsl::wrap_for_graft(lb, &info, 2048 * MB, "Ubuntu"), "Ubuntu");
        let a = analyze(&t, &env());
        let rt = a.insights.iter().find(|i| i.id == "rust-target@wsl:Ubuntu").expect("rust target inside WSL");
        assert_eq!(rt.items[0].label, "api");
        assert_eq!(rt.distro.as_deref(), Some("Ubuntu"));
        assert!(t.path(rt.items[0].node).starts_with("\\\\wsl.localhost\\Ubuntu\\"));
    }

    fn win_tree() -> (TreeBuilder, u32) {
        let mut b = TreeBuilder::new(true);
        let r = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        let w = dir(&mut b, r, "Windows");
        dir(&mut b, w, "System32");
        (b, r)
    }

    #[test]
    fn vs_installer_cache_is_suggested_and_keeps_instances() {
        let (mut b, r) = win_tree();
        let pk = mkdirs(&mut b, r, "ProgramData/Microsoft/VisualStudio/Packages");
        let inst = mkdirs(&mut b, pk, "_Instances/8f3e5ef0");
        file(&mut b, inst, "state.json", 3 * MB);
        let p1 = dir(&mut b, pk, "Microsoft.VisualStudio.Component.Foo,version=17.14.1");
        file(&mut b, p1, "payload.vsix", 900 * MB);
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let pk = t.resolve("ProgramData\\Microsoft\\VisualStudio\\Packages").unwrap();
        let inst = t.resolve("ProgramData\\Microsoft\\VisualStudio\\Packages\\_Instances").unwrap();
        let mut e = env();
        // the keep holds whether or not the records are excluded from insights
        for excluded in [vec![], vec![lower(&t.path(inst))]] {
            e.excluded = excluded;
            let a = analyze(&t, &e);
            let ins = a.insights.iter().find(|i| i.id == "dev-installers").expect("dev-installers card");
            assert_eq!(ins.safety, Safety::Safe);
            assert_eq!(ins.items.len(), 1);
            let cache = &ins.items[0];
            assert!(cache.node == pk && cache.selected && cache.admin && cache.clean == Clean::Delete);
            assert_eq!(cache.keep, vec![inst]);
            assert_eq!(cache.note, "keeps _Instances");
            // the records are not counted as freed
            assert_eq!(cache.bytes, t.exclusive_alloc(pk) - t.exclusive_alloc(inst));
            assert_eq!(explain(&t, pk, &a).and_then(|e| e.safety), Some(Safety::Safe));
        }
        assert_eq!(explain(&t, inst, &analyze(&t, &env())).map(|e| e.title), Some("Visual Studio instance records".into()));
    }

    #[test]
    fn crash_dumps_cover_wsl_and_service_dumps() {
        let mut b = TreeBuilder::new(true);
        let r = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        let w = dir(&mut b, r, "Windows");
        let s32 = dir(&mut b, w, "System32");
        let sysd = mkdirs(&mut b, s32, "config/systemprofile/AppData/Local/CrashDumps");
        file(&mut b, sysd, "svchost.exe.1204.dmp", 200 * MB);
        let lsd = mkdirs(&mut b, w, "ServiceProfiles/LocalService/AppData/Local/CrashDumps");
        file(&mut b, lsd, "audiodg.exe.88.dmp", 100 * MB);
        let local = mkdirs(&mut b, r, "Users/me/AppData/Local");
        let temp = dir(&mut b, local, "Temp");
        file(&mut b, temp, "old.tmp", 50 * MB);
        let wc = dir(&mut b, temp, "wsl-crashes");
        file(&mut b, wc, "wsl-crash-1-_usr_bin_rg-6.dmp", 900 * MB);
        let wer = mkdirs(&mut b, local, "Microsoft/Windows/WER/ReportArchive");
        file(&mut b, wer, "memory.hdmp", 30 * MB);
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let a = analyze(&t, &env());
        let card = a.insights.iter().find(|i| i.id == "crash-dumps").expect("crash-dumps card");
        let wc = t.resolve("Users\\me\\AppData\\Local\\Temp\\wsl-crashes").unwrap();
        let it = card.items.iter().find(|i| i.node == wc).expect("wsl-crashes item");
        assert_eq!(it.label, "WSL crash dumps");
        assert!(it.selected && it.clean == Clean::Contents && !it.admin);
        assert_eq!(it.bytes, 900 * MB);
        // Temp, cleaned by age, holds the old folder too but does not count it again
        let temp = t.resolve("Users\\me\\AppData\\Local\\Temp").unwrap();
        let tc = a.insights.iter().find(|i| i.id == "temp").expect("temp card");
        let tmp = tc.items.iter().find(|i| i.node == temp).expect("temp item");
        assert_eq!((tmp.bytes, tmp.size), (50 * MB, 950 * MB));
        let mut labels: Vec<&str> = card.items.iter().map(|i| i.label.as_str()).collect();
        labels.sort();
        assert_eq!(labels, ["Service crash dumps (LocalService)", "Service crash dumps (SYSTEM)", "User error reports", "WSL crash dumps"]);
        assert!(card.items.iter().filter(|i| i.label.starts_with("Service")).all(|i| i.admin));
        // per-user error reports left the Temporary files card
        assert!(tc.items.iter().all(|x| x.label != "User error reports"));
        // "What is this?" explains the folder itself
        let e = explain(&t, wc, &a).unwrap();
        assert_eq!(e.title, "WSL crash dumps");
        assert!(e.what.contains("WSL") && e.how.contains("maxCrashDumpCount"));
    }

    /// Fills a SoftwareDistribution folder like the one reported in #21: an
    /// installed update with its checkpoint, a later one not installed yet,
    /// and downloads that are no cumulative updates.
    fn update_downloads(b: &mut TreeBuilder, sd: u32) {
        let store = dir(b, sd, "DataStore");
        file(b, store, "DataStore.edb", 45 * MB);
        let dl = dir(b, sd, "Download");
        let done = dir(b, dl, "42b16667ca4781c7");
        let meta = dir(b, done, "Metadata");
        for (kb, mb) in [("KB5127648", 1800), ("KB5043080", 900)] {
            let m = dir(b, meta, &format!("Windows11.0-{kb}-x64"));
            file(b, m, "update.cat", mb * MB);
        }
        for v in ["26100.1742.1.10", "26100.9711.1.30"] {
            let x = mkdirs(b, done, &format!("Package_for_RollupFix~~amd64~~{v}/$dpx$.tmp"));
            file(b, x, "job.xml", 50 * MB);
        }
        let next = dir(b, dl, "c54b01c4ed09cbab");
        file(b, next, "Windows11.0-KB5143579-x64.mumx.esd", 600 * MB);
        dir(b, next, "Package_for_RollupFix~~amd64~~26100.10251.1.1");
        let net = dir(b, dl, "0f3c5a7788990011");
        file(b, net, "Windows11.0-KB5140001-x64-NDP481.cab", 70 * MB);
        let shared = dir(b, dl, "SharedFileCache");
        file(b, shared, "a1b2", 30 * MB);
    }

    fn running(ubr: u32) -> Env {
        Env { windows: Some(RunningWindows { dir: "C:\\WINDOWS".into(), build: 26300, ubr }), ..env() }
    }

    /// The update card's items: label, note, bytes in MB, ticked.
    fn update_items(a: &Analysis) -> Vec<(&str, &str, u64, bool)> {
        a.insights.iter().filter(|i| i.id == "windows-update").flat_map(|i| &i.items).map(|i| (i.label.as_str(), i.note.as_str(), i.bytes / MB, i.selected)).collect()
    }

    #[test]
    fn installed_updates_are_told_from_waiting_ones() {
        let mut b = TreeBuilder::new(true);
        let r = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        let w = dir(&mut b, r, "Windows");
        dir(&mut b, w, "System32");
        let sd = dir(&mut b, w, "SoftwareDistribution");
        update_downloads(&mut b, sd);
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let dl = "Windows\\SoftwareDistribution\\Download";
        let node = |p: &str| t.resolve(&format!("{dl}\\{p}")).unwrap();
        const DONE: (&str, &str, u64, bool) = ("Installed update 26100.9711", "KB5127648, KB5043080 \u{b7} already installed", 2800, true);

        let a = analyze(&t, &running(9711));
        assert_eq!(update_items(&a), [DONE, ("Windows Update downloads", "keeps update 26100.10251, not installed yet", 100, true)]);
        let it = item_at(&a, node("42b16667ca4781c7"));
        assert!(it.clean == Clean::Delete && it.admin && it.keep.is_empty());
        // cleaning the folder around it leaves the waiting update alone
        let it = item_at(&a, t.resolve(dl).unwrap());
        assert_eq!((&it.clean, &it.keep), (&Clean::Contents, &vec![node("c54b01c4ed09cbab")]));

        // after the restart both are installed
        let a = analyze(&t, &running(10251));
        let labels: Vec<&str> = update_items(&a).iter().map(|i| i.0).collect();
        assert_eq!(labels, ["Installed update 26100.9711", "Installed update 26100.10251", "Windows Update downloads"]);
        assert!(item_at(&a, t.resolve(dl).unwrap()).keep.is_empty());

        // before the first of them, neither is
        let a = analyze(&t, &running(9000));
        assert_eq!(update_items(&a).len(), 1);
        assert_eq!(item_at(&a, t.resolve(dl).unwrap()).keep.len(), 2);

        // an excluded update is not listed
        let ex = Env { excluded: vec![lower(&t.path(node("42b16667ca4781c7")))], ..running(9711) };
        assert!(update_items(&analyze(&t, &ex)).iter().all(|i| i.0 == "Windows Update downloads"));

        // another Windows' drive, or a version that is not known: the folder as a whole
        let other = Env { windows: Some(RunningWindows { dir: "D:\\Windows".into(), build: 26300, ubr: 9711 }), ..env() };
        for e in [other, env()] {
            assert_eq!(update_items(&analyze(&t, &e)), [("Windows Update downloads", "", 3500, true)]);
        }
    }

    #[test]
    fn windows_rules_match_in_a_scan_of_part_of_windows() {
        let scan = |root: &str, f: &dyn Fn(&mut TreeBuilder, u32)| {
            let mut b = TreeBuilder::new(true);
            let r = b.push(NONE, root, flags::DIR | flags::FS_ROOT, 0, 0, 0);
            b.root = r;
            f(&mut b, r);
            b.finalize(TreeInfo { root_path: root.into(), ..Default::default() })
        };
        // the report's own case: a tab opened on SoftwareDistribution
        let t = scan("c:\\Windows\\SoftwareDistribution\\", &update_downloads);
        let a = analyze(&t, &running(9711));
        assert_eq!(update_items(&a).iter().map(|i| (i.0, i.2)).collect::<Vec<_>>(), [("Installed update 26100.9711", 2800), ("Windows Update downloads", 100)]);
        assert_eq!(explain(&t, t.resolve("Download").unwrap(), &a).unwrap().title, "Windows Update downloads");
        assert!(update_items(&analyze(&t, &env())).is_empty());

        // on the download folder itself: what is in it, not the tab's own folder
        let t = scan("C:\\Windows\\SoftwareDistribution\\Download", &|b, r| {
            let x = mkdirs(b, r, "42b16667ca4781c7/Package_for_RollupFix~~amd64~~26100.9711.1.30");
            file(b, x, "job.xml", 50 * MB);
        });
        assert_eq!(update_items(&analyze(&t, &running(9711))), [("Installed update 26100.9711", "already installed", 50, true)]);

        // on the Windows folder, whose own subfolders are none of the drive's (C:\\AMD, C:\\ProgramData)
        let t = scan("C:\\Windows", &|b, r| {
            for d in ["Minidump", "AMD", "ServiceProfiles/LocalService/AppData/Local/CrashDumps"] {
                let x = mkdirs(b, r, d);
                file(b, x, "x.dmp", 90 * MB);
            }
        });
        let a = analyze(&t, &running(9711));
        let mut found: Vec<&str> = a.insights.iter().flat_map(|i| &i.items).map(|i| i.label.as_str()).collect();
        found.sort_unstable();
        assert_eq!(found, ["Minidumps", "Service crash dumps (LocalService)"]);

        // a wildcard above the scanned folder still names the item
        let t = scan("C:\\Windows\\ServiceProfiles\\LocalService\\AppData", &|b, r| {
            let x = mkdirs(b, r, "Local/CrashDumps");
            file(b, x, "x.dmp", 90 * MB);
        });
        let a = analyze(&t, &running(9711));
        assert_eq!(a.insights[0].items[0].label, "Service crash dumps (LocalService)");
        assert_eq!(explain(&t, t.resolve("Local\\CrashDumps").unwrap(), &a).unwrap().title, "Service crash dumps (LocalService)");

        // a folder that only starts like it
        let t = scan("C:\\Windows.old\\SoftwareDistribution", &update_downloads);
        assert!(update_items(&analyze(&t, &running(9711))).is_empty());
    }

    /// Issue #22: WSLg's Remote Desktop client leaves a trace of 10 MB per start.
    #[test]
    fn remote_desktop_client_traces_keep_the_newest() {
        const T: u32 = 29_000_000;
        let trace = |s: &str| format!("RdClientAutoTrace-WppAutoTrace-{s}.etl");
        let build = |traces: &[(&str, u32)]| {
            let (mut b, r) = win_tree();
            let temp = mkdirs(&mut b, r, "Users/me/AppData/Local/Temp");
            file(&mut b, temp, "old.tmp", 50 * MB);
            let d = mkdirs(&mut b, temp, "DiagOutputDir/RdClientAutoTrace");
            for &(s, mtime) in traces {
                b.push(d, &trace(s), 0, 10 * MB, 10 * MB, mtime);
            }
            b.push(d, "MSRDCEventProcessor_1.etl", 0, 4096, 4096, T - 9000);
            b.push(d, "MSRDCEventProcessor_2.etl", 0, 4096, 4096, T);
            b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() })
        };
        const DIR: &str = "Users\\me\\AppData\\Local\\Temp\\DiagOutputDir\\RdClientAutoTrace";
        // the last two were started 30 seconds apart, in the same minute; the newest is neither first nor last
        let t = build(&[("20261220-101249-100", T - 6000), ("20261224-055751-307", T), ("20261224-055721-900", T), ("20261222-094249-200", T - 3000)]);
        let mut e = env();
        e.now = T + 10;
        let a = analyze(&t, &e);
        let card = a.insights.iter().find(|i| i.id == "temp").expect("temp card");
        let d = t.resolve(DIR).unwrap();
        let it = card.items.iter().find(|i| i.node == d).expect("traces item");
        assert!(it.selected && it.clean == Clean::Contents && !it.admin);
        let mut kept: Vec<&str> = it.keep.iter().map(|&c| t.name(c)).collect();
        kept.sort();
        assert_eq!(kept, ["MSRDCEventProcessor_2.etl", &trace("20261224-055751-307")]);
        assert_eq!(it.note, "keeps the newest");
        assert_eq!((it.bytes, it.size), (30 * MB + 4096, 40 * MB + 8192));
        // Temp by age (recent traces: only its own old file) does not count them
        let temp = t.resolve("Users\\me\\AppData\\Local\\Temp").unwrap();
        assert_eq!(item_at(&a, temp).bytes, 50 * MB);
        // once all are older than a week the sweep goes around the folder, the kept traces included
        e.now = T + 10 * DAY;
        let a = analyze(&t, &e);
        assert_eq!((item_at(&a, temp).bytes, item_at(&a, d).bytes), (50 * MB, 30 * MB + 4096));
        // "What is this?" explains the folder and the one around it
        let x = explain(&t, d, &a).unwrap();
        assert!(x.what.contains("WSLg") && x.how.contains(".wslgconfig"));
        assert_eq!(explain(&t, t.parent(d).unwrap(), &a).map(|x| x.title), Some("Remote Desktop client diagnostics".into()));

        // a single trace is the running client's: nothing to offer
        e.now = T + 10;
        let t = build(&[("20261224-055751-307", T)]);
        let a = analyze(&t, &e);
        let d = t.resolve(DIR).unwrap();
        assert!(a.insights.iter().flat_map(|i| &i.items).all(|i| i.node != d));
    }

    #[test]
    fn unreal_engine_caches_are_recognized() {
        let (mut b, r) = win_tree();
        let local = mkdirs(&mut b, r, "Users/me/AppData/Local");
        let ue = dir(&mut b, local, "UnrealEngine");
        let common = dir(&mut b, ue, "Common");
        let ddc = dir(&mut b, common, "DerivedDataCache");
        let d1 = mkdirs(&mut b, ddc, "0/1");
        file(&mut b, d1, "a.udd", 3000 * MB);
        let zen = mkdirs(&mut b, common, "Zen/Data");
        file(&mut b, zen, "cas.ucas", 2000 * MB);
        // an installed engine's own writable folders: Intermediate is a cache, Saved holds settings
        let ver = dir(&mut b, ue, "5.8");
        let d6 = dir(&mut b, ver, "Intermediate");
        file(&mut b, d6, "ShaderAutogen.ush", 120 * MB);
        let d7 = dir(&mut b, ver, "Saved");
        file(&mut b, d7, "EditorSettings.ini", 100 * MB);
        // the launcher's engine install is no game
        let epic = mkdirs(&mut b, r, "Program Files/Epic Games");
        let d8 = dir(&mut b, epic, "UE_5.8");
        file(&mut b, d8, "UnrealEditor.exe", 2048 * MB);
        let d9 = dir(&mut b, epic, "SomeGame");
        file(&mut b, d9, "Game.pak", 2048 * MB);
        // an engine built from source
        let src = mkdirs(&mut b, r, "src/UnrealEngine");
        file(&mut b, src, "GenerateProjectFiles.bat", 1);
        let eng = dir(&mut b, src, "Engine");
        let d2 = dir(&mut b, eng, "Intermediate");
        file(&mut b, d2, "x.obj", 900 * MB);
        let d3 = dir(&mut b, eng, "DerivedDataCache");
        file(&mut b, d3, "y.udd", 400 * MB);
        let d4 = dir(&mut b, eng, "Source");
        file(&mut b, d4, "z.cpp", 10 * MB);
        // an installed engine outside Program Files ships libraries in Intermediate
        let inst = mkdirs(&mut b, r, "Epic/UE_5.4/Engine");
        let d5 = dir(&mut b, inst, "Intermediate");
        file(&mut b, d5, "lib.lib", 900 * MB);
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let a = analyze(&t, &env());
        let card = a.insights.iter().find(|i| i.id == "game-engine").expect("game-engine card");
        let at = |p: &str| card.items.iter().find(|i| i.node == t.resolve(p).unwrap());
        let it = at("Users\\me\\AppData\\Local\\UnrealEngine\\Common\\DerivedDataCache").expect("shared DDC");
        assert_eq!((it.label.as_str(), it.clean.clone(), it.bytes), ("Unreal shared DerivedDataCache", Clean::Delete, 3000 * MB));
        let it = at("Users\\me\\AppData\\Local\\UnrealEngine\\Common\\Zen\\Data").expect("Zen store");
        assert_eq!((it.label.as_str(), it.bytes), ("Unreal Zen cache", 2000 * MB));
        assert!(at("src\\UnrealEngine\\Engine\\Intermediate").is_some());
        assert!(at("src\\UnrealEngine\\Engine\\DerivedDataCache").is_some());
        assert!(at("src\\UnrealEngine\\Engine\\Source").is_none());
        assert!(at("Epic\\UE_5.4\\Engine\\Intermediate").is_none());
        let it = at("Users\\me\\AppData\\Local\\UnrealEngine\\5.8\\Intermediate").expect("engine intermediate files");
        assert_eq!((it.label.as_str(), it.bytes), ("Unreal 5.8 intermediate files", 120 * MB));
        assert!(at("Users\\me\\AppData\\Local\\UnrealEngine\\5.8\\Saved").is_none());
        assert_eq!(card.items.len(), 5);
        // the engine install has a card of its own, removed in the launcher, and is not listed as a game
        let ue58 = t.resolve("Program Files\\Epic Games\\UE_5.8").unwrap();
        let eng = a.insights.iter().find(|i| i.id == "game-engines").expect("game-engines card");
        assert_eq!(eng.items.len(), 1);
        assert_eq!((eng.items[0].node, eng.items[0].label.as_str(), eng.items[0].clean.clone()), (ue58, "UE_5.8", Clean::None));
        let games = a.insights.iter().find(|i| i.id == "games").expect("games card");
        assert_eq!(games.items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["SomeGame"]);
        // Unreal's files have a type
        assert_eq!(crate::kind::kind_of_ext("udd"), crate::kind::Kind::Data);
        assert_eq!(crate::kind::kind_of_ext("uasset"), crate::kind::Kind::Data);
        assert_eq!(crate::kind::kind_of_ext("pch"), crate::kind::Kind::Binary);
        // "What is this?" explains the shared cache itself
        let e = explain(&t, t.resolve("Users\\me\\AppData\\Local\\UnrealEngine\\Common\\DerivedDataCache").unwrap(), &a).unwrap();
        assert_eq!(e.title, "Unreal shared DerivedDataCache");
        assert!(e.how.contains("Unreal Editor"));
    }

    #[test]
    fn browser_cache_items_name_their_browser() {
        let (mut b, r) = win_tree();
        let u = dir(&mut b, r, "Users");
        let me = dir(&mut b, u, "me");
        let ad = dir(&mut b, me, "AppData");
        let local = dir(&mut b, ad, "Local");
        let roaming = dir(&mut b, ad, "Roaming");
        let g = dir(&mut b, local, "Google");
        let ch = dir(&mut b, g, "Chrome");
        let ud = dir(&mut b, ch, "User Data");
        for prof in ["Default", "Profile 1"] {
            let p = dir(&mut b, ud, prof);
            let c = dir(&mut b, p, "Code Cache");
            file(&mut b, c, "js", 300 * MB);
            let sw = dir(&mut b, p, "Service Worker");
            let cs = dir(&mut b, sw, "CacheStorage");
            file(&mut b, cs, "x", 200 * MB);
        }
        let moz = dir(&mut b, local, "Mozilla");
        let ff = dir(&mut b, moz, "Firefox");
        let pr = dir(&mut b, ff, "Profiles");
        let fp = dir(&mut b, pr, "x7k2m9qa.default-release");
        let c2 = dir(&mut b, fp, "cache2");
        file(&mut b, c2, "entries", 150 * MB);
        let os = dir(&mut b, roaming, "Opera Software");
        let gx = dir(&mut b, os, "Opera GX Stable");
        let oc = dir(&mut b, gx, "Cache");
        file(&mut b, oc, "data_1", 120 * MB);
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let a = analyze(&t, &env());
        let ins = a.insights.iter().find(|i| i.id == "browser-caches").expect("browser card");
        let mut labels: Vec<&str> = ins.items.iter().map(|i| i.label.as_str()).collect();
        labels.sort();
        assert_eq!(
            labels,
            [
                "Chrome › Default › Code cache",
                "Chrome › Default › Service worker cache",
                "Chrome › Profile 1 › Code cache",
                "Chrome › Profile 1 › Service worker cache",
                "Firefox › x7k2m9qa.default-release › HTTP cache",
                "Opera GX Stable › HTTP cache",
            ]
        );
        assert_eq!(ins.summary, "Chrome, Firefox, Opera GX Stable");
        let n = t.resolve("Users\\me\\AppData\\Local\\Google\\Chrome\\User Data\\Profile 1\\Service Worker\\CacheStorage").unwrap();
        assert_eq!(explain(&t, n, &a).unwrap().title, "Chrome › Profile 1 › Service worker cache");
        assert_eq!(fill_label("CUDA {name}", None, "v12.4"), "CUDA v12.4");
    }

    /// Grafts a Linux tree built by `f` (given its root) into `vhdx` as `distro`.
    fn graft(t: &mut Tree, vhdx: u32, distro: &str, f: impl FnOnce(&mut TreeBuilder, u32)) {
        let mut lb = TreeBuilder::new(false);
        let lr = lb.push(NONE, "/", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        lb.root = lr;
        f(&mut lb, lr);
        let info = crate::codec::HelperInfo { total_bytes: 1 << 40, free_bytes: (1 << 40) - (1 << 30), used_bytes: 1 << 30, ..Default::default() };
        let alloc = t.node(vhdx).alloc;
        t.graft(vhdx, &crate::wsl::wrap_for_graft(lb, &info, alloc, distro), distro);
    }

    /// Creates the folders of a '/'-separated path below `p` (always new ones).
    fn mkdirs(b: &mut TreeBuilder, mut p: u32, path: &str) -> u32 {
        for c in path.split('/') {
            p = dir(b, p, c);
        }
        p
    }

    /// A node inside the (only) grafted distro by its Linux path.
    fn lin(t: &Tree, p: &str) -> u32 {
        p.split('/').try_fold(t.grafts[0].fs_root, |n, c| t.find_child_exact(n, c)).expect("linux path")
    }

    fn item_at(a: &Analysis, n: u32) -> &Item {
        a.insights.iter().flat_map(|i| i.items.iter()).find(|i| i.node == n).expect("item for node")
    }

    #[test]
    fn alternative_clean_modes() {
        let (mut b, r) = win_tree();
        let home = mkdirs(&mut b, r, "Users/me");
        let st = mkdirs(&mut b, home, ".pnpm-store/v10");
        file(&mut b, st, "blob", 400 * MB);
        let local = mkdirs(&mut b, home, "AppData/Local");
        let uv = mkdirs(&mut b, local, "uv/cache");
        file(&mut b, uv, "wheel", 300 * MB);
        let pip = mkdirs(&mut b, local, "pip/cache");
        file(&mut b, pip, "http", 200 * MB);
        let w = dir(&mut b, r, "wsl");
        file(&mut b, w, "ext4.vhdx", 4096 * MB);
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let vhdx = t.resolve("wsl\\ext4.vhdx").unwrap();
        graft(&mut t, vhdx, "Ubuntu", |lb, lr| {
            let me = mkdirs(lb, lr, "home/me");
            let s = mkdirs(lb, me, ".local/share/pnpm/store/v10");
            lb.push(s, "blob", 0, 500 * MB, 500 * MB, 20_000_000);
            let u = mkdirs(lb, me, ".cache/uv");
            lb.push(u, "wheel", 0, 600 * MB, 600 * MB, 20_000_000);
            let apt = mkdirs(lb, lr, "var/cache/apt/archives");
            lb.push(apt, "x.deb", 0, 700 * MB, 700 * MB, 20_000_000);
        });
        let a = analyze(&t, &env());
        let ps = |text: &str| Some(Cmd { text: text.into(), shell: "powershell".into(), admin: false });
        let wsl = |text: &str, admin: bool| Some(Cmd { text: text.into(), shell: "wsl:Ubuntu".into(), admin });

        // pnpm: prune by default, delete the whole store as the alternative
        let n = t.resolve("Users\\me\\.pnpm-store").unwrap();
        let it = item_at(&a, n);
        assert_eq!(it.mode(0), (Clean::Command, ps("pnpm store prune --store-dir 'C:\\Users\\me\\.pnpm-store'"), it.bytes));
        assert_eq!(it.mode(1), (Clean::Delete, None, t.exclusive_alloc(n)));
        assert_eq!((it.mode_name(0), it.mode_name(1)), ("prune unused", "delete entire store"));
        assert!(it.alts[0].note.contains("next install"));
        assert_eq!(it.mode(7), it.mode(0));
        // uv: delete by default, prune as the alternative
        let it = item_at(&a, t.resolve("Users\\me\\AppData\\Local\\uv\\cache").unwrap());
        assert_eq!(it.clean, Clean::Delete);
        assert_eq!(it.mode(1), (Clean::Command, ps("uv cache prune --cache-dir 'C:\\Users\\me\\AppData\\Local\\uv\\cache'"), it.bytes));
        // a command on a deleted folder names the tool's equivalent but is not offered
        assert_eq!(it.cmd, None);
        assert_eq!((it.mode_name(0), it.mode_name(1)), ("delete entire cache", "prune unused"));
        // a tool without another mode
        let it = item_at(&a, t.resolve("Users\\me\\AppData\\Local\\pip\\cache").unwrap());
        assert!(it.alts.is_empty() && it.mode_name(0).is_empty());
        // inside WSL the commands run in the distro
        let it = item_at(&a, lin(&t, "home/me/.local/share/pnpm/store"));
        assert_eq!(it.cmd, wsl("pnpm store prune --store-dir /home/me/.local/share/pnpm/store", false));
        assert_eq!(it.mode(1).0, Clean::Delete);
        assert_eq!(item_at(&a, lin(&t, "home/me/.cache/uv")).mode(1).1, wsl("uv cache prune --cache-dir /home/me/.cache/uv", false));
        let it = item_at(&a, lin(&t, "var/cache/apt/archives"));
        assert_eq!(it.mode(0).1, wsl("apt-get clean", true));
        assert_eq!(it.mode(1).1, wsl("apt-get autoclean", true));
    }

    #[test]
    fn commands_name_their_own_location() {
        let (mut b, r) = win_tree();
        let users = dir(&mut b, r, "Users");
        // a profile name cmd.exe would misread when a .cmd shim gets it
        for u in ["me", "R&D"] {
            let home = dir(&mut b, users, u);
            let st = mkdirs(&mut b, home, ".pnpm-store/v10");
            file(&mut b, st, "blob", 400 * MB);
            let local = mkdirs(&mut b, home, "AppData/Local");
            let uv = mkdirs(&mut b, local, "uv/cache");
            file(&mut b, uv, "wheel", 300 * MB);
            let pk = mkdirs(&mut b, home, "miniconda3/pkgs");
            file(&mut b, pk, "numpy.conda", 200 * MB);
            let gm = mkdirs(&mut b, home, "go/pkg/mod");
            file(&mut b, gm, "x.zip", 100 * MB);
        }
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let a = analyze(&t, &env());
        let it = |p: &str| item_at(&a, t.resolve(p).unwrap()).clone();
        let text = |i: &Item| i.cmd.as_ref().map(|c| c.text.clone()).unwrap_or_default();
        // the tool is told which folder to clean, not left to its default
        assert_eq!(text(&it("Users\\me\\miniconda3\\pkgs")), "$env:CONDA_PKGS_DIRS = 'C:\\Users\\me\\miniconda3\\pkgs'; conda clean --all -y; Remove-Item Env:CONDA_PKGS_DIRS");
        assert_eq!(text(&it("Users\\me\\go\\pkg\\mod")), "$env:GOMODCACHE = 'C:\\Users\\me\\go\\pkg\\mod'; go clean -modcache; Remove-Item Env:GOMODCACHE");
        // a variable's value never reaches cmd.exe: offered for R&D too
        assert!(text(&it("Users\\R&D\\miniconda3\\pkgs")).starts_with("$env:CONDA_PKGS_DIRS = 'C:\\Users\\R&D\\miniconda3\\pkgs';"));
        // an argument would: pnpm's prune is withheld, deleting the store stays possible
        let p = it("Users\\R&D\\.pnpm-store");
        assert_eq!((p.clean.clone(), p.cmd.clone(), p.selected), (Clean::None, None, false));
        assert_eq!(p.mode(1).0, Clean::Delete);
        assert_eq!(p.mode_name(0), "no command for this location");
        assert!(p.note.ends_with("no command for this location"));
        // uv's prune alternative is dropped, deleting the cache stays
        let u = it("Users\\R&D\\AppData\\Local\\uv\\cache");
        assert!(u.clean == Clean::Delete && u.alts.is_empty() && u.mode_name(0).is_empty());
        assert_eq!(it("Users\\me\\AppData\\Local\\uv\\cache").alts.len(), 1);
    }

    #[test]
    fn special_card_ids_are_unique() {
        let (mut b, r) = win_tree();
        let users = dir(&mut b, r, "Users");
        for u in ["me", "other"] {
            let local = mkdirs(&mut b, users, &format!("{u}/AppData/Local"));
            let jb = dir(&mut b, local, "JetBrains");
            for v in ["PyCharm2024.3", "PyCharm2025.2"] {
                let d = dir(&mut b, jb, v);
                file(&mut b, d, "caches.dat", 300 * MB);
            }
            let ndk = mkdirs(&mut b, local, "Android/Sdk/ndk");
            for v in ["26.1.10909125", "27.0.12077973"] {
                let d = dir(&mut b, ndk, v);
                file(&mut b, d, "lib.so", 900 * MB);
            }
            if u == "me" {
                // two Store distros no longer registered, and two Docker Desktop disks
                let pk = dir(&mut b, local, "Packages");
                for p in ["CanonicalGroupLimited.Ubuntu_79rhkp1fndgsc", "TheDebianProject.DebianGNULinux_76v4gfsz19hv4"] {
                    let ls = mkdirs(&mut b, pk, &format!("{p}/LocalState"));
                    file(&mut b, ls, "ext4.vhdx", 2048 * MB);
                }
                let dw = mkdirs(&mut b, local, "Docker/wsl");
                let disk = dir(&mut b, dw, "disk");
                file(&mut b, disk, "docker_data.vhdx", 4096 * MB);
                let data = dir(&mut b, dw, "data");
                file(&mut b, data, "ext4.vhdx", 1024 * MB);
            }
        }
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let mut e = env();
        e.wsl = vec![WslDistro { name: "Arch".into(), vhdx: "D:\\wsl\\ext4.vhdx".into(), version: 2, ..Default::default() }];
        let a = analyze(&t, &e);
        let mut ids: Vec<&str> = a.insights.iter().map(|i| i.id.as_str()).collect();
        ids.sort();
        let n = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), n, "{ids:?}");
        let orphans: Vec<&Insight> = a.insights.iter().filter(|i| i.id.starts_with("wsl-orphan:")).collect();
        assert_eq!(orphans.len(), 2);
        let mut labels: Vec<&str> = orphans.iter().map(|i| i.items[0].label.as_str()).collect();
        labels.sort();
        assert_eq!(labels, ["CanonicalGroupLimited.Ubuntu_79rhkp1fndgsc", "TheDebianProject.DebianGNULinux_76v4gfsz19hv4"]);
        assert_eq!(a.insights.iter().filter(|i| i.id.starts_with("docker-disk:")).count(), 2);
        // one card for every profile, each item saying whose it is
        let jb = a.insights.iter().find(|i| i.id == "jetbrains-old").unwrap();
        assert_eq!(jb.items.len(), 2);
        assert!(jb.items.iter().any(|i| i.note.starts_with("other · ")));
        assert_eq!(a.insights.iter().find(|i| i.id == "android-ndk").unwrap().items.len(), 2);
    }

    #[test]
    fn a_nested_item_counts_out_of_the_modes_that_sweep_it() {
        let (mut b, r) = win_tree();
        let store = mkdirs(&mut b, r, "store");
        file(&mut b, store, "blob", 300 * MB);
        let inner = dir(&mut b, store, "inner");
        file(&mut b, inner, "x", 100 * MB);
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let (store, inner) = (t.resolve("store").unwrap(), t.resolve("store\\inner").unwrap());
        let e = env();
        let mut cx = Ctx::new(&t, &e);
        // pruned by a command by default, deleted as a whole as the alternative
        let mut outer = cx.item(store, Clean::Command, "store".into(), String::new(), true);
        let alt = |clean: Clean| Alt { label: String::new(), note: String::new(), bytes: t.exclusive_alloc(store), clean, cmd: None };
        outer.alts = vec![alt(Clean::Delete), alt(Clean::Command)];
        cx.groups.insert("js-caches", vec![outer]);
        cx.groups.insert("node_modules", vec![cx.item(inner, Clean::Delete, "inner".into(), String::new(), true)]);
        cx.dedupe_nested();
        let o = &cx.groups["js-caches"][0];
        assert_eq!(o.mode(0).2, 400 * MB);
        assert_eq!(o.mode(1).2, 300 * MB);
        assert_eq!(o.mode(2).2, 400 * MB);
    }

    #[test]
    fn placeholders_are_quoted_and_filled_once() {
        // a folder name that is a command, and a path that looks like a placeholder
        let vals = [("name", "x; rm -rf ~"), ("path", "{name}")];
        assert_eq!(fill_cmd("t {name} {path} {other}", true, &vals).unwrap(), "t 'x; rm -rf ~' '{name}' {other}");
        assert_eq!(fill_cmd("t {name} {path}", false, &vals).unwrap(), "t 'x; rm -rf ~' '{name}'");
        assert_eq!(fill_label("{star} › {name}", Some("{name}"), "n"), "{name} › n");
        // values that cannot be passed safely
        assert_eq!(fill_cmd("t {name}", true, &[("name", "-rf")]), None);
        assert_eq!(fill_cmd("t {path}", false, &[("path", "C:\\Users\\R&D")]), None);
        assert_eq!(fill_cmd("t {path}", false, &[("path", "C:\\100%")]), None);
        assert!(fill_cmd("t {path}", true, &[("path", "/home/R&D")]).is_some());
        assert!(fill_cmd("X={envpath} t", false, &[("envpath", "C:\\R&D!")]).is_some());
        assert_eq!(fill_cmd("X={envpath} t", true, &[("envpath", "/a,b")]), None);
        assert_eq!(fill_cmd("t {path}", true, &[("path", "")]), None);
    }

    #[test]
    fn shell_arguments_are_quoted() {
        for (s, ps, sh) in [
            ("plain-1.0/x_y", "plain-1.0/x_y", "plain-1.0/x_y"),
            ("it's", "'it''s'", "'it'\\''s'"),
            ("it\u{2019}s", "'it\u{2019}\u{2019}s'", "'it\u{2019}s'"),
            ("$HOME", "'$HOME'", "'$HOME'"),
            ("a`b", "'a`b'", "'a`b'"),
            ("a b", "'a b'", "'a b'"),
            ("Zoë", "'Zoë'", "'Zoë'"),
            ("-rf", "'-rf'", "'-rf'"),
            ("C:\\Users\\me", "'C:\\Users\\me'", "'C:\\Users\\me'"),
        ] {
            assert_eq!((ps_arg(s), sh_arg(s)), (ps.to_string(), sh.to_string()), "{s}");
        }
    }

    /// Side of an item as the tests see it: None on Windows, else the distro.
    fn side_of(t: &Tree, n: u32) -> Option<String> {
        if t.node(n).flags & flags::SLACK != 0 {
            return None;
        }
        t.graft_of(n).map(|g| g.distro.clone())
    }

    /// Every command (card, item, alternative) runs in the shell of the side its items are on.
    fn assert_shells(t: &Tree, a: &Analysis) {
        for ins in &a.insights {
            let mut sides: Vec<String> = Vec::new();
            for it in &ins.items {
                let want = shell_of(&side_of(t, it.node));
                for c in it.cmd.iter().chain(it.alts.iter().filter_map(|x| x.cmd.as_ref())).filter(|c| c.shell != "url") {
                    assert_eq!(c.shell, want, "{} / {}: {}", ins.id, it.label, c.text);
                }
                // a command item nothing can run is not offered
                assert!(it.clean != Clean::Command || it.cmd.is_some() || ins.cmd.as_ref().is_some_and(|c| c.shell == want), "{} / {}", ins.id, it.label);
                if !sides.contains(&want) {
                    sides.push(want);
                }
            }
            // card commands: the first one is `cmd`, at most one per side, each for a side the card has
            assert_eq!(ins.cmd.as_ref(), ins.cmds.first(), "{}", ins.id);
            let mut shells: Vec<&str> = ins.cmds.iter().map(|c| c.shell.as_str()).collect();
            shells.dedup();
            assert_eq!(shells.len(), ins.cmds.len(), "{}", ins.id);
            for c in ins.cmds.iter().filter(|c| c.shell != "url" && !ins.items.is_empty()) {
                assert!(sides.contains(&c.shell), "card {}: {} in {}", ins.id, c.text, c.shell);
            }
        }
    }

    fn total(a: &Analysis) -> (u64, u64) {
        (a.insights.iter().map(|i| i.bytes).sum(), a.insights.iter().flat_map(|i| i.items.iter()).map(|i| i.bytes).sum())
    }

    #[test]
    fn wsl_cards_separate_or_merged_on_the_demo() {
        // the demo's own 64 MB threshold
        let (t, mut e) = crate::demo::build(42);
        let sep = analyze(&t, &e);
        e.wsl_cards = WslCards::Merged;
        let merged = analyze(&t, &e);
        let distro = "Ubuntu-24.04";
        for a in [&sep, &merged] {
            let mut ids: Vec<&str> = a.insights.iter().map(|i| i.id.as_str()).collect();
            ids.sort();
            let n = ids.len();
            ids.dedup();
            assert_eq!(ids.len(), n, "unique ids");
            assert_shells(&t, a);
        }
        // separate: no card mixes sides; WSL cards are named after their distro
        let mut wsl_cards = 0;
        for ins in &sep.insights {
            let sides: FxHashSet<Option<String>> = ins.items.iter().map(|i| side_of(&t, i.node)).collect();
            assert!(sides.len() <= 1, "{} mixes sides", ins.id);
            if sides.contains(&Some(distro.to_string())) {
                wsl_cards += 1;
                assert!(ins.id.ends_with(&format!("@wsl:{distro}")), "{}", ins.id);
                assert!(ins.title.ends_with(&format!(" · WSL {distro}")), "{}", ins.title);
                assert_eq!(ins.distro.as_deref(), Some(distro));
                assert!(!ins.plain_title().contains("WSL") || ins.category == Category::Wsl, "{}", ins.title);
            } else {
                assert!(!ins.id.contains("@wsl:"), "{}", ins.id);
            }
        }
        assert!(wsl_cards >= 10, "{wsl_cards}");
        for id in ["py-caches", "py-caches@wsl:Ubuntu-24.04", "js-caches@wsl:Ubuntu-24.04", "rust-target@wsl:Ubuntu-24.04", "hf-hub@wsl:Ubuntu-24.04", "rustup@wsl:Ubuntu-24.04"] {
            assert!(sep.insights.iter().any(|i| i.id == id), "{id} missing");
        }
        assert!(!sep.insights.iter().any(|i| i.id == "linux-caches"));
        // rustup is told which installation a toolchain belongs to
        let cmds: Vec<&str> =
            sep.insights.iter().filter(|i| i.id.starts_with("rustup")).flat_map(|i| i.items.iter()).filter_map(|i| i.cmd.as_ref()).map(|c| c.text.as_str()).collect();
        assert!(cmds.contains(&"$env:RUSTUP_HOME = 'C:\\Users\\sam\\.rustup'; rustup toolchain uninstall 1.79.0-x86_64-pc-windows-msvc; Remove-Item Env:RUSTUP_HOME"), "{cmds:?}");
        assert!(cmds.contains(&"RUSTUP_HOME=/home/sam/.rustup rustup toolchain uninstall nightly-2025-05-20-x86_64-unknown-linux-gnu"), "{cmds:?}");
        // merged: only cards about WSL itself stay per distro; where an item is, its node says
        // (the app tags it), so its note does not repeat it
        for ins in &merged.insights {
            assert!(!ins.id.contains("@wsl:") || ins.category == Category::Wsl, "{}", ins.id);
            let sides: FxHashSet<Option<String>> = ins.items.iter().map(|i| side_of(&t, i.node)).collect();
            if sides.len() > 1 {
                assert!(ins.distro.is_none(), "{}", ins.id);
                assert!(ins.how.ends_with(kb::WSL_SPACE_NOTE));
                for it in ins.items.iter().filter(|i| side_of(&t, i.node).is_some()) {
                    assert!(!it.note.starts_with("WSL "), "{} / {}", ins.id, it.note);
                }
            }
        }
        assert!(merged.insights.iter().any(|i| i.id == "py-caches" && i.items.len() == 5));
        assert!(merged.insights.len() < sep.insights.len());
        // the same space either way
        assert_eq!(total(&sep), total(&merged));
        // the size threshold holds for every item, so both settings offer the same items
        for a in [&sep, &merged] {
            assert_items_reach(&t, a, e.min_bytes);
        }
        assert_eq!(offered(&sep), offered(&merged));
        // five pnpm-linked node_modules of 9 MB on Windows make no card; the WSL ones do
        assert!(!sep.insights.iter().any(|i| i.id == "node_modules"));
        assert!(sep.insights.iter().any(|i| i.id == "node_modules@wsl:Ubuntu-24.04"));
        assert!(merged.insights.iter().find(|i| i.id == "node_modules").is_some_and(|i| i.items.iter().all(|x| side_of(&t, x.node).is_some())));
        // ids hold no node numbers: a tree built again gives the same cards
        let (t2, e2) = crate::demo::build(42);
        let again: Vec<String> = analyze(&t2, &e2).insights.into_iter().map(|i| i.id).collect();
        assert_eq!(again, sep.insights.iter().map(|i| i.id.clone()).collect::<Vec<_>>());
    }

    /// The items offered, by card (without the distro part of its id), node and label.
    fn offered(a: &Analysis) -> Vec<(String, u32, String)> {
        let mut v: Vec<(String, u32, String)> = a
            .insights
            .iter()
            .flat_map(|i| {
                let id = i.id.split("@wsl:").next().unwrap_or(&i.id).to_string();
                i.items.iter().map(move |it| (id.clone(), it.node, it.label.clone()))
            })
            .collect();
        v.sort();
        v
    }

    /// Every card but "Good to know" ones reaches the threshold, and so does each side of it
    /// (Windows, each distro): its items one by one, or the smaller ones together.
    fn assert_items_reach(t: &Tree, a: &Analysis, min: u64) {
        for ins in &a.insights {
            assert!(ins.big_enough(min), "{}", ins.id);
            if ins.safety == Safety::Info {
                continue;
            }
            assert!(!ins.items.is_empty(), "{} has no items", ins.id);
            let mut small: FxHashMap<Option<String>, u64> = FxHashMap::default();
            for it in ins.items.iter().filter(|i| !i.big_enough(min)) {
                *small.entry(side_of(t, it.node)).or_default() += it.shown_bytes();
            }
            for (side, b) in small {
                assert!(b >= min, "{} on {side:?}: its smaller items add up to {b} < {min}", ins.id);
            }
        }
    }

    #[test]
    fn installers_have_a_card_of_their_own() {
        let (mut b, r) = win_tree();
        let dl = mkdirs(&mut b, r, "Users/me/Downloads");
        file(&mut b, dl, "setup.exe", 50 * MB);
        file(&mut b, dl, "tool.msi", 40 * MB);
        file(&mut b, dl, "App.msix", 30 * MB);
        file(&mut b, dl, "ubuntu-24.04.iso", 900 * MB);
        file(&mut b, dl, "data.zip", 100 * MB);
        dir(&mut b, dl, "data");
        let sub = dir(&mut b, dl, "old");
        file(&mut b, sub, "src.tar.gz", 20 * MB);
        file(&mut b, sub, "portable.exe", 9 * MB);
        // neither: not an installer, archive or disk image, or too small
        file(&mut b, dl, "report.pdf", 60 * MB);
        file(&mut b, dl, "tiny.exe", MB);
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let a = analyze(&t, &env());
        let card = |id: &str| a.insights.iter().find(|i| i.id == id).unwrap_or_else(|| panic!("{id} missing in {:?}", ids(&a)));
        let labels = |i: &Insight| i.items.iter().map(|x| x.label.clone()).collect::<Vec<_>>();
        let setups = card("installers");
        assert_eq!((setups.category, setups.safety, setups.title.as_str()), (Category::Installers, Safety::Review, "Installers in Downloads"));
        assert_eq!(labels(setups), ["setup.exe", "tool.msi", "App.msix", "portable.exe"]);
        assert_eq!(setups.bytes, 129 * MB);
        assert_eq!(setups.summary, "4 installers · 4 older than 30 days");
        let rest = card("downloads-old");
        assert_eq!((rest.category, rest.title.as_str()), (Category::Downloads, "Archives and disk images in Downloads"));
        assert_eq!(labels(rest), ["ubuntu-24.04.iso", "data.zip", "src.tar.gz"]);
        assert_eq!(rest.bytes, 1020 * MB);
        assert_eq!(rest.summary, "3 files · 3 older than 30 days");
        assert!(rest.items[1].note.starts_with("extracted copy exists"), "{}", rest.items[1].note);
        assert!(!rest.what.contains("nstaller") && !rest.how.contains("nstaller"), "{} {}", rest.what, rest.how);
        // only archives and disk images: no installers card
        let (mut b, r) = win_tree();
        let dl = mkdirs(&mut b, r, "Users/me/Downloads");
        file(&mut b, dl, "win11.iso", 900 * MB);
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let a = analyze(&t, &env());
        assert!(a.insights.iter().any(|i| i.id == "downloads-old"), "{:?}", ids(&a));
        assert!(!a.insights.iter().any(|i| i.id == "installers" || i.category == Category::Installers), "{:?}", ids(&a));
    }

    /// Big Windows groups with small items next to them and small WSL shares, an
    /// old IDE cache, Downloads and Docker's disk (the reported case: Gradle items of
    /// 9.5 MB and 7.75 MB of Xet chunks showed with "Hide insights smaller than" at 64 MB).
    fn small_items_tree() -> Tree {
        let (mut b, r) = win_tree();
        let me = mkdirs(&mut b, r, "Users/me");
        let app = mkdirs(&mut b, me, "code/app");
        file(&mut b, app, "build.gradle", 4000);
        file(&mut b, app, "settings.gradle", 4000);
        let bd = dir(&mut b, app, "build");
        file(&mut b, bd, "app.apk", 900 * MB);
        let dg = dir(&mut b, app, ".gradle");
        file(&mut b, dg, "fileHashes.bin", 9_981_952);
        let dl = dir(&mut b, me, "Downloads");
        file(&mut b, dl, "node-v22.11.0-x64.msi", 30 * MB);
        file(&mut b, dl, "vs_installer.exe", 200 * MB);
        let hub = mkdirs(&mut b, me, ".cache/torch/hub");
        file(&mut b, hub, "resnet.pth", 300 * MB);
        let local = mkdirs(&mut b, me, "AppData/Local");
        let npm = dir(&mut b, local, "npm-cache");
        file(&mut b, npm, "blob", 100 * MB);
        let jb = dir(&mut b, local, "JetBrains");
        let old = mkdirs(&mut b, jb, "PyCharm2023.1/caches");
        file(&mut b, old, "idx", 30 * MB);
        let new = dir(&mut b, jb, "PyCharm2024.2");
        file(&mut b, new, "idx", 30 * MB);
        let dd = mkdirs(&mut b, local, "Docker/wsl/disk");
        file(&mut b, dd, "docker_data.vhdx", 2048 * MB);
        let w = dir(&mut b, r, "wsl");
        file(&mut b, w, "ext4.vhdx", 4096 * MB);
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let vhdx = t.resolve("wsl\\ext4.vhdx").unwrap();
        graft(&mut t, vhdx, "Ubuntu", |lb, lr| {
            let me = mkdirs(lb, lr, "home/me");
            let app = dir(lb, me, "app");
            lb.push(app, "build.gradle", 0, 4000, 4096, 20_000_000);
            let bd = dir(lb, app, "build");
            lb.push(bd, "classes.jar", 0, 19 * MB / 2, 19 * MB / 2, 20_000_000);
            let xet = mkdirs(lb, me, ".cache/huggingface/xet");
            lb.push(xet, "chunk", 0, 31 * MB / 4, 31 * MB / 4, 20_000_000);
            let c = mkdirs(lb, me, ".npm/_cacache");
            lb.push(c, "blob", 0, 10 * MB, 10 * MB, 20_000_000);
        });
        t
    }

    #[test]
    fn the_size_threshold_applies_to_each_item() {
        let t = small_items_tree();
        let at = |mb: u64, m: WslCards| analyze(&t, &Env { min_bytes: mb * MB, wsl_cards: m, ..env() });
        let has = |a: &Analysis, id: &str| a.insights.iter().any(|i| i.id == id);
        let card = |a: &Analysis, id: &str| a.insights.iter().find(|i| i.id == id).cloned().unwrap_or_else(|| panic!("{id} missing"));
        let items = |a: &Analysis, id: &str| a.insights.iter().find(|i| i.id == id).map(|i| i.items.len());
        let groups = ["gradle-build", "ml-downloads", "js-caches"];
        let (sep, merged) = (at(64, WslCards::Separate), at(64, WslCards::Merged));
        // the WSL halves and the 30 MB old IDE cache are below 64 MB: no card of their own
        for id in groups {
            assert!(has(&sep, id), "{id} missing");
            assert!(!has(&sep, &format!("{id}@wsl:Ubuntu")), "{id}@wsl:Ubuntu");
        }
        assert!(!has(&sep, "jetbrains-old"));
        // nor a place in a card that is shown: the 9.5 MB .gradle next to the 900 MB build
        let g = card(&sep, "gradle-build");
        assert_eq!(g.items.iter().map(|i| t.name(i.node)).collect::<Vec<_>>(), ["build"]);
        assert_eq!(g.bytes, 900 * MB);
        // a special card's figures are those of the items left
        let d = card(&sep, "installers");
        assert_eq!(d.items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["vs_installer.exe"]);
        assert_eq!(d.bytes, 200 * MB);
        assert!(d.summary.starts_with("1 installer "), "{}", d.summary);
        // Downloads holds only installers: no archives and disk images card
        assert!(!has(&sep, "downloads-old"));
        // Docker's disk without `docker system df`: the yield is unknown, so it counts by size
        assert!(sep.insights.iter().any(|i| i.id.starts_with("docker-disk:")));
        assert!(has(&sep, "large-files"));
        // merged: and no place in the Windows card, which then says nothing about WSL
        for id in groups {
            let c = merged.insights.iter().find(|i| i.id == id).unwrap_or_else(|| panic!("{id} missing"));
            assert_eq!(c.items.len(), 1, "{id}");
            assert!(side_of(&t, c.items[0].node).is_none(), "{id}");
            assert!(!c.title.contains("· WSL") && !c.how.ends_with(kb::WSL_SPACE_NOTE), "{id}");
            assert!(c.cmds.iter().chain(c.items.iter().filter_map(|i| i.cmd.as_ref())).all(|x| !x.shell.starts_with("wsl")), "{id}");
        }
        for a in [&sep, &merged] {
            assert_items_reach(&t, a, 64 * MB);
        }
        assert_eq!(offered(&sep), offered(&merged));
        assert_eq!(total(&sep), total(&merged));
        // at 1 MB they are back, both ways
        let (sep, merged) = (at(1, WslCards::Separate), at(1, WslCards::Merged));
        for id in groups {
            assert!(has(&sep, &format!("{id}@wsl:Ubuntu")), "{id}@wsl:Ubuntu");
            assert_eq!(items(&merged, id), Some(if id == "gradle-build" { 3 } else { 2 }), "{id}");
        }
        assert_eq!(items(&sep, "gradle-build"), Some(2));
        let d = card(&sep, "installers");
        assert_eq!((d.items.len(), d.bytes), (2, 230 * MB));
        assert!(d.summary.starts_with("2 installers "), "{}", d.summary);
        assert!(sep.insights.iter().any(|i| i.id == "gradle-build@wsl:Ubuntu" && i.bytes == 19 * MB / 2));
        assert!(merged.insights.iter().any(|i| i.id == "gradle-build" && i.how.ends_with(kb::WSL_SPACE_NOTE)));
        assert!(has(&sep, "jetbrains-old") && has(&merged, "jetbrains-old"));
        assert_eq!(offered(&sep), offered(&merged));
        // at 2000 MB only the 2 GB Docker disk and Good to know cards are left
        for m in [WslCards::Separate, WslCards::Merged] {
            let a = at(2000, m);
            assert!(a.insights.iter().all(|i| i.safety == Safety::Info || i.id.starts_with("docker-disk:")), "{:?}", ids(&a));
            assert!(has(&a, "large-files"));
            assert_items_reach(&t, &a, 2000 * MB);
        }
        // what was left out is counted, a folder inside another hidden one once
        assert_eq!(at(1, WslCards::Separate).hidden, (0, 0));
        let h = at(64, WslCards::Separate).hidden;
        assert!(h.0 >= 5 && h.1 < 5 * 64 * MB, "{h:?}");
        // many small items that add up are a suggestion: forty node_modules of 50 MB
        let (mut b, r) = win_tree();
        let code = mkdirs(&mut b, r, "Users/me/code");
        for i in 0..40 {
            let p = dir(&mut b, code, &format!("app{i}"));
            file(&mut b, p, "package.json", 1000);
            let nm = dir(&mut b, p, "node_modules");
            file(&mut b, nm, "x.js", 50 * MB);
        }
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        for m in [WslCards::Separate, WslCards::Merged] {
            let a = analyze(&t, &Env { min_bytes: 64 * MB, wsl_cards: m, ..env() });
            let c = card(&a, "node_modules");
            assert_eq!((c.items.len(), c.bytes), (40, 2000 * MB));
            assert_eq!(a.hidden, (0, 0));
            assert_items_reach(&t, &a, 64 * MB);
            // one of them alone is not
            let a = analyze(&t, &Env { min_bytes: 2001 * MB, wsl_cards: m, ..env() });
            assert!(!has(&a, "node_modules"), "{:?}", ids(&a));
            assert_eq!(a.hidden.0, 40);
        }
    }

    #[test]
    fn hidden_items_stay_in_the_folder_around_them() {
        let (mut b, r) = win_tree();
        let arch = mkdirs(&mut b, r, "Users/me/Documents/archive");
        file(&mut b, arch, "scans.zip", 1100 * MB);
        let web = dir(&mut b, arch, "web");
        file(&mut b, web, "package.json", 1000);
        let nm = dir(&mut b, web, "node_modules");
        file(&mut b, nm, "x.js", 9 * MB);
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let arch = t.resolve("Users\\me\\Documents\\archive").unwrap();
        let cold = |a: &Analysis| a.insights.iter().filter(|i| i.id == "cold").flat_map(|i| i.items.iter()).find(|i| i.node == arch).map(|i| i.bytes);
        // the 9 MB node_modules is hidden, so deleting the folder around it frees it too
        let a = analyze(&t, &Env { min_bytes: 64 * MB, ..env() });
        assert!(!ids(&a).contains(&"node_modules"), "{:?}", ids(&a));
        assert_eq!(cold(&a), Some(t.exclusive_alloc(arch)));
        // shown, it is its own item and the folder goes around it
        let a = analyze(&t, &Env { min_bytes: MB, ..env() });
        assert!(ids(&a).contains(&"node_modules"), "{:?}", ids(&a));
        assert_eq!(cold(&a), Some(t.exclusive_alloc(arch) - 9 * MB));
    }

    #[test]
    fn an_item_the_items_inside_it_take_below_the_threshold_is_hidden() {
        // a model repo whose old revision is most of it: the revision has a card of its
        // own, which leaves the repo 40 MB of its own
        let (mut b, r) = win_tree();
        let snaps = mkdirs(&mut b, r, "Users/me/.cache/huggingface/hub/models--org--m/snapshots");
        let old = b.push(snaps, "bbbbbbbbbb", flags::DIR, 0, 0, 20_000_000);
        file(&mut b, old, "model.safetensors", 1024 * MB);
        let new = b.push(snaps, "aaaaaaaaaa", flags::DIR, 0, 0, 25_000_000);
        file(&mut b, new, "model.safetensors", 40 * MB);
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let repo = t.resolve("Users\\me\\.cache\\huggingface\\hub\\models--org--m").unwrap();
        let rows = |a: &Analysis, id: &str| a.insights.iter().filter(|i| i.id == id).flat_map(|i| i.items.iter()).map(|i| (i.node, i.bytes)).collect::<Vec<_>>();
        let a = analyze(&t, &Env { min_bytes: MB, ..env() });
        assert_eq!(rows(&a, "hf-hub"), [(repo, 40 * MB)]);
        assert_eq!(rows(&a, "hf-old-revisions").len(), 1);
        let a = analyze(&t, &Env { min_bytes: 64 * MB, ..env() });
        assert!(rows(&a, "hf-hub").is_empty(), "{:?}", ids(&a));
        assert_eq!(rows(&a, "hf-old-revisions").iter().map(|r| r.1).collect::<Vec<_>>(), [1024 * MB]);
        assert_items_reach(&t, &a, 64 * MB);
    }

    #[test]
    fn cards_count_items_as_their_rows_show_them() {
        let (b, _) = win_tree();
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let e = env();
        let cx = Ctx::new(&t, &e);
        let item = |clean: Clean, bytes: u64, size: u64| Item { bytes, size, ..cx.item(t.root, clean, String::new(), String::new(), false) };
        // a command or a kept item without a known yield counts with its size, a deletion never does
        assert_eq!(item(Clean::Command, 0, 100 * MB).shown_bytes(), 100 * MB);
        assert_eq!(item(Clean::None, 0, 100 * MB).shown_bytes(), 100 * MB);
        assert_eq!(item(Clean::Command, 50 * MB, 100 * MB).shown_bytes(), 50 * MB);
        assert_eq!(item(Clean::Delete, 0, 100 * MB).shown_bytes(), 0);
        let mut card = cx.mk("x", "X".into(), Category::System, Safety::Review, "", "");
        assert!(!card.big_enough(1));
        card.items.push(item(Clean::Command, 0, 100 * MB));
        assert!(card.big_enough(64 * MB) && !card.big_enough(200 * MB));
        card.items[0] = item(Clean::Delete, 0, 100 * MB);
        assert!(!card.big_enough(64 * MB));
        // Good to know cards always are
        let info = cx.mk("y", "Y".into(), Category::System, Safety::Info, "", "");
        assert!(info.big_enough(u64::MAX));
    }

    #[test]
    fn card_commands_follow_their_items() {
        let (mut b, r) = win_tree();
        let home = mkdirs(&mut b, r, "Users/me");
        let nu = mkdirs(&mut b, home, ".nuget/packages");
        file(&mut b, nu, "pkg.nupkg", 300 * MB);
        let om = mkdirs(&mut b, home, ".ollama/models");
        let bl = dir(&mut b, om, "blobs");
        file(&mut b, bl, "sha256-1", 900 * MB);
        let w = dir(&mut b, r, "wsl");
        file(&mut b, w, "ubuntu.vhdx", 4096 * MB);
        file(&mut b, w, "debian.vhdx", 4096 * MB);
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        for d in ["Ubuntu", "Debian"] {
            let vhdx = t.resolve(&format!("wsl\\{}.vhdx", d.to_lowercase())).unwrap();
            graft(&mut t, vhdx, d, |lb, lr| {
                let me = mkdirs(lb, lr, "home/me");
                let nu = mkdirs(lb, me, ".nuget/packages");
                lb.push(nu, "pkg.nupkg", 0, 200 * MB, 200 * MB, 20_000_000);
                let bl = mkdirs(lb, me, ".ollama/models/blobs");
                lb.push(bl, "sha256-2", 0, 800 * MB, 800 * MB, 20_000_000);
                let apt = mkdirs(lb, lr, "var/cache/apt/archives");
                lb.push(apt, "x.deb", 0, 100 * MB, 100 * MB, 20_000_000);
            });
        }
        let mut e = env();
        let sep = analyze(&t, &e);
        e.wsl_cards = WslCards::Merged;
        let merged = analyze(&t, &e);
        assert_shells(&t, &sep);
        assert_shells(&t, &merged);
        let card = |a: &Analysis, id: &str| a.insights.iter().find(|i| i.id == id).unwrap_or_else(|| panic!("{id} missing")).clone();
        // separate: the group command runs where the card's items are
        assert_eq!(card(&sep, "dotnet-caches").cmd.unwrap().shell, "powershell");
        assert_eq!(card(&sep, "dotnet-caches@wsl:Debian").cmd.unwrap().shell, "wsl:Debian");
        assert_eq!(card(&sep, "ollama@wsl:Ubuntu").cmd.unwrap().shell, "wsl:Ubuntu");
        assert_eq!(card(&sep, "ollama@wsl:Ubuntu").title, "Ollama models · WSL Ubuntu");
        // merged: one card with the command once per side, each in its own shell
        let d = card(&merged, "dotnet-caches");
        assert_eq!((d.items.len(), d.distro.is_none()), (3, true));
        let shells: Vec<&str> = d.cmds.iter().map(|c| c.shell.as_str()).collect();
        assert_eq!(shells, ["powershell", "wsl:Debian", "wsl:Ubuntu"]);
        assert!(d.cmds.iter().all(|c| c.text == "dotnet nuget locals all --clear"));
        let o = card(&merged, "ollama");
        assert_eq!(o.cmds.len(), 3);
        // and with the command items, which run it for their own side
        let mut shells: Vec<String> = o.items.iter().map(|i| i.cmd.clone().expect("item command").shell).collect();
        shells.sort();
        assert_eq!(shells, ["powershell", "wsl:Debian", "wsl:Ubuntu"]);
        // separate: the Windows-only command of a card is not offered on its WSL half
        let wsl_only = Insight {
            category: Category::PackageCaches,
            cmd: Some(Cmd { text: "Clear-Thing".into(), shell: "powershell".into(), admin: false }),
            ..card(&sep, "ollama@wsl:Ubuntu")
        };
        let cx = Ctx::new(&t, &e);
        let parts = cx.split(wsl_only);
        assert_eq!((parts.len(), parts[0].cmd.clone(), parts[0].items[0].clean.clone()), (1, None, Clean::None));
        // Linux system caches stay one card per distro
        for a in [&sep, &merged] {
            assert!(a.insights.iter().any(|i| i.id == "linux-system@wsl:Ubuntu"));
            assert!(a.insights.iter().any(|i| i.id == "linux-system@wsl:Debian"));
        }
        assert_eq!(total(&sep), total(&merged));
    }

    #[test]
    fn exclusions_cover_a_folder_and_what_is_inside() {
        let ex = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let web = ex(&["c:\\code\\web"]);
        assert!(is_excluded("c:\\code\\web", &web));
        assert!(is_excluded("c:\\code\\web\\node_modules", &web));
        assert!(!is_excluded("c:\\code\\webapp", &web));
        assert!(!is_excluded("c:\\code", &web));
        // a trailing separator, either kind, changes nothing
        for e in ["c:\\code\\web\\", "c:\\code\\web/"] {
            assert!(is_excluded("c:\\code\\web\\x", &ex(&[e])));
            assert!(!is_excluded("c:\\code\\webapp", &ex(&[e])));
        }
        // a drive root covers the drive
        assert!(is_excluded("c:\\users\\sam", &ex(&["c:\\"])));
        assert!(!is_excluded("d:\\users", &ex(&["c:\\"])));
        // WSL paths as the tree names them
        let uv = ex(&["\\\\wsl.localhost\\ubuntu-24.04\\home\\sam\\.cache\\uv"]);
        assert!(is_excluded("\\\\wsl.localhost\\ubuntu-24.04\\home\\sam\\.cache\\uv\\archive-v0", &uv));
        assert!(!is_excluded("\\\\wsl.localhost\\ubuntu-24.04\\home\\sam\\.cache\\uv2", &uv));
        assert!(!is_excluded("c:\\x", &[]));
    }

    #[test]
    fn excluded_items_leave_every_card() {
        let (t, mut e) = crate::demo::build(42);
        let a = analyze(&t, &e);
        let card = |a: &Analysis, id: &str| a.insights.iter().find(|i| i.id == id).cloned();
        // cards the special analyzers build, a location rule's card and one inside WSL
        let large = card(&a, "large-files").expect("large files");
        let cold = card(&a, "cold").or_else(|| card(&a, "downloads-old")).expect("cold data or downloads");
        let loc = a.insights.iter().find(|i| kb::GROUPS.iter().any(|g| g.id == i.id) && i.items.len() >= 3).expect("location card").clone();
        let wsl = a.insights.iter().find(|i| i.distro.is_some() && i.category != Category::Wsl && i.items.len() >= 3).expect("WSL card").clone();
        assert!(large.items.len() >= 3);
        let gone: Vec<u32> = vec![large.items[0].node, large.items[1].node, cold.items[0].node, loc.items[0].node, wsl.items[0].node];
        assert!(t.graft_of(wsl.items[0].node).is_some());
        e.excluded = gone.iter().map(|&n| lower(&t.path(n))).collect();
        assert!(e.excluded.iter().any(|p| p.starts_with("\\\\wsl.localhost\\")));
        let b = analyze(&t, &e);
        // by path: a distro's files are not inside the folder (or .vhdx) holding its disk
        let inside = |n: u32| gone.iter().any(|&g| t.is_ancestor(g, n) && t.graft_of(n).is_none_or(|x| !t.is_ancestor(g, x.container)));
        for ins in &b.insights {
            for it in &ins.items {
                assert!(!inside(it.node), "{} still lists {}", ins.id, it.label);
            }
        }
        // the cards keep their other items
        for c in [&large, &cold, &loc, &wsl] {
            let after = card(&b, &c.id).unwrap_or_else(|| panic!("{} gone", c.id));
            for it in c.items.iter().filter(|it| !inside(it.node)) {
                assert!(after.items.iter().any(|x| x.node == it.node), "{} lost {}", c.id, it.label);
            }
        }
        // the largest files refill, and the summary counts what is listed
        let after = card(&b, "large-files").unwrap();
        assert!(after.items.len() >= large.items.len().min(40) - 2);
        assert!(after.summary.starts_with(&fmt::count_of(after.items.len() as u64, "file", "files")), "{}", after.summary);
        // a card about one excluded thing goes with it
        let single = a
            .insights
            .iter()
            .find(|i| i.items.len() == 1 && kb::GROUPS.iter().all(|g| g.id != i.id) && t.node(i.items[0].node).flags & flags::VIRTUAL == 0)
            .expect("a one-item special card");
        e.excluded = vec![lower(&t.path(single.items[0].node))];
        assert!(card(&analyze(&t, &e), &single.id).is_none(), "{}", single.id);
    }

    #[test]
    fn scratch_names() {
        assert!(scratch_name("tmp"));
        assert!(scratch_name("tmp25"));
        assert!(scratch_name("temp-2"));
        assert!(scratch_name("Scratch"));
        assert!(!scratch_name("templates"));
        assert!(!scratch_name("temperature-data"));
    }

    #[test]
    fn tmp_keeps_session_sockets() {
        let mut b = TreeBuilder::new(false);
        let r = b.push(NONE, "/", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        let tmp = b.push(r, "tmp", flags::DIR, 0, 0, 0);
        b.push(tmp, "tmux-1000", flags::DIR, 0, 0, 1000);
        b.push(tmp, "old.log", 0, 10, 4096, 1000);
        b.push(tmp, ".X11-unix", flags::DIR, 0, 0, 1000);
        let t = b.finalize(TreeInfo { root_path: "/".into(), linux: true, ..Default::default() });
        let tmp = t.resolve("tmp").unwrap();
        let old = older_than(&t, tmp, 7, 30_000_000);
        assert_eq!(old.len(), 1);
        assert_eq!(t.name(old[0]), "old.log");
    }

    #[test]
    fn an_analysis_that_only_informs_keeps_its_figures_and_offers_nothing() {
        let (t, env) = crate::demo::build(42);
        let full = analyze(&t, &env);
        assert!(full.insights.iter().any(|i| i.distro.is_some()) && full.insights.iter().any(|i| !i.cmds.is_empty()));
        let mut a = full.clone();
        inform_only(&mut a);
        assert_eq!(a.insights.len(), full.insights.len());
        for (ins, was) in a.insights.iter().zip(&full.insights) {
            assert_eq!((ins.bytes, ins.items.len(), &ins.id, ins.safety), (was.bytes, was.items.len(), &was.id, was.safety));
            assert!(ins.cmd.is_none() && ins.cmds.is_empty() && ins.link.is_none() && ins.distro.is_none(), "{}", ins.id);
            assert!(!ins.title.contains(" \u{b7} WSL "), "{}", ins.title);
            assert_eq!(ins.title, was.plain_title());
            for (it, old) in ins.items.iter().zip(&was.items) {
                assert!(it.clean == Clean::None && it.cmd.is_none() && it.alts.is_empty() && !it.selected && !it.admin, "{}", it.label);
                assert_eq!((it.node, it.bytes, it.size), (old.node, old.bytes, old.size));
            }
        }
    }
}
