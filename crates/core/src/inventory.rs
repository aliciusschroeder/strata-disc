//! Inventory of a scanned folder or drive for extending the knowledge base:
//! file types per extension, flags, the rules that matched, and the large
//! folders and frequent folder names nothing explains yet, with the file name
//! patterns, ages and sizes in them. Sizes, folder names, file name patterns
//! and paths only; never file contents, and a file's own name only where a
//! virtual disk's path identifies it.

use crate::fmt;
use crate::insights::{self, kb, Analysis, Category, Known, Safety};
use crate::kind::{self, Kind};
use crate::tree::{flags, Node, ScanMethod, Tree, NONE};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use serde::Serialize;
use std::hash::Hasher;

/// Caps that keep a report small.
#[derive(Clone, Debug, Serialize)]
pub struct Limits {
    /// Extensions listed, by bytes.
    pub exts: usize,
    /// Extensions without a file type listed, by bytes.
    pub unknown: usize,
    /// Unexplained folders listed.
    pub folders: usize,
    /// Frequent folder names listed.
    pub names: usize,
    /// How often a folder name or a file name pattern must occur to be listed.
    pub min_count: u32,
    /// Smallest unexplained folder, and smallest total of a frequent name.
    pub min_folder: u64,
    /// Example paths per flag.
    pub examples: usize,
    /// Extensions listed per unexplained folder.
    pub folder_exts: usize,
    /// File name patterns listed per described folder, by bytes.
    pub patterns: usize,
    /// Neighbouring folders named per described folder, by bytes.
    pub neighbours: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { exts: 150, unknown: 100, folders: 100, names: 100, min_count: 3, min_folder: 1 << 20, examples: 3, folder_exts: 5, patterns: 10, neighbours: 20 }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Inventory {
    /// The scope.
    pub path: String,
    /// The scope lies inside a location a rule explains.
    pub known: bool,
    /// What Strata calls the scope or the nearest folder around it ("" if nothing).
    pub within: String,
    pub scan: Scan,
    pub files: u64,
    pub dirs: u64,
    /// Allocated bytes of the files; a hard-linked file counts once, at its primary link.
    pub bytes: u64,
    pub logical: u64,
    /// Bytes of files no rule or insight explains.
    pub unexplained: u64,
    /// The scope itself: every file in it, explained or not, but not the
    /// unused space of virtual disks.
    pub folder: FolderRow,
    /// File types with files, by bytes.
    pub kinds: Vec<KindRow>,
    /// Flags that occur.
    pub flags: Vec<FlagRow>,
    /// The largest extensions by bytes.
    pub extensions: Vec<ExtRow>,
    /// Distinct extensions seen.
    pub extensions_total: usize,
    /// The largest extensions by the bytes of their files Strata has no type
    /// for ("" is no extension); a file typed otherwise (a model blob by its
    /// place) is left out.
    pub unknown_extensions: Vec<ExtRow>,
    /// Every rule that matched inside the scope, by bytes.
    pub rules: Vec<RuleRow>,
    /// Every insight with items inside the scope, by bytes.
    pub insights: Vec<InsightRow>,
    /// The largest unexplained folders where the bytes spread out.
    pub unmatched: Vec<FolderRow>,
    /// Folder names that occur often in unexplained places.
    pub names: Vec<NameRow>,
}

/// Scan metadata of the tree; no volume serial, it identifies the machine.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Scan {
    pub label: String,
    pub root_path: String,
    pub fs: String,
    pub method: ScanMethod,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub scan_ms: u64,
    pub records: u64,
    pub bytes_read: u64,
    pub errors: u64,
    pub scanned_at: i64,
    pub linux: bool,
    pub nodes: usize,
    pub hard_links: usize,
    pub grafts: Vec<GraftRow>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct GraftRow {
    pub distro: String,
    pub files: u64,
    pub fs_used: u64,
    pub fs_total: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct KindRow {
    /// `Kind` variant ("Image").
    pub kind: String,
    pub label: &'static str,
    pub files: u64,
    pub bytes: u64,
    pub logical: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct FlagRow {
    pub flag: &'static str,
    pub dirs: u64,
    pub files: u64,
    /// Second names of hard-linked files add to `files` only.
    pub bytes: u64,
    pub logical: u64,
    /// The largest by size; a file as its folder and `*.ext`.
    pub examples: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ExtRow {
    pub ext: String,
    /// The file type of most of its bytes: the one the extension maps to,
    /// unless its files are typed otherwise (extensionless model blobs).
    pub kind: String,
    pub files: u64,
    pub bytes: u64,
    pub logical: u64,
    /// The folder of the largest file.
    pub folder: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct RuleRow {
    /// "location", "name" or "disk" (a detected virtual disk).
    pub kind: &'static str,
    /// Cleanup group; "" for rules that are knowledge only.
    pub group: &'static str,
    pub rule: String,
    pub label: &'static str,
    pub matches: u64,
    pub bytes: u64,
    /// The largest match; a file as its folder and `*.ext`.
    pub largest: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct InsightRow {
    pub id: String,
    pub title: String,
    pub category: Category,
    pub safety: Safety,
    pub distro: Option<String>,
    /// Items inside the scope, with their freeable `bytes` and allocated `size`.
    pub items: usize,
    pub bytes: u64,
    pub size: u64,
}

/// A described folder: the scope with all its files, or an unexplained folder
/// with the unexplained files below it.
#[derive(Clone, Debug, Default, Serialize)]
pub struct FolderRow {
    pub path: String,
    pub bytes: u64,
    pub files: u64,
    pub modified: String,
    /// What Strata calls the nearest folder around it ("" if nothing).
    pub within: String,
    pub exts: Vec<ExtBytes>,
    /// Age groups with files, youngest first.
    pub ages: Vec<AgeRow>,
    /// Dates of the oldest and the newest file ("—" if no file has one).
    pub oldest: String,
    pub newest: String,
    /// None without files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sizes: Option<Sizes>,
    /// The largest file name patterns by bytes (see `name_pattern`).
    pub patterns: Vec<PatternRow>,
    /// Patterns beyond the listed ones.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patterns_more: Option<LeftOut>,
    /// Patterns of too few files to be listed: their names may be personal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patterns_rare: Option<LeftOut>,
    /// The largest folders next to it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub neighbours: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markers: Option<Markers>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct AgeRow {
    /// "<7d", "<30d", "<6mo", "<1y", "older" or "unknown" (no date).
    pub age: &'static str,
    pub files: u64,
    pub bytes: u64,
}

/// Logical file sizes. The median of an even number of files is the lower middle one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Sizes {
    pub min: u64,
    pub median: u64,
    pub max: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct PatternRow {
    /// Spelled as its largest file spells it.
    pub name: String,
    pub files: u64,
    pub bytes: u64,
    /// Smallest and largest logical file size.
    pub min: u64,
    pub max: u64,
}

/// What a list leaves out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct LeftOut {
    pub patterns: u64,
    pub files: u64,
    pub bytes: u64,
}

/// Files that mark a tool or project, in the folder itself or the nearest one around it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Markers {
    pub path: String,
    /// As `MARKERS` spells them: "*.uproject" does not name the project.
    pub files: Vec<&'static str>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ExtBytes {
    pub ext: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct NameRow {
    /// The name as its largest occurrence spells it.
    pub name: String,
    pub count: u32,
    /// Unexplained bytes and files below all occurrences.
    pub bytes: u64,
    pub files: u64,
    pub largest: String,
    /// "artifact", "cache", "temp", "logs", "crash", "backup" or "".
    pub hint: &'static str,
    /// What Strata calls a folder of this name anywhere ("" if nothing).
    pub known_as: String,
}

/// Flags counted for files, in report order.
const FILE_FLAGS: &[(u32, &str)] = &[
    (flags::CLOUD, "cloud"),
    (flags::OFFLINE, "offline"),
    (flags::PINNED, "pinned"),
    (flags::SPARSE, "sparse"),
    (flags::COMPRESSED, "compressed"),
    (flags::WOF, "wof"),
    (flags::ENCRYPTED, "encrypted"),
    (flags::HARDLINK, "hardlink"),
    (flags::LINK_DUP, "link_dup"),
    (flags::SYMLINK, "symlink"),
    (flags::REPARSE, "reparse"),
    (flags::HIDDEN, "hidden"),
    (flags::SYSTEM, "system"),
    (flags::READONLY, "readonly"),
    (flags::LINUX, "linux"),
    (flags::ERROR, "unreadable"),
    (flags::MOUNT, "mount"),
];
/// Flags counted for folders; only the folder-only ones give examples.
const DIR_FLAGS: u32 = flags::ERROR | flags::MOUNT | flags::REPARSE | flags::CLOUD;
const DIR_EXAMPLES: u32 = flags::ERROR | flags::MOUNT;

/// Files that mark a tool or project, `*.` for any name with that extension.
const MARKERS: &[&str] = &[
    "package.json",
    "deno.json",
    "Cargo.toml",
    "pyproject.toml",
    "setup.py",
    "requirements.txt",
    "environment.yml",
    "pyvenv.cfg",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
    "CMakeLists.txt",
    "CMakeCache.txt",
    "Makefile",
    "composer.json",
    "Gemfile",
    "pubspec.yaml",
    "Package.swift",
    "mix.exs",
    "build.zig",
    "stack.yaml",
    "Dockerfile",
    "docker-compose.yml",
    "compose.yaml",
    "project.godot",
    "CACHEDIR.TAG",
    // a Chromium or Electron profile, an Inno Setup installation
    "Local State",
    "unins000.exe",
    "*.uproject",
    "*.uplugin",
    "*.sln",
    "*.slnx",
    "*.csproj",
    "*.fsproj",
    "*.vbproj",
    "*.vcxproj",
    "*.code-workspace",
    "*.cabal",
    "*.tf",
];

/// Whether insights of this category say what content is; large, old,
/// downloaded (installers too), duplicated or growing data is picked by size
/// or age instead.
fn identifying(c: Category) -> bool {
    !matches!(c, Category::LargeFiles | Category::ColdData | Category::Downloads | Category::Installers | Category::Duplicates | Category::Growth)
}

fn group_identifies(group: &str) -> bool {
    kb::GROUPS.iter().find(|g| g.id == group).is_some_and(|g| identifying(g.cat))
}

/// Nodes whose whole subtree counts as explained: items of insights that say
/// what content is, nodes of rules with such a group, detected virtual disks
/// and the unused space inside grafted ones. A virtual disk with a grafted
/// filesystem or a filesystem root never is one, so a disk explained as a
/// whole does not explain the Linux files inside it.
pub fn covered_roots(t: &Tree, a: &Analysis) -> FxHashSet<u32> {
    let n = t.len();
    let ok = |id: u32| (id as usize) < n && t.node(id).flags & (flags::CONTAINER | flags::FS_ROOT) == 0;
    let mut roots = FxHashSet::default();
    for ins in a.insights.iter().filter(|i| identifying(i.category)) {
        roots.extend(ins.items.iter().map(|it| it.node).filter(|&id| ok(id)));
    }
    for (&id, k) in &a.known {
        let covers = match *k {
            // out of range: a detected virtual disk
            Known::Loc(i) => kb::LOCATIONS.get(i).is_none_or(|r| group_identifies(r.group)),
            Known::Name(i) => kb::NAMES.get(i).is_some_and(|r| group_identifies(r.group)),
        };
        if covers && ok(id) {
            roots.insert(id);
        }
    }
    for g in t.grafts.iter().filter(|g| (g.container as usize) < n) {
        roots.extend(t.children(g.container).iter().copied().filter(|&c| t.node(c).flags & flags::SLACK != 0));
    }
    roots
}

/// Whether a node counts as one file (the Types tab's rule): a virtual disk
/// that was looked inside counts through its contents and its unused space.
fn counts_as_file(nd: &Node) -> bool {
    if nd.flags & flags::SLACK != 0 {
        return true;
    }
    !(nd.is_dir() || nd.flags & (flags::LINK_DUP | flags::VIRTUAL | flags::CONTAINER) != 0)
}

fn dir_like(nd: &Node) -> bool {
    nd.is_dir() || nd.flags & flags::CONTAINER != 0 || nd.child_count > 0
}

/// Unused space inside a virtual disk counts as the disk's type and extension.
fn kind_ext(t: &Tree, id: u32, nd: &Node) -> (Kind, u16) {
    if nd.flags & flags::SLACK != 0 {
        (Kind::DiskImage, t.parent(id).map(|p| t.node(p).ext).unwrap_or(nd.ext))
    } else {
        (t.kind(id), nd.ext)
    }
}

/// What Strata calls a node, unless that only describes a folder's cloud
/// attribute rather than what the folder is.
fn identity(t: &Tree, id: u32, a: &Analysis) -> Option<String> {
    let e = insights::explain(t, id, a)?;
    let nd = t.node(id);
    if e.title.is_empty() || (nd.is_dir() && nd.flags & flags::CLOUD != 0 && e.title == "Cloud placeholder") {
        return None;
    }
    Some(e.title)
}

/// The identity of the node or the nearest folder around it, not looking
/// past a virtual disk with a grafted filesystem.
fn context(t: &Tree, id: u32, a: &Analysis) -> Option<String> {
    std::iter::once(id).chain(t.ancestors(id)).take_while(|&x| t.node(x).flags & flags::CONTAINER == 0).find_map(|x| identity(t, x, a))
}

/// Folders that only hold other folders of a person: a profile home
/// (`<root>\Users\<x>`, `/home/<x>`) and the AppData folders inside it.
fn generic(t: &Tree, id: u32) -> bool {
    let Some(p) = t.parent(id) else { return true };
    let pn = t.name_bytes(p);
    if pn.eq_ignore_ascii_case(b"appdata") {
        return true;
    }
    let top = t.parent(p).is_none_or(|g| g == t.root || t.node(g).flags & flags::FS_ROOT != 0);
    top && (pn.eq_ignore_ascii_case(b"users") || pn.eq_ignore_ascii_case(b"home"))
}

/// What a folder name looks like.
fn hint(name: &str) -> &'static str {
    if insights::is_artifact_name(name) {
        return "artifact";
    }
    let l = name.to_ascii_lowercase();
    let has = |p: &[&str]| p.iter().any(|s| l.contains(s));
    if has(&["cache"]) {
        "cache"
    } else if has(&["tmp", "temp"]) {
        "temp"
    } else if has(&["logs"]) {
        "logs"
    } else if has(&["crash", "dump"]) {
        "crash"
    } else if has(&["backup", "bak"]) {
        "backup"
    } else {
        ""
    }
}

fn known_as(name: &str) -> String {
    kb::NAMED.iter().find(|e| !e.root_only && insights::glob_match(e.name, name)).map(|e| e.title.to_string()).unwrap_or_default()
}

/// Larger first, then the lower node id.
#[inline]
fn better(a: (u64, u32), b: (u64, u32)) -> bool {
    a.0 > b.0 || (a.0 == b.0 && a.1 < b.1)
}

/// Keeps the `cap` best (size, node) pairs, best first.
fn keep_top(v: &mut Vec<(u64, u32)>, cap: usize, x: (u64, u32)) {
    if cap == 0 || (v.len() >= cap && !better(x, v[v.len() - 1])) {
        return;
    }
    let pos = v.partition_point(|&y| better(y, x));
    v.insert(pos, x);
    v.truncate(cap);
}

#[derive(Clone, Default)]
struct FlagAcc {
    dirs: u64,
    files: u64,
    bytes: u64,
    logical: u64,
    top: Vec<(u64, u32)>,
}

#[derive(Clone, Copy)]
struct ExtAcc {
    files: u64,
    bytes: u64,
    logical: u64,
    /// The largest file by (allocated, logical) size.
    big: (u64, u64, u32),
}

impl ExtAcc {
    const NONE: ExtAcc = ExtAcc { files: 0, bytes: 0, logical: 0, big: (0, 0, u32::MAX) };

    fn add(&mut self, id: u32, nd: &Node) {
        self.files += 1;
        self.bytes += nd.alloc;
        self.logical += nd.size;
        if (nd.alloc, nd.size) > (self.big.0, self.big.1) || ((nd.alloc, nd.size) == (self.big.0, self.big.1) && id < self.big.2) {
            self.big = (nd.alloc, nd.size, id);
        }
    }
}

struct NameAcc {
    count: u32,
    bytes: u64,
    files: u64,
    big: (u64, u32),
}

fn scan_meta(t: &Tree, anon: &mut Anon) -> Scan {
    let i = &t.info;
    Scan {
        label: anon.name(&i.label),
        root_path: anon.path(&i.root_path),
        fs: i.fs.clone(),
        method: i.method,
        total_bytes: i.total_bytes,
        free_bytes: i.free_bytes,
        scan_ms: i.scan_ms,
        records: i.records,
        bytes_read: i.bytes_read,
        errors: i.errors,
        scanned_at: i.scanned_at,
        linux: i.linux,
        nodes: t.len(),
        hard_links: t.links.len(),
        grafts: t.grafts.iter().map(|g| GraftRow { distro: g.distro.clone(), files: g.files, fs_used: g.fs_used, fs_total: g.fs_total }).collect(),
    }
}

/// The path of a node, a file as its folder and `*.ext`: the name of a single file may be personal.
fn place(t: &Tree, id: u32, users: &Users, anon: &mut Anon) -> String {
    let p = t.path(id);
    let (nd, name) = (t.node(id), t.name(id));
    match p.strip_suffix(name) {
        Some(dir) if !nd.is_dir() && nd.flags & flags::VIRTUAL == 0 => {
            let ext = t.exts.get(nd.ext as usize).map(|s| &**s).unwrap_or("");
            anon.path(dir) + if ext.is_empty() { "*" } else { "*." } + &users.hide(ext)
        }
        _ => anon.path(&p),
    }
}

/// Age groups of `AgeRow`: files younger than so many days.
const AGES: [(u32, &str); 5] = [(7, "<7d"), (30, "<30d"), (183, "<6mo"), (365, "<1y"), (u32::MAX, "older")];
const AGE_NONE: usize = AGES.len();

struct PatternAcc {
    files: u64,
    bytes: u64,
    min: u64,
    max: u64,
    /// The largest file: its name gives the pattern's spelling.
    big: (u64, u32),
}

/// What the files of a described folder add up to.
#[derive(Default)]
struct FolderAcc {
    files: u64,
    bytes: u64,
    exts: FxHashMap<u16, u64>,
    ages: [(u64, u64); AGE_NONE + 1],
    /// Oldest and newest modification time; 0 if no file has one.
    dates: (u32, u32),
    sizes: Vec<u64>,
    /// By the hash of the lowercase pattern.
    patterns: FxHashMap<u64, PatternAcc>,
}

impl FolderAcc {
    fn add(&mut self, id: u32, nd: &Node, ext: u16, pattern: u64, now: u32) {
        self.files += 1;
        self.bytes += nd.alloc;
        *self.exts.entry(ext).or_default() += nd.alloc;
        let age = if nd.mtime == 0 {
            AGE_NONE
        } else {
            self.dates = if self.dates.0 == 0 { (nd.mtime, nd.mtime) } else { (self.dates.0.min(nd.mtime), self.dates.1.max(nd.mtime)) };
            let days = now.saturating_sub(nd.mtime) / 1440;
            AGES.iter().position(|a| days < a.0).unwrap_or(AGE_NONE - 1)
        };
        self.ages[age].0 += 1;
        self.ages[age].1 += nd.alloc;
        self.sizes.push(nd.size);
        let p = self.patterns.entry(pattern).or_insert(PatternAcc { files: 0, bytes: 0, min: u64::MAX, max: 0, big: (0, u32::MAX) });
        p.files += 1;
        p.bytes += nd.alloc;
        p.min = p.min.min(nd.size);
        p.max = p.max.max(nd.size);
        if better((nd.alloc, id), p.big) {
            p.big = (nd.alloc, id);
        }
    }

    /// The row of the folder `id`, without its surroundings.
    fn row(mut self, t: &Tree, id: u32, a: &Analysis, lim: &Limits, users: &Users, anon: &mut Anon) -> FolderRow {
        let ext_name = |e: u16| t.exts.get(e as usize).map(|s| &**s).unwrap_or("");
        let mut exts: Vec<(u16, u64)> = self.exts.into_iter().collect();
        exts.sort_unstable_by(|x, y| y.1.cmp(&x.1).then_with(|| ext_name(x.0).cmp(ext_name(y.0))));
        exts.truncate(lim.folder_exts);
        let sizes = (!self.sizes.is_empty()).then(|| {
            let mid = (self.sizes.len() - 1) / 2;
            let (low, &mut median, high) = self.sizes.select_nth_unstable(mid);
            Sizes { min: low.iter().copied().min().unwrap_or(median), median, max: high.iter().copied().max().unwrap_or(median) }
        });
        let (mut listed, rare): (Vec<PatternAcc>, Vec<PatternAcc>) = self.patterns.into_values().partition(|p| p.files >= lim.min_count as u64);
        listed.sort_unstable_by(|x, y| y.bytes.cmp(&x.bytes).then(y.files.cmp(&x.files)).then(x.big.1.cmp(&y.big.1)));
        let more = listed.split_off(lim.patterns.min(listed.len()));
        let left_out =
            |v: &[PatternAcc]| (!v.is_empty()).then(|| LeftOut { patterns: v.len() as u64, files: v.iter().map(|p| p.files).sum(), bytes: v.iter().map(|p| p.bytes).sum() });
        let mut buf = Vec::new();
        let patterns = listed.iter().map(|p| {
            name_pattern(t.name(p.big.1), users, &mut buf);
            PatternRow { name: String::from_utf8_lossy(&buf).into_owned(), files: p.files, bytes: p.bytes, min: p.min, max: p.max }
        });
        FolderRow {
            path: anon.path(&t.path(id)),
            bytes: self.bytes,
            files: self.files,
            modified: fmt::date(t.node(id).mtime),
            within: t.parent(id).and_then(|p| context(t, p, a)).map(|s| anon.path(&s)).unwrap_or_default(),
            exts: exts.into_iter().map(|(e, bytes)| ExtBytes { ext: users.hide(ext_name(e)), bytes }).collect(),
            ages: AGES.iter().map(|a| a.1).chain(["unknown"]).zip(self.ages).filter(|(_, n)| n.0 > 0).map(|(age, (files, bytes))| AgeRow { age, files, bytes }).collect(),
            oldest: fmt::date(self.dates.0),
            newest: fmt::date(self.dates.1),
            sizes,
            patterns: patterns.collect(),
            patterns_more: left_out(&more),
            patterns_rare: left_out(&rare),
            ..Default::default()
        }
    }
}

/// The largest folders next to `id`, user names replaced also inside their names.
fn neighbours(t: &Tree, id: u32, cap: usize, users: &Users, anon: &mut Anon) -> Vec<String> {
    let Some(p) = t.parent(id) else { return Vec::new() };
    let folders = t.children(p).iter().copied().filter(|&c| c != id && t.is_dir(c) && t.node(c).flags & (flags::DELETED | flags::VIRTUAL) == 0);
    folders
        .take(cap)
        .map(|c| {
            // the path tells whether it is a profile folder no one has learned yet
            anon.path(&t.path(c));
            let (raw, name) = (t.name(c), anon.name(t.name(c)));
            if name == raw {
                users.hide(raw)
            } else {
                name
            }
        })
        .collect()
}

/// The `MARKERS` among the files of a folder.
fn markers_in(t: &Tree, dir: u32) -> Vec<&'static str> {
    let mut found = vec![false; MARKERS.len()];
    for &c in t.children(dir) {
        let nd = t.node(c);
        if nd.flags & (flags::DIR | flags::DELETED | flags::VIRTUAL) != 0 {
            continue;
        }
        let name = t.name_bytes(c);
        for (f, m) in found.iter_mut().zip(MARKERS) {
            *f |= match m.strip_prefix('*') {
                Some(end) => name.len() > end.len() && name[name.len() - end.len()..].eq_ignore_ascii_case(end.as_bytes()),
                None => name.eq_ignore_ascii_case(m.as_bytes()),
            };
        }
    }
    MARKERS.iter().zip(found).filter(|(_, f)| *f).map(|(&m, _)| m).collect()
}

/// The markers in `id` or the nearest folder around it, not looking at a
/// drive, a profile home or AppData, whose files say nothing about `id`.
fn markers(t: &Tree, id: u32, seen: &mut FxHashMap<u32, Vec<&'static str>>, anon: &mut Anon) -> Option<Markers> {
    // the root of a folder tab is a folder like any other
    let folder_tab = t.info.root_path.trim_end_matches(['\\', '/']).contains(['\\', '/']);
    let far = |x: u32| match t.parent(x) {
        None => !folder_tab,
        Some(_) => t.node(x).flags & (flags::CONTAINER | flags::FS_ROOT) != 0 || generic(t, x),
    };
    let around = t.ancestors(id).take_while(|&x| !far(x));
    std::iter::once(id).chain(around).find_map(|x| {
        let files = seen.entry(x).or_insert_with(|| markers_in(t, x));
        (!files.is_empty()).then(|| Markers { path: anon.path(&t.path(x)), files: files.clone() })
    })
}

/// Builds the inventory of `scope` (a folder, or the root for a whole drive)
/// from a scan and its analysis. Run the analysis with `min_bytes = 1` and no
/// exclusions to see what the rules really cover.
///
/// A file is explained when it lies inside a covered root (see
/// `covered_roots`); coverage restarts at a virtual disk with a grafted
/// filesystem. Rules that are knowledge only (`{local}\Packages`, `/usr`)
/// explain nothing; they show up as `within` of the folders below them.
///
/// `unmatched` lists unexplained folders where the bytes spread out: no
/// subfolder holds more than half of the folder's unexplained bytes, so a
/// folder with one big child gives the child, a hash-sharded cache gives the
/// cache. Folders Strata names itself (`C:\Windows`, `AppData`, `/usr`…) and
/// profile homes are context, not rows. `names` counts folders of the same
/// name in unexplained places; same-named folders nested in one another
/// count twice.
///
/// `folder` describes the scope, also where everything in it is explained.
/// Ages count back from `now` (minutes since the Unix epoch).
///
/// Costs two passes over the files of the scope plus linear ones over its folders.
pub fn inventory(t: &Tree, scope: u32, a: &Analysis, lim: &Limits, now: u32, anon: &mut Anon) -> Inventory {
    let n = t.len();
    let mut inv = Inventory { scan: scan_meta(t, anon), ..Default::default() };
    if (scope as usize) >= n {
        return inv;
    }
    inv.path = anon.path(&t.path(scope));
    let roots = covered_roots(t, a);
    let is_root = |id: u32, nd: &Node| nd.flags & flags::SLACK != 0 || roots.contains(&id);
    // the scope's own coverage and context come from the folders around it
    let around: Vec<u32> = std::iter::once(scope).chain(t.ancestors(scope)).take_while(|&x| t.node(x).flags & flags::CONTAINER == 0).collect();
    inv.known = around.iter().any(|x| roots.contains(x));
    inv.within = around.iter().find_map(|&x| identity(t, x, a)).map(|s| anon.path(&s)).unwrap_or_default();

    // 1. one walk, parents before children: folders get an index, files are tallied
    const NO: u32 = u32::MAX;
    let mut idx_of = vec![NO; n];
    let mut dirs: Vec<u32> = Vec::new();
    let mut parent_ix: Vec<u32> = Vec::new();
    let mut cov: Vec<bool> = Vec::new();
    // unexplained bytes and files directly inside each folder
    let mut ub: Vec<u64> = Vec::new();
    let mut uf: Vec<u64> = Vec::new();
    let mut kinds = [(0u64, 0u64, 0u64); 16];
    let mut ext_acc = vec![ExtAcc::NONE; t.exts.len().max(1)];
    // per extension: its files of no type, and the bytes of each type
    let mut unk_acc = ext_acc.clone();
    let mut ext_kinds = vec![[0u64; 16]; ext_acc.len()];
    let mut fl = vec![FlagAcc::default(); FILE_FLAGS.len()];
    let file_mask = FILE_FLAGS.iter().fold(0, |m, f| m | f.0);
    let mut stack = vec![scope];
    while let Some(id) = stack.pop() {
        let nd = t.node(id);
        if nd.flags & flags::DELETED != 0 {
            continue;
        }
        let pi = if id == scope { NO } else { idx_of.get(nd.parent as usize).copied().unwrap_or(NO) };
        if pi == NO && id != scope {
            continue;
        }
        let dl = dir_like(nd);
        if dl || id == scope {
            idx_of[id as usize] = dirs.len() as u32;
            let container = nd.flags & flags::CONTAINER != 0;
            let c = !container && if id == scope { inv.known } else { roots.contains(&id) || cov[pi as usize] };
            dirs.push(id);
            parent_ix.push(pi);
            cov.push(c);
            ub.push(0);
            uf.push(0);
            if nd.is_dir() && nd.flags & flags::VIRTUAL == 0 {
                inv.dirs += 1;
            }
            if nd.flags & DIR_FLAGS != 0 {
                for (k, &(f, _)) in FILE_FLAGS.iter().enumerate() {
                    if nd.flags & f & DIR_FLAGS != 0 {
                        fl[k].dirs += 1;
                        if f & DIR_EXAMPLES != 0 {
                            keep_top(&mut fl[k].top, lim.examples, (nd.size.max(nd.alloc), id));
                        }
                    }
                }
            }
            stack.extend_from_slice(t.children(id));
            if dl {
                continue;
            }
        }
        if nd.flags & flags::VIRTUAL != 0 && nd.flags & flags::SLACK == 0 {
            continue;
        }
        // the unused space of a virtual disk only inherits its flags
        if nd.flags & file_mask != 0 && nd.flags & flags::VIRTUAL == 0 {
            let dup = nd.flags & flags::LINK_DUP != 0;
            for (k, &(f, _)) in FILE_FLAGS.iter().enumerate() {
                if nd.flags & f != 0 {
                    let r = &mut fl[k];
                    r.files += 1;
                    if !dup {
                        r.bytes += nd.alloc;
                        r.logical += nd.size;
                    }
                    keep_top(&mut r.top, lim.examples, (nd.size.max(nd.alloc), id));
                }
            }
        }
        if !counts_as_file(nd) {
            continue;
        }
        let (kind, ext) = kind_ext(t, id, nd);
        let k = &mut kinds[kind as usize & 15];
        k.0 += 1;
        k.1 += nd.alloc;
        k.2 += nd.size;
        if let Some(e) = ext_acc.get_mut(ext as usize) {
            e.add(id, nd);
            ext_kinds[ext as usize][kind as usize & 15] += nd.alloc;
            if kind == Kind::Other {
                unk_acc[ext as usize].add(id, nd);
            }
        }
        inv.files += 1;
        inv.bytes += nd.alloc;
        inv.logical += nd.size;
        let d = if id == scope { 0 } else { pi as usize };
        if !cov[d] && !is_root(id, nd) {
            ub[d] += nd.alloc;
            uf[d] += 1;
        }
    }
    let m = dirs.len();

    // 2. children before parents: unexplained totals and each folder's largest child
    let mut max_child = vec![0u64; m];
    for i in (1..m).rev() {
        let p = parent_ix[i] as usize;
        ub[p] += ub[i];
        uf[p] += uf[i];
        max_child[p] = max_child[p].max(ub[i]);
    }
    inv.unexplained = ub.first().copied().unwrap_or(0);

    // 3. unexplained folders where the bytes spread out
    let mut cand: Vec<usize> = (1..m)
        .filter(|&i| {
            !cov[i]
                && ub[i] >= lim.min_folder.max(1)
                && max_child[i].saturating_mul(2) <= ub[i]
                && t.node(dirs[i]).flags & (flags::CONTAINER | flags::FS_ROOT | flags::VIRTUAL) == 0
        })
        .collect();
    cand.sort_unstable_by(|&x, &y| ub[y].cmp(&ub[x]).then(dirs[x].cmp(&dirs[y])));
    let mut rows: Vec<usize> = Vec::new();
    for i in cand {
        if rows.len() >= lim.folders {
            break;
        }
        // explain() runs only on the candidates walked
        if generic(t, dirs[i]) || identity(t, dirs[i], a).is_some() {
            continue;
        }
        rows.push(i);
    }
    // what their files add up to: each file adds to the scope and to the
    // selected folders above it, found through the nearest one (`near`) and
    // the next one up (`up`)
    let mut sel = vec![NO; m];
    for (r, &i) in rows.iter().enumerate() {
        sel[i] = r as u32;
    }
    let mut near = vec![NO; m];
    let mut up = vec![NO; rows.len()];
    for i in 0..m {
        let above = if parent_ix[i] == NO { NO } else { near[parent_ix[i] as usize] };
        if sel[i] != NO {
            up[sel[i] as usize] = above;
            near[i] = sel[i];
        } else {
            near[i] = above;
        }
    }
    // profiles the paths below will show, so file names hide them too
    if anon.on {
        for &d in &dirs {
            let nm = t.name_bytes(d);
            if nm.eq_ignore_ascii_case(b"users") || nm.eq_ignore_ascii_case(b"home") {
                for &c in t.children(d).iter().filter(|&&c| t.is_dir(c)) {
                    anon.path(&t.path(c));
                }
            }
        }
    }
    let users = Users::new(anon);
    let mut whole = FolderAcc::default();
    let mut accs: Vec<FolderAcc> = rows.iter().map(|_| FolderAcc::default()).collect();
    let mut buf: Vec<u8> = Vec::with_capacity(64);
    for i in 0..m {
        // a scope that is a file has only itself
        let files = if dir_like(t.node(dirs[i])) { t.children(dirs[i]) } else { &dirs[i..=i] };
        for &c in files {
            let nd = t.node(c);
            if nd.flags & (flags::DELETED | flags::SLACK) != 0 || dir_like(nd) || !counts_as_file(nd) {
                continue;
            }
            name_pattern(t.name(c), &users, &mut buf);
            buf.make_ascii_lowercase();
            let mut h = FxHasher::default();
            h.write(&buf);
            let pattern = h.finish();
            whole.add(c, nd, nd.ext, pattern, now);
            if cov[i] || near[i] == NO || is_root(c, nd) {
                continue;
            }
            let mut r = near[i];
            while r != NO {
                accs[r as usize].add(c, nd, nd.ext, pattern, now);
                r = up[r as usize];
            }
        }
    }
    let mut seen = FxHashMap::default();
    let mut describe = |acc: FolderAcc, id: u32| FolderRow {
        neighbours: neighbours(t, id, lim.neighbours, &users, anon),
        markers: markers(t, id, &mut seen, anon),
        ..acc.row(t, id, a, lim, &users, anon)
    };
    inv.folder = describe(whole, scope);
    inv.unmatched = accs.into_iter().zip(&rows).map(|(acc, &i)| describe(acc, dirs[i])).collect();
    inv.unmatched.sort_by(|x, y| y.bytes.cmp(&x.bytes).then_with(|| x.path.cmp(&y.path)));
    let ext_name = |e: u16| t.exts.get(e as usize).map(|s| &**s).unwrap_or("");

    // 4. folder names that occur often in unexplained places
    let mut by_name: FxHashMap<u64, NameAcc> = FxHashMap::default();
    for i in 1..m {
        let id = dirs[i];
        let nd = t.node(id);
        if cov[i] || !nd.is_dir() || nd.flags & (flags::CONTAINER | flags::FS_ROOT | flags::VIRTUAL) != 0 {
            continue;
        }
        buf.clear();
        buf.extend(t.name_bytes(id).iter().map(|b| b.to_ascii_lowercase()));
        let mut h = FxHasher::default();
        h.write(&buf);
        let e = by_name.entry(h.finish()).or_insert(NameAcc { count: 0, bytes: 0, files: 0, big: (0, NO) });
        e.count += 1;
        e.bytes += ub[i];
        e.files += uf[i];
        if better((ub[i], id), e.big) {
            e.big = (ub[i], id);
        }
    }
    let mut names: Vec<(NameAcc, &str, &'static str)> = by_name
        .into_values()
        .filter(|e| e.count >= lim.min_count && e.bytes >= lim.min_folder && e.big.1 != NO)
        .map(|e| {
            let nm = t.name(e.big.1);
            (e, nm, hint(nm))
        })
        .collect();
    // names that look like caches or build output first, the other slots by size
    names.sort_by(|x, y| x.2.is_empty().cmp(&y.2.is_empty()).then(y.0.bytes.cmp(&x.0.bytes)).then(x.1.cmp(y.1)).then(x.0.big.1.cmp(&y.0.big.1)));
    names.truncate(lim.names);
    names.sort_by(|x, y| y.0.bytes.cmp(&x.0.bytes).then(x.1.cmp(y.1)).then(x.0.big.1.cmp(&y.0.big.1)));
    inv.names = names
        .into_iter()
        .map(|(e, nm, hint)| NameRow { name: anon.name(nm), count: e.count, bytes: e.bytes, files: e.files, largest: anon.path(&t.path(e.big.1)), hint, known_as: known_as(nm) })
        .collect();

    // 5. rules and insights that matched inside the scope
    let in_scope = |id: u32| -> bool {
        if (id as usize) >= n {
            return false;
        }
        if idx_of[id as usize] != NO {
            return true;
        }
        let nd = t.node(id);
        nd.flags & flags::DELETED == 0 && !dir_like(nd) && nd.parent != NONE && idx_of.get(nd.parent as usize).is_some_and(|&p| p != NO)
    };
    // (kind, rule index) -> (matches, bytes, largest)
    let mut by_rule: FxHashMap<(u8, usize), (u64, u64, (u64, u32))> = FxHashMap::default();
    for (&id, k) in &a.known {
        if !in_scope(id) {
            continue;
        }
        let key = match *k {
            Known::Loc(i) if i < kb::LOCATIONS.len() => (0, i),
            Known::Loc(_) => (2, 0),
            Known::Name(i) if i < kb::NAMES.len() => (1, i),
            Known::Name(_) => continue,
        };
        let alloc = t.node(id).alloc;
        let e = by_rule.entry(key).or_insert((0, 0, (0, NO)));
        e.0 += 1;
        e.1 += alloc;
        if better((alloc, id), e.2) {
            e.2 = (alloc, id);
        }
    }
    let mut rules: Vec<RuleRow> = by_rule
        .into_iter()
        .map(|((kind, i), (matches, bytes, big))| {
            let (kind, group, rule, label) = match kind {
                0 => {
                    let r = &kb::LOCATIONS[i];
                    ("location", r.group, r.path.to_string(), r.label)
                }
                1 => {
                    let r = &kb::NAMES[i];
                    ("name", r.group, r.names.join(" "), "")
                }
                _ => ("disk", "wsl-disk", "*.vhdx".to_string(), "virtual disk"),
            };
            RuleRow { kind, group, rule, label, matches, bytes, largest: place(t, big.1, &users, anon) }
        })
        .collect();
    rules.sort_by(|x, y| y.bytes.cmp(&x.bytes).then_with(|| x.rule.cmp(&y.rule)).then(x.kind.cmp(y.kind)));
    inv.rules = rules;
    let mut ins: Vec<InsightRow> = Vec::new();
    for i in &a.insights {
        let (mut items, mut bytes, mut size) = (0usize, 0u64, 0u64);
        for it in i.items.iter().filter(|it| in_scope(it.node)) {
            items += 1;
            bytes += it.bytes;
            size += it.size;
        }
        if items > 0 {
            // some ids carry a path ("docker-disk:c:\users\…")
            ins.push(InsightRow { id: anon.path(&i.id), title: anon.path(&i.title), category: i.category, safety: i.safety, distro: i.distro.clone(), items, bytes, size });
        }
    }
    ins.sort_by(|x, y| y.bytes.cmp(&x.bytes).then_with(|| x.id.cmp(&y.id)));
    inv.insights = ins;

    // 6. kinds, flags and extensions
    let mut krows: Vec<KindRow> = Kind::ALL
        .iter()
        .filter(|&&k| kinds[k as usize].0 > 0)
        .map(|&k| {
            let (files, bytes, logical) = kinds[k as usize];
            KindRow { kind: format!("{k:?}"), label: k.label(), files, bytes, logical }
        })
        .collect();
    krows.sort_by(|x, y| y.bytes.cmp(&x.bytes).then_with(|| x.kind.cmp(&y.kind)));
    inv.kinds = krows;
    inv.flags = FILE_FLAGS
        .iter()
        .zip(fl)
        .filter(|(_, r)| r.dirs + r.files > 0)
        .map(|(&(_, flag), r)| FlagRow {
            flag,
            dirs: r.dirs,
            files: r.files,
            bytes: r.bytes,
            logical: r.logical,
            examples: r.top.iter().map(|&(_, id)| place(t, id, &users, anon)).collect(),
        })
        .collect();
    let by_bytes = |acc: &[ExtAcc]| {
        let mut v: Vec<(u16, ExtAcc)> = acc.iter().enumerate().filter(|(_, e)| e.files > 0).map(|(i, e)| (i as u16, *e)).collect();
        v.sort_by(|x, y| y.1.bytes.cmp(&x.1.bytes).then_with(|| ext_name(x.0).cmp(ext_name(y.0))));
        v
    };
    let exts = by_bytes(&ext_acc);
    inv.extensions_total = exts.len();
    let kind_of = |e: u16| {
        let mapped = t.ext_kind.get(e as usize).copied().unwrap_or(Kind::Other);
        let by = &ext_kinds[e as usize];
        // a tie (files of no bytes too) goes to the type of the name
        Kind::ALL.into_iter().max_by_key(|&k| (by[k as usize], k == mapped)).unwrap_or(mapped)
    };
    let mut ext_row = |unknown: bool, &(e, x): &(u16, ExtAcc)| ExtRow {
        ext: users.hide(ext_name(e)),
        kind: format!("{:?}", if unknown { Kind::Other } else { kind_of(e) }),
        files: x.files,
        bytes: x.bytes,
        logical: x.logical,
        folder: if x.big.2 == NO { String::new() } else { t.parent(x.big.2).map(|p| anon.path(&t.path(p))).unwrap_or_default() },
    };
    inv.extensions = exts.iter().take(lim.exts).map(|x| ext_row(false, x)).collect();
    inv.unknown_extensions = by_bytes(&unk_acc).iter().take(lim.unknown).map(|x| ext_row(true, x)).collect();
    inv
}

/// Shared profiles that name no person.
const SHARED_PROFILES: &[&str] = &["public", "default", "default user", "all users"];

/// Replaces user names in paths: the folder right after `Users` (Windows) or
/// `home` (Linux) at the top of a drive, share, distro or `/mnt/<x>`, compared
/// without case, becomes `<user1>`, `<user2>`…, the same name the same
/// placeholder throughout a report, and so does any other folder of a name
/// learned that way. Shared profiles (Public, Default, Default User, All
/// Users) keep their names. Account SIDs (`S-1-5-21-…`, `S-1-12-1-…`), which
/// name a machine or domain account as well, become `<sid1>`… Off, paths
/// pass through unchanged.
#[derive(Clone, Debug, Default)]
pub struct Anon {
    pub on: bool,
    /// Lowercase names; the index + 1 is the placeholder's number.
    users: Vec<String>,
    /// SIDs, numbered the same way.
    sids: Vec<String>,
}

/// Whether the folders `before` a `Users` or `home` folder are the top of a
/// filesystem: a drive (`C:`), `/`, `/mnt/<x>`, or a share or distro
/// (`\\host\share`). `users` deeper down is a project's folder.
fn top_of_fs(before: &[&str]) -> bool {
    match before {
        [""] => true,
        [d] => d.ends_with(':'),
        ["", "mnt", _] => true,
        ["", "", host, share] => !host.is_empty() && !share.is_empty(),
        _ => false,
    }
}

/// An account SID: `S-1-5-21-` with three or four numbers, or a Microsoft
/// Entra one (`S-1-12-1-` with four).
fn is_account_sid(name: &str) -> bool {
    let up = name.to_ascii_uppercase();
    let (rest, n) = match (up.strip_prefix("S-1-5-21-"), up.strip_prefix("S-1-12-1-")) {
        (Some(r), _) => (r, 3..=4),
        (_, Some(r)) => (r, 4..=4),
        _ => return false,
    };
    let parts: Vec<&str> = rest.split('-').collect();
    n.contains(&parts.len()) && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

impl Anon {
    pub fn new(on: bool) -> Anon {
        Anon { on, ..Default::default() }
    }

    /// `<sidN>` for an account SID, the same SID the same number.
    fn sid(&mut self, name: &str) -> Option<String> {
        is_account_sid(name).then(|| self.sid_as(name))
    }

    /// The placeholder of a SID, whole or not.
    fn sid_as(&mut self, sid: &str) -> String {
        let l = sid.to_ascii_uppercase();
        let i = self.sids.iter().position(|s| *s == l).unwrap_or_else(|| {
            self.sids.push(l);
            self.sids.len() - 1
        });
        format!("<sid{}>", i + 1)
    }

    /// Learns a user name (the running user's first, so it becomes `<user1>`);
    /// returns its index, or None for a shared profile or an empty name.
    pub fn learn(&mut self, name: &str) -> Option<usize> {
        let l = name.to_lowercase();
        if l.is_empty() || SHARED_PROFILES.contains(&l.as_str()) {
            return None;
        }
        Some(match self.users.iter().position(|u| *u == l) {
            Some(i) => i,
            None => {
                self.users.push(l);
                self.users.len() - 1
            }
        })
    }

    /// Learns the profile names of `t` (`<root>\Users\*`, and `home/*` under
    /// the root of a Linux tree and of every graft), so `name()` can replace a
    /// bare folder name too.
    pub fn seed(&mut self, t: &Tree) {
        if t.is_empty() {
            return;
        }
        let mut homes = Vec::new();
        if t.info.linux {
            homes.extend(t.find_child_exact(t.root, "home"));
        } else {
            homes.extend(t.find_child_ci(t.root, "Users"));
        }
        for g in t.grafts.iter().filter(|g| (g.fs_root as usize) < t.len()) {
            homes.extend(t.find_child_exact(g.fs_root, "home"));
        }
        // an image with several volumes has a folder for each
        if t.info.method == ScanMethod::Image {
            for &v in t.children(t.root) {
                homes.extend(t.find_child_ci(v, "Users"));
                homes.extend(t.find_child_exact(v, "home"));
            }
        }
        for h in homes {
            for &u in t.children(h) {
                if t.is_dir(u) && t.node(u).flags & flags::DELETED == 0 {
                    self.learn(t.name(u));
                }
            }
        }
    }

    fn find(&self, name: &str) -> Option<usize> {
        if self.users.is_empty() {
            return None;
        }
        let l = name.to_lowercase();
        self.users.iter().position(|u| *u == l)
    }

    fn placeholder(i: usize) -> String {
        format!("<user{}>", i + 1)
    }

    /// The path with every user name replaced; separators are kept as they are.
    pub fn path(&mut self, p: &str) -> String {
        if !self.on {
            return p.to_string();
        }
        let mut out = String::with_capacity(p.len() + 8);
        let mut before: Vec<&str> = Vec::new();
        for seg in p.split_inclusive(['\\', '/']) {
            let name = seg.trim_end_matches(['\\', '/']);
            let profiles = before.last().is_some_and(|b| b.eq_ignore_ascii_case("users") || b.eq_ignore_ascii_case("home")) && top_of_fs(&before[..before.len() - 1]);
            let user = if profiles { self.learn(name) } else { self.find(name) };
            match (user, self.sid(name)) {
                (Some(i), _) => out.push_str(&Self::placeholder(i)),
                (None, Some(s)) => out.push_str(&s),
                (None, None) => out.push_str(name),
            }
            out.push_str(&seg[name.len()..]);
            before.push(name);
        }
        out
    }

    /// A learned user name or a SID becomes its placeholder; any other name stays.
    pub fn name(&mut self, n: &str) -> String {
        if !self.on {
            return n.to_string();
        }
        match self.find(n) {
            Some(i) => Self::placeholder(i),
            None => self.sid(n).unwrap_or_else(|| n.to_string()),
        }
    }

    /// Learns the profile folders of the paths inside a text (an error, a
    /// command). Where a name ends is certain only before a separator or at
    /// the end of a text that is one path; `guess` takes the first word of the
    /// others, for a Windows profile (which can hold spaces) all of it up to a
    /// quote or comma as well, unless a name learned already is there.
    fn learn_from(&mut self, s: &str, guess: bool) {
        let sep = |c: char| matches!(c, '\\' | '/');
        let mut start = 0;
        while let Some(len) = s[start..].find(sep) {
            let word = &s[start..start + len];
            let at = start + len;
            start = at + 1;
            let home = word.eq_ignore_ascii_case("home");
            let before = &s[..at - word.len()];
            if !(home || word.eq_ignore_ascii_case("users")) || !profiles_at(before) {
                continue;
            }
            let rest = s[at..].trim_start_matches(sep);
            let end = rest.find(|c: char| sep(c) || c.is_control() || matches!(c, '"' | '<' | '>' | '|' | '?' | '*' | ':')).unwrap_or(rest.len());
            let name = &rest[..end];
            let closed = rest[end..].starts_with(sep);
            let alone = end == rest.len() && !before.contains(char::is_whitespace);
            // the separator may be that of the next path in a list ("/home/a,/home/b")
            let listed = name.char_indices().any(|(i, c)| matches!(c, ',' | ';' | '`') || c == '\'' && !name[i + 1..].starts_with(char::is_alphanumeric));
            // or of one later in the sentence: a Linux name has no spaces
            let spaced = home && s[at..].starts_with('/') && name.contains(char::is_whitespace);
            if (closed || alone) && name == name.trim() && !listed && !spaced {
                self.learn(if closed { name } else { name.trim_end_matches('.') });
            } else if closed && !home && name.ends_with(char::is_alphanumeric) {
                // a Windows profile may hold such a character itself ("Berg, Mia")
                self.learn(name);
            } else if guess && self.known_at(name, 0).is_none() {
                let quote = |c: char| matches!(c, '\'' | '`' | ',' | ';' | '(' | ')');
                let cut = |stop: &dyn Fn(char) -> bool| name.split(stop).next().unwrap_or("").trim_end_matches(['.', ' ']);
                self.learn(cut(&|c| c.is_whitespace() || quote(c)));
                if !home {
                    self.learn(cut(&quote));
                }
            }
        }
    }

    /// The longest learned name that stands at byte `at` of `s`, as a word of
    /// its own: its index and its length there.
    fn known_at(&self, s: &str, at: usize) -> Option<(usize, usize)> {
        let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        let fold = |c: char| c.to_lowercase().map(|c| if c == 'ς' { 'σ' } else { c });
        let (before, rest) = (s[..at].chars().next_back(), &s[at..]);
        if word(before) && word(rest.chars().next()) {
            return None;
        }
        let mut best: Option<(usize, usize)> = None;
        for (i, u) in self.users.iter().enumerate() {
            let mut want = u.chars().flat_map(fold);
            let mut next = want.next();
            for (o, c) in rest.char_indices() {
                if !fold(c).all(|l| std::mem::replace(&mut next, want.next()) == Some(l)) {
                    break;
                }
                if next.is_none() {
                    let len = o + c.len_utf8();
                    let after = rest[len..].chars().next();
                    // a one-letter name is no drive letter
                    let drive = u.chars().count() == 1 && (after == Some(':') || s[..at].ends_with("/mnt/"));
                    if !(word(Some(c)) && word(after)) && !drive && best.is_none_or(|b| b.1 < len) {
                        best = Some((i, len));
                    }
                    break;
                }
            }
        }
        best
    }

    /// The account SID at the start of `s`, by its length; one that was cut
    /// off as far as it goes.
    fn sid_len(s: &str) -> Option<usize> {
        let head = ["S-1-5-21-", "S-1-12-1-"].iter().find(|h| s.get(..h.len()).is_some_and(|p| p.eq_ignore_ascii_case(h)))?.len();
        let end = s[head..].find(|c: char| !(c.is_ascii_digit() || c == '-')).map_or(s.len(), |e| e + head);
        // it may end before any `-`: the longest that is one
        let whole = std::iter::once(end).chain(s[..end].rmatch_indices('-').map(|m| m.0)).find(|&e| is_account_sid(&s[..e]));
        whole.or(Some(s[..end].trim_end_matches('-').len()).filter(|&e| e > head))
    }

    /// Any text with every learned user name that stands in it as a word, and
    /// every account SID, replaced: `path` for texts that are more than a path.
    pub fn text(&mut self, s: &str) -> String {
        if !self.on {
            return s.to_string();
        }
        self.learn_from(s, false);
        self.learn_from(s, true);
        self.replace(s)
    }

    fn replace(&mut self, s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 16);
        let mut at = 0;
        while let Some(c) = s[at..].chars().next() {
            if let Some(n) = Self::sid_len(&s[at..]) {
                out.push_str(&self.sid_as(&s[at..at + n]));
                at += n;
            } else if let Some((i, n)) = self.known_at(s, at) {
                out.push_str(&Self::placeholder(i));
                at += n;
            } else {
                out.push(c);
                at += c.len_utf8();
            }
        }
        out
    }

    /// `text` for every string of a JSON document but those under the keys in
    /// `own`, which hold the program's own words. Names are learned from the
    /// whole document first, so one is replaced before the path that tells it too.
    pub fn json(&mut self, v: &mut serde_json::Value, own: &[&str]) {
        fn each(v: &mut serde_json::Value, own: &[&str], f: &mut dyn FnMut(&mut String)) {
            match v {
                serde_json::Value::String(s) => f(s),
                serde_json::Value::Array(a) => a.iter_mut().for_each(|v| each(v, own, f)),
                serde_json::Value::Object(o) => o.iter_mut().filter(|(k, _)| !own.contains(&k.as_str())).for_each(|(_, v)| each(v, own, f)),
                _ => {}
            }
        }
        if self.on {
            each(v, own, &mut |s| self.learn_from(s, false));
            each(v, own, &mut |s| self.learn_from(s, true));
            each(v, own, &mut |s| *s = self.replace(s));
        }
    }
}

/// Whether a `Users` or `home` folder that follows `before` in a text holds
/// profiles: `before` ends with the top of a filesystem (see `top_of_fs`).
fn profiles_at(before: &str) -> bool {
    let sep = |c: char| matches!(c, '\\' | '/');
    // where a path can start: at the text's start, after a space, a quote, `=`
    let starts =
        |s: &str| s.chars().next_back().is_none_or(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | '[' | '{' | '=' | ':' | ',' | ';' | '<' | '>' | '|' | '\u{201c}'));
    if !before.ends_with(sep) {
        return false;
    }
    let b = before.trim_end_matches(sep);
    if starts(b) {
        // `/`, or `C:` with nothing but a boundary before it
        return true;
    }
    let Some((up, last)) = b.rsplit_once(sep) else { return false };
    // a drive as Docker and MSYS write it (`/c/Users`)
    if last.len() == 1 && last.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return true;
    }
    if up.strip_suffix("mnt").and_then(|u| u.strip_suffix(sep)).is_some_and(starts) {
        return !last.is_empty();
    }
    // `\\host\share`, `\\?\UNC\host\share`; not `https://host/page`
    let Some((up, host)) = up.rsplit_once(sep) else { return false };
    let share = up.strip_suffix(sep).is_some_and(|u| starts(u) && !u.ends_with(':')) || up.to_ascii_uppercase().ends_with("\\\\?\\UNC");
    share && !host.is_empty() && !last.is_empty()
}

/// Whether a user name may start or end between two characters: "sam_1",
/// "sam2" and "SamBackup" hold the user sam, "samples" does not.
fn word_edge(before: Option<char>, after: Option<char>) -> bool {
    let (Some(b), Some(a)) = (before, after) else { return true };
    if b.is_alphabetic() && a.is_alphabetic() {
        b.is_lowercase() && a.is_uppercase()
    } else {
        !(b.is_numeric() && a.is_numeric())
    }
}

/// User names of at least this many characters are replaced inside a longer
/// word too ("aliceresume").
const LONG_USER: usize = 5;

/// The user names an `Anon` has learned, to be found inside other names.
struct Users {
    /// Lowercase; the index + 1 is the placeholder's number.
    names: Vec<Vec<char>>,
    /// Bytes a name can start with.
    first: [bool; 256],
}

impl Users {
    fn new(anon: &Anon) -> Users {
        let names: Vec<Vec<char>> = if anon.on { anon.users.iter().map(|u| u.chars().collect()).collect() } else { Vec::new() };
        let mut first = [false; 256];
        for c in names.iter().filter_map(|n| n.first()) {
            if c.is_ascii() {
                first[*c as usize] = true;
                first[c.to_ascii_uppercase() as usize] = true;
            }
            // (some letters outside ASCII are ASCII in lowercase)
            first[128..].fill(true);
        }
        Users { names, first }
    }

    /// The longest user name at byte `i` of `name`: (index, end).
    fn at(&self, name: &str, i: usize) -> Option<(usize, usize)> {
        if !self.first[name.as_bytes()[i] as usize] || !name.is_char_boundary(i) {
            return None;
        }
        let mut best: Option<(usize, usize)> = None;
        for (u, want) in self.names.iter().enumerate() {
            let mut left = &want[..];
            let mut end = i;
            for c in name[i..].chars() {
                // a character counts whole: "İ" is two in lowercase
                let low = c.to_lowercase();
                let n = low.len();
                if left.is_empty() || left.len() < n || !low.eq(left[..n].iter().copied()) {
                    break;
                }
                left = &left[n..];
                end += c.len_utf8();
            }
            if !left.is_empty() || best.is_some_and(|b| b.1 >= end) {
                continue;
            }
            let edges = || word_edge(name[..i].chars().next_back(), name[i..].chars().next()) && word_edge(name[..end].chars().next_back(), name[end..].chars().next());
            if want.len() >= LONG_USER || edges() {
                best = Some((u, end));
            }
        }
        best
    }

    /// The name with every user name in it replaced.
    fn hide(&self, name: &str) -> String {
        let mut out = String::with_capacity(name.len() + 8);
        let mut i = 0;
        while let Some(c) = name[i..].chars().next() {
            if let Some((u, end)) = self.at(name, i) {
                out.push_str(&Anon::placeholder(u));
                i = end;
            } else {
                out.push(c);
                i += c.len_utf8();
            }
        }
        out
    }
}

/// A byte of a word: a letter or digit, any part of a character outside ASCII.
fn wordy(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b >= 0x80
}

/// The length of a GUID (8-4-4-4-12 hex digits) at the start of `b`.
fn guid_len(b: &[u8]) -> Option<usize> {
    const LEN: usize = 36;
    let dash = |i: usize| matches!(i, 8 | 13 | 18 | 23);
    let fits = b.len() >= LEN && b[..LEN].iter().enumerate().all(|(i, &c)| if dash(i) { c == b'-' || c == b'_' } else { c.is_ascii_hexdigit() });
    (fits && !b.get(LEN).is_some_and(|&c| wordy(c))).then_some(LEN)
}

/// Whether a word is a long hex string: hex digits, letters and numbers mixed,
/// eight or more, or six with a letter after a number (`f_00a1b2`, but not `abc123`).
fn is_hex(w: &[u8]) -> bool {
    if w.len() < 6 || !w.iter().all(|c| c.is_ascii_hexdigit()) {
        return false;
    }
    let Some(num) = w.iter().position(|c| c.is_ascii_digit()) else { return false };
    w[num..].iter().any(|c| c.is_ascii_alphabetic()) || (w.len() >= 8 && num > 0)
}

/// Writes the pattern of a file name to `out`: `<user1>` for a user name,
/// `<guid>` for a GUID, `#` for a long hex string and for every run of digits,
/// so a date is `#-#-#`. (A hex string can be all digits, so both look the
/// same.) The extension of a known file type stays: `mp4`, `7z`.
fn name_pattern(name: &str, users: &Users, out: &mut Vec<u8>) {
    out.clear();
    let b = name.as_bytes();
    let keep = match kind::ext_range(b) {
        Some((x, y)) if b[x..y].iter().any(u8::is_ascii_digit) && b[x..y].iter().any(u8::is_ascii_alphabetic) => {
            if kind::kind_of_ext(&name[x..y].to_ascii_lowercase()) != Kind::Other {
                x
            } else {
                b.len()
            }
        }
        _ => b.len(),
    };
    let mut i = 0;
    while i < keep {
        if let Some((u, end)) = users.at(name, i) {
            out.extend_from_slice(Anon::placeholder(u).as_bytes());
            i = end;
            continue;
        }
        if b[i].is_ascii_hexdigit() && (i == 0 || !wordy(b[i - 1])) {
            if let Some(n) = guid_len(&b[i..]) {
                out.extend_from_slice(b"<guid>");
                i += n;
                continue;
            }
            let end = b[i..].iter().position(|&c| !wordy(c)).map_or(b.len(), |n| i + n);
            if is_hex(&b[i..end]) {
                out.push(b'#');
                i = end;
                continue;
            }
        }
        if b[i].is_ascii_digit() {
            out.push(b'#');
            while i < keep && b[i].is_ascii_digit() {
                i += 1;
            }
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    out.extend_from_slice(&b[i.min(b.len())..]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::insights::{analyze, Env};
    use crate::tree::{TreeBuilder, TreeInfo};

    const MB: u64 = 1 << 20;
    const NOW: u32 = crate::demo::NOW;

    fn demo() -> (Tree, Analysis) {
        let (t, env) = crate::demo::build(42);
        let a = analyze(&t, &Env { min_bytes: 1, ..env });
        (t, a)
    }

    fn file(b: &mut TreeBuilder, p: u32, n: &str, sz: u64) {
        b.push(p, n, 0, sz, sz, 20_000_000);
    }

    fn mkdirs(b: &mut TreeBuilder, mut p: u32, path: &str) -> u32 {
        for c in path.split('\\') {
            p = b.push(p, c, flags::DIR, 0, 0, 20_000_000);
        }
        p
    }

    fn synthetic(build: impl FnOnce(&mut TreeBuilder, u32)) -> (Tree, Analysis) {
        let mut b = TreeBuilder::new(true);
        let r = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        mkdirs(&mut b, r, "Windows\\System32");
        build(&mut b, r);
        let t = b.finalize(TreeInfo { label: "C:".into(), root_path: "C:\\".into(), ..Default::default() });
        let env = Env { now: 30_000_000, min_bytes: 1, user: Some("me".into()), large_file: 1 << 30, ..Default::default() };
        let a = analyze(&t, &env);
        (t, a)
    }

    fn all() -> Limits {
        Limits { exts: usize::MAX, unknown: usize::MAX, folders: usize::MAX, names: usize::MAX, ..Default::default() }
    }

    fn sorted_desc(v: &[u64]) -> bool {
        v.windows(2).all(|w| w[0] >= w[1])
    }

    #[test]
    fn the_demo_adds_up() {
        let (t, a) = demo();
        let full = inventory(&t, t.root, &a, &all(), NOW, &mut Anon::new(false));
        let kb: u64 = full.kinds.iter().map(|k| k.bytes).sum();
        let eb: u64 = full.extensions.iter().map(|e| e.bytes).sum();
        let kf: u64 = full.kinds.iter().map(|k| k.files).sum();
        let ef: u64 = full.extensions.iter().map(|e| e.files).sum();
        assert_eq!((kb, eb), (full.bytes, full.bytes));
        assert_eq!((kf, ef), (full.files, full.files));
        assert_eq!(full.extensions.len(), full.extensions_total);
        assert!(full.files > 100_000 && full.dirs > 1000, "{} files, {} dirs", full.files, full.dirs);

        let inv = inventory(&t, t.root, &a, &Limits::default(), NOW, &mut Anon::new(false));
        assert!(sorted_desc(&inv.kinds.iter().map(|k| k.bytes).collect::<Vec<_>>()));
        assert!(sorted_desc(&inv.extensions.iter().map(|k| k.bytes).collect::<Vec<_>>()));
        assert!(sorted_desc(&inv.unknown_extensions.iter().map(|k| k.bytes).collect::<Vec<_>>()));
        let lim = Limits::default();
        assert!(inv.extensions.len() <= lim.exts && inv.unknown_extensions.len() <= lim.unknown);
        assert!(inv.unmatched.len() <= lim.folders && inv.names.len() <= lim.names);
        assert!(!inv.unknown_extensions.is_empty() && inv.unknown_extensions.iter().all(|e| e.kind == "Other"));
        // only files of no type are unknown: the extensionless model blobs are not
        let unknown: u64 = full.unknown_extensions.iter().map(|e| e.bytes).sum();
        let other = full.kinds.iter().find(|k| k.kind == "Other").map_or(0, |k| k.bytes);
        assert_eq!(unknown, other);
        let none = full.extensions.iter().find(|e| e.ext.is_empty()).expect("files without an extension");
        let unknown_none = full.unknown_extensions.iter().find(|e| e.ext.is_empty()).expect("unknown files without an extension");
        assert!(unknown_none.bytes < none.bytes && !unknown_none.folder.ends_with("\\blobs"), "{unknown_none:?}");
        assert!(inv.rules.iter().any(|r| r.kind == "name" && r.group == "node_modules" && r.matches >= 1), "{:?}", inv.rules);
        assert!(inv.rules.iter().any(|r| r.kind == "disk" && r.matches >= 1), "detected virtual disks are a rule");
        assert!(inv.rules.iter().any(|r| r.kind == "location" && r.group.is_empty()), "knowledge-only rules are listed");
        assert!(inv.insights.iter().any(|i| i.id == "node_modules"));
        let cloud = inv.flags.iter().find(|f| f.flag == "cloud").expect("cloud flag row");
        assert!(cloud.files >= 300 && cloud.bytes == 0 && cloud.bytes < cloud.logical, "{cloud:?}");
        assert!(cloud.examples.iter().all(|p| p.contains("\\OneDrive\\")), "{:?}", cloud.examples);
        let hl = inv.flags.iter().find(|f| f.flag == "hardlink").expect("hardlink flag row");
        let dup = inv.flags.iter().find(|f| f.flag == "link_dup").expect("link_dup flag row");
        assert!(dup.files > 0 && dup.bytes == 0 && hl.files > dup.files);
        assert!(inv.unexplained > 0 && inv.unexplained < inv.bytes, "{} of {}", inv.unexplained, inv.bytes);
        assert!(!inv.known && inv.path == "C:\\" && inv.scan.grafts.len() == 1);
        let json = serde_json::to_string_pretty(&inv).unwrap();
        assert!(json.len() < 512 * 1024, "{} bytes", json.len());
    }

    #[test]
    fn unmatched_folders_are_unexplained() {
        let (t, a) = demo();
        let roots = covered_roots(&t, &a);
        let inv = inventory(&t, t.root, &a, &Limits::default(), NOW, &mut Anon::new(false));
        assert!(!inv.unmatched.is_empty());
        assert!(sorted_desc(&inv.unmatched.iter().map(|r| r.bytes).collect::<Vec<_>>()));
        for r in &inv.unmatched {
            let id = t.resolve(&r.path).unwrap_or_else(|| panic!("{} resolves", r.path));
            let mut cur = Some(id);
            while let Some(x) = cur.filter(|&x| t.node(x).flags & flags::CONTAINER == 0) {
                assert!(!roots.contains(&x), "{} lies in covered {}", r.path, t.path(x));
                cur = t.parent(x);
            }
            assert!(r.bytes >= MB && r.files > 0 && !r.exts.is_empty(), "{r:?}");
            assert!(r.exts.iter().map(|e| e.bytes).sum::<u64>() <= r.bytes);
        }
        // context, not hotspots
        for p in ["C:\\Windows", "C:\\Program Files", "C:\\Users\\sam", "C:\\Users\\sam\\AppData\\Local", "C:\\Users\\sam\\AppData\\Local\\Packages"] {
            assert!(inv.unmatched.iter().all(|r| r.path != p), "{p} listed");
        }
        // the Linux filesystem inside the Ubuntu disk is not hidden by the disk or by {local}\Packages
        let wsl = "\\\\wsl.localhost\\Ubuntu-24.04\\";
        assert!(inv.unmatched.iter().any(|r| r.path.starts_with(wsl)) || inv.names.iter().any(|n| n.largest.starts_with(wsl)), "{:#?}", inv.unmatched);
        let usr = inv.unmatched.iter().find(|r| r.path.starts_with(&format!("{wsl}usr\\"))).expect("a folder in /usr");
        assert_eq!(usr.within, "System programs");
        // the unused space inside the disk is explained
        let vhdx = t.grafts[0].container;
        let slack: u64 = t.children(vhdx).iter().filter(|&&c| t.node(c).flags & flags::SLACK != 0).map(|&c| t.node(c).alloc).sum();
        let disk = inventory(&t, vhdx, &a, &Limits::default(), NOW, &mut Anon::new(false));
        assert!(slack > 0 && disk.unexplained > 0 && disk.unexplained + slack <= disk.bytes, "{} + {slack} of {}", disk.unexplained, disk.bytes);
        assert!(disk.unexplained <= inv.unexplained);
    }

    #[test]
    fn hotspots_pick_where_bytes_spread() {
        let (t, a) = synthetic(|b, r| {
            let x = mkdirs(b, r, "A");
            for s in ["one", "two"] {
                let d = mkdirs(b, x, s);
                file(b, d, "part.bin", 10 * MB);
            }
            let bb = mkdirs(b, r, "B");
            file(b, bb, "small.txt", MB);
            let c = mkdirs(b, bb, "C");
            file(b, c, "big.dat", 9 * MB);
            let p = mkdirs(b, r, "proj");
            file(b, p, "package.json", 2000);
            file(b, p, "data.bin", 3 * MB);
            file(b, p, "notes.txt", MB);
            let nm = mkdirs(b, p, "node_modules");
            file(b, nm, "lib.js", 50 * MB);
            let me = mkdirs(b, r, "Users\\me");
            let lc = mkdirs(b, me, "AppData\\Local\\Packages\\App\\LocalCache");
            file(b, lc, "x.bin", 2 * MB);
            file(b, lc, "y.dat", 2 * MB);
        });
        let inv = inventory(&t, t.root, &a, &Limits::default(), NOW, &mut Anon::new(false));
        let row = |p: &str| inv.unmatched.iter().find(|r| r.path == p);
        assert_eq!(row("C:\\A").map(|r| r.bytes), Some(20 * MB));
        assert!(row("C:\\B\\C").is_some() && row("C:\\B").is_none(), "{:#?}", inv.unmatched);
        assert!(inv.unmatched.iter().all(|r| !r.path.contains("node_modules")));
        let proj = row("C:\\proj").expect("proj");
        assert_eq!(proj.bytes, 4 * MB + 2000);
        assert_eq!(proj.files, 3);
        let exts: Vec<&str> = proj.exts.iter().map(|e| e.ext.as_str()).collect();
        assert_eq!(exts, ["bin", "txt", "json"]);
        let lc = row("C:\\Users\\me\\AppData\\Local\\Packages\\App\\LocalCache").expect("LocalCache");
        assert_eq!(lc.within, "App data of Store/MSIX apps");
        assert!(row("C:\\Users\\me\\AppData\\Local\\Packages\\App").is_none());
        // bytes no rule explains: everything but node_modules
        assert_eq!(inv.unexplained, inv.bytes - 50 * MB);
        // a report on the node_modules folder itself
        let nm = t.resolve("proj\\node_modules").unwrap();
        let inside = inventory(&t, nm, &a, &Limits::default(), NOW, &mut Anon::new(false));
        assert!(inside.known && inside.unexplained == 0 && inside.unmatched.is_empty() && inside.names.is_empty());
        assert!(inside.rules.iter().any(|r| r.group == "node_modules") && inside.insights.iter().any(|i| i.id == "node_modules"));
    }

    #[test]
    fn model_blobs_are_no_unknown_extension() {
        let (t, a) = synthetic(|b, r| {
            let blobs = mkdirs(b, r, "Users\\me\\.ollama\\models\\blobs");
            file(b, blobs, "sha256-1f2e", 40 * MB);
            file(b, blobs, "sha256-9a8b", 20 * MB);
            let other = mkdirs(b, r, "Tools");
            file(b, other, "LICENSE", MB);
            file(b, other, "data.qqq", 2 * MB);
        });
        let inv = inventory(&t, t.root, &a, &Limits::default(), NOW, &mut Anon::new(false));
        let row = |rows: &[ExtRow], e: &str| rows.iter().find(|r| r.ext == e).map(|r| (r.kind.clone(), r.files, r.bytes));
        // the extension's row has every file, typed as most of its bytes are; the unknown one only the files of no type
        assert_eq!(row(&inv.extensions, ""), Some(("Model".into(), 3, 61 * MB)));
        assert_eq!(row(&inv.unknown_extensions, ""), Some(("Other".into(), 1, MB)));
        assert_eq!(row(&inv.unknown_extensions, "qqq"), Some(("Other".into(), 1, 2 * MB)));
        assert_eq!(inv.unknown_extensions.iter().find(|r| r.ext.is_empty()).map(|r| r.folder.as_str()), Some("C:\\Tools"));
    }

    #[test]
    fn frequent_names_need_three() {
        let (t, a) = synthetic(|b, r| {
            for p in ["p1", "p2", "p3"] {
                let d = mkdirs(b, r, p);
                for (n, sz) in [("cachey", 2 * MB), ("fooCache", MB), (".git", MB), ("__pycache__", 2 * MB), ("stuff", 5 * MB)] {
                    let c = mkdirs(b, d, n);
                    file(b, c, "blob", sz);
                }
            }
            for p in ["q1", "q2"] {
                let d = mkdirs(b, r, p);
                let c = mkdirs(b, d, "pair");
                file(b, c, "blob", 5 * MB);
            }
        });
        let inv = inventory(&t, t.root, &a, &Limits::default(), NOW, &mut Anon::new(false));
        let name = |n: &str| inv.names.iter().find(|r| r.name.eq_ignore_ascii_case(n));
        let c = name("cachey").expect("cachey");
        assert_eq!((c.count, c.bytes, c.files, c.hint), (3, 6 * MB, 3, "cache"));
        assert!(c.largest.starts_with("C:\\p") && c.largest.ends_with("\\cachey"));
        assert_eq!(name("fooCache").map(|r| r.hint), Some("cache"));
        let git = name(".git").expect(".git");
        assert_eq!((git.hint, git.known_as.as_str()), ("artifact", "Git repository data"));
        assert_eq!(name("stuff").map(|r| (r.bytes, r.hint)), Some((15 * MB, "")));
        assert!(name("pair").is_none() && name("__pycache__").is_none(), "{:#?}", inv.names);
        // cache-like names keep their slots when the list is short
        let one = inventory(&t, t.root, &a, &Limits { names: 1, ..Default::default() }, NOW, &mut Anon::new(false));
        assert_eq!(one.names.len(), 1);
        assert!(!one.names[0].hint.is_empty());
    }

    #[test]
    fn a_folder_inventory_stays_inside() {
        let (t, a) = demo();
        let scope = t.resolve("Users\\sam\\code\\trace2sdk").unwrap();
        let inv = inventory(&t, scope, &a, &all(), NOW, &mut Anon::new(false));
        let base = format!("{}\\", t.path(scope));
        assert_eq!(inv.path, t.path(scope));
        let mut paths: Vec<&str> = Vec::new();
        paths.extend(inv.rules.iter().map(|r| r.largest.as_str()));
        paths.extend(inv.unmatched.iter().map(|r| r.path.as_str()));
        paths.extend(inv.names.iter().map(|r| r.largest.as_str()));
        paths.extend(inv.flags.iter().flat_map(|f| f.examples.iter().map(|s| s.as_str())));
        paths.extend(inv.extensions.iter().map(|e| e.folder.as_str()));
        assert!(!inv.rules.is_empty() && !inv.extensions.is_empty());
        for p in paths {
            assert!(p.starts_with(&base) || p == t.path(scope), "{p} outside {base}");
        }
        let mut files = 0u64;
        t.for_each_in(scope, |_, nd| files += counts_as_file(nd) as u64);
        assert_eq!(inv.files, files);
        assert!(inv.insights.iter().any(|i| i.id == "rust-target"));
        assert!(inv.extensions.iter().any(|e| e.ext == "rlib"));
        assert_eq!(inv.within, "User profiles");
    }

    #[test]
    fn names_inside_a_message_are_replaced() {
        let mut an = Anon::new(true);
        an.learn("Sam");
        let sid = "S-1-5-21-1111111111-222222222-3333333333-1001";
        for (raw, want) in [
            ("cannot open C:\\Users\\sam\\x.txt: denied", "cannot open C:\\Users\\<user1>\\x.txt: denied"),
            // as `{:?}` writes a path
            ("Os { path: \"C:\\\\Users\\\\SAM\\\\a b\" }", "Os { path: \"C:\\\\Users\\\\<user1>\\\\a b\" }"),
            // a word of its own, not a part of one
            ("sam's samples, Sam_old", "<user1>'s samples, <user1>_old"),
            // names not known yet, at the end of a path and before they show up behind one
            ("bob: 'C:\\Users\\bob' is gone", "<user2>: 'C:\\Users\\<user2>' is gone"),
            ("\\\\wsl.localhost\\Ubuntu\\home\\Jane Doe\\x", "\\\\wsl.localhost\\Ubuntu\\home\\<user3>\\x"),
            ("D:\\Users\\O'Brien\\x", "D:\\Users\\<user4>\\x"),
            ("C:\\Users\\Public\\x and /home", "C:\\Users\\Public\\x and /home"),
            ("index out of bounds: the len is 3 but the index is 5", "index out of bounds: the len is 3 but the index is 5"),
        ] {
            assert_eq!(an.text(raw), want);
        }
        assert_eq!(an.text(&format!("HKU\\{sid}_Classes, {}", sid.to_lowercase())), "HKU\\<sid1>_Classes, <sid1>");
        // well-known SIDs name no one, and a cut one is replaced as far as it goes
        assert_eq!(an.text("S-1-5-18 S-1-5-21- S-1-5-21-77-"), "S-1-5-18 S-1-5-21- <sid2>-");
        // a short name may be a word of the message: rather one too many replaced than a name left
        let mut short = Anon::new(true);
        short.learn("is");
        assert_eq!(short.text("this is C:\\Users\\is\\x"), "this <user1> C:\\Users\\<user1>\\x");
        // letters whose lowercase is longer, and text cut anywhere
        let mut odd = Anon::new(true);
        odd.learn("İpek");
        assert_eq!(odd.text("/home/İPEK/ß"), "/home/<user1>/ß");
        for t in ["\\users\\", "/home//", "é/users/é", ""] {
            an.text(t);
        }
        assert_eq!(Anon::new(false).text("C:\\Users\\sam"), "C:\\Users\\sam");
    }

    #[test]
    fn user_names_are_replaced() {
        let mut an = Anon::new(true);
        assert_eq!(an.path("C:\\Users\\sam\\AppData"), "C:\\Users\\<user1>\\AppData");
        assert_eq!(an.path("\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam\\.cache"), "\\\\wsl.localhost\\Ubuntu-24.04\\home\\<user1>\\.cache");
        assert_eq!(an.path("/home/alec/x"), "/home/<user2>/x");
        assert_eq!(an.path("C:\\Users\\Public\\Desktop"), "C:\\Users\\Public\\Desktop");
        assert_eq!(an.path("/mnt/c/Users/Teich"), "/mnt/c/Users/<user3>");
        assert_eq!(an.path("C:\\USERS\\SAM\\x"), "C:\\USERS\\<user1>\\x");
        assert_eq!(an.name("Teich"), "<user3>");
        assert_eq!(an.name("Public"), "Public");
        assert_eq!(an.path("\\\\nas\\backup\\Users\\kim\\x"), "\\\\nas\\backup\\Users\\<user4>\\x");
        // a project's users or home folder names no one
        assert_eq!(an.path("C:\\src\\shop\\app\\views\\users\\components"), "C:\\src\\shop\\app\\views\\users\\components");
        assert_eq!(an.path("/srv/www/pages/home/index.tsx"), "/srv/www/pages/home/index.tsx");
        assert_eq!(an.name("components"), "components");
        // a name learned at the top is replaced anywhere
        assert_eq!(an.path("C:\\msys64\\home\\sam"), "C:\\msys64\\home\\<user1>");
        // account SIDs, the same one the same placeholder
        let sid = "S-1-5-21-3623811015-3361044348-30300820-1013";
        assert_eq!(an.path(&format!("C:\\$Recycle.Bin\\{sid}\\$RXYZ.iso")), "C:\\$Recycle.Bin\\<sid1>\\$RXYZ.iso");
        assert_eq!(an.path("C:\\Users\\sam\\AppData\\Roaming\\Microsoft\\Protect\\S-1-12-1-1-2-3-4"), "C:\\Users\\<user1>\\AppData\\Roaming\\Microsoft\\Protect\\<sid2>");
        assert_eq!(an.name(&sid.to_lowercase()), "<sid1>");
        assert_eq!(an.path("C:\\$Recycle.Bin\\S-1-5-18"), "C:\\$Recycle.Bin\\S-1-5-18");
        let mut off = Anon::new(false);
        assert_eq!(off.path("C:\\Users\\sam\\AppData"), "C:\\Users\\sam\\AppData");
        assert_eq!(off.name("sam"), "sam");
        assert_eq!(off.path(&format!("C:\\$Recycle.Bin\\{sid}")), format!("C:\\$Recycle.Bin\\{sid}"));

        // learned names are replaced anywhere, the running user first
        let (t, a) = demo();
        let mut an = Anon::new(true);
        an.learn("sam");
        an.seed(&t);
        assert_eq!(an.name("sam"), "<user1>");
        assert_eq!(an.name("SAM"), "<user1>");
        assert_eq!(an.path("D:\\Backups\\Sam\\x"), "D:\\Backups\\<user1>\\x");
        assert_eq!(an.path("torchinductor_sam"), "torchinductor_sam");
        let mut seeded = Anon::new(true);
        seeded.seed(&t);
        assert_eq!(seeded.name("sam"), "<user1>");

        let inv = inventory(&t, t.root, &a, &Limits::default(), NOW, &mut an);
        let json = serde_json::to_string(&inv).unwrap();
        for leak in ["\\\\sam\\\\", "/sam/", "\"sam\"", "\\\\sam\""] {
            let at = json.find(leak).map(|i| &json[i.saturating_sub(200)..(i + 50).min(json.len())]);
            assert!(at.is_none(), "{leak} in the report: {at:?}");
        }
        assert!(json.contains("\\\\Users\\\\<user1>\\\\") && json.contains("\\\\home\\\\<user1>\\\\"));
    }

    fn pattern(name: &str, users: &[&str]) -> String {
        let mut an = Anon::new(true);
        for u in users {
            an.learn(u);
        }
        let mut out = Vec::new();
        name_pattern(name, &Users::new(&an), &mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn file_names_become_patterns() {
        for (name, want) in [
            ("RdClientAutoTrace-20261224-055751.etl", "RdClientAutoTrace-#-#.etl"),
            ("MSRDCEventProcessor_2.etl", "MSRDCEventProcessor_#.etl"),
            ("backup 2026-12-24.zip", "backup #-#-#.zip"),
            ("{3F2504E0-4F89-11D3-9A0C-0305E82C3301}.tmp", "{<guid>}.tmp"),
            ("sha256-9f86d081884c7d65", "sha#-#"),
            ("f_00a1b2", "f_#"),
            ("f_001234", "f_#"),
            // words and short names stay
            ("facade.txt", "facade.txt"),
            ("abc123.txt", "abc#.txt"),
            ("feedback_added.md", "feedback_added.md"),
            // the extension of a known type stays, a counter in its place does not
            ("clip 12.mp4", "clip #.mp4"),
            ("disc.7z", "disc.7z"),
            ("disc.7z.001", "disc.#z.#"),
            ("disc.r07", "disc.r#"),
            (".5", ".#"),
            ("Übung 7 ✓.pdf", "Übung # ✓.pdf"),
            ("é1é.x2", "é#é.x#"),
            ("", ""),
        ] {
            assert_eq!(pattern(name, &[]), want, "{name}");
        }
    }

    #[test]
    fn user_names_inside_file_names_are_replaced() {
        let users = ["sam", "samuel", "Jürgen", "kim2", "alice"];
        for (name, want) in [
            ("sam_notes_1.txt", "<user1>_notes_#.txt"),
            ("Backup-SAM-2024.zip", "Backup-<user1>-#.zip"),
            ("SamBackup.zip", "<user1>Backup.zip"),
            ("mySam.zip", "my<user1>.zip"),
            ("sam2.log", "<user1>#.log"),
            ("samuel.log", "<user2>.log"),
            ("samples.txt", "samples.txt"),
            ("flotsam.txt", "flotsam.txt"),
            ("JÜRGEN 3.doc", "<user3> #.doc"),
            // a digit of the name is no counter
            ("kim2_4.log", "<user4>_#.log"),
            ("kim25.log", "kim#.log"),
            // long names inside words too
            ("aliceresume.pdf", "<user5>resume.pdf"),
            ("1.sam", "#.<user1>"),
        ] {
            assert_eq!(pattern(name, &users), want, "{name}");
        }
        assert_eq!(pattern("Ali\u{212A}e.txt", &["alike"]), "<user1>.txt", "a letter with an ASCII lowercase form");
        // "İ" is two characters in lowercase: no match of nothing, no half a character
        assert_eq!(pattern("İ.txt", &["i"]), "İ.txt");
        assert_eq!(pattern("alİ.txt", &["ali"]), "alİ.txt");
        assert_eq!(pattern("İ.txt", &["İ"]), "<user1>.txt");

        // an extension is part of the name, also where only it is listed
        let (t, a) = synthetic(|b, r| {
            let d = mkdirs(b, r, "odd");
            b.push(d, "backup.sam", flags::HIDDEN, 5 * MB, 5 * MB, NOW);
        });
        let mut an = Anon::new(true);
        an.learn("sam");
        let inv = inventory(&t, t.root, &a, &Limits::default(), NOW, &mut an);
        assert!(!serde_json::to_string(&inv).unwrap().contains("sam"));
        assert_eq!((inv.extensions[0].ext.as_str(), inv.unmatched[0].exts[0].ext.as_str()), ("<user1>", "<user1>"));

        let mut off = Anon::new(false);
        off.learn("sam");
        assert_eq!(Users::new(&off).hide("sam_1"), "sam_1");
    }

    /// Issue #26: a flat folder of traces inside Temp, which a rule explains.
    #[test]
    fn a_flat_folder_in_a_known_place_is_described() {
        const DAY: u32 = 1440;
        let (t, a) = synthetic(|b, r| {
            let temp = mkdirs(b, r, "Users\\me\\AppData\\Local\\Temp");
            let d = mkdirs(b, temp, "DiagOutputDir");
            for i in 0..208u32 {
                let age = if i < 5 { 2 } else { 20 };
                b.push(d, &format!("RdClientAutoTrace-202612{:02}-{:06}.etl", i % 28 + 1, i * 37), 0, 10 * MB + i as u64, 10 * MB, NOW - age * DAY);
            }
            for i in 0..3 {
                b.push(d, &format!("MSRDCEventProcessor_{i}.etl"), 0, 100, 0, NOW - 400 * DAY);
            }
            b.push(d, "divorce papers.pdf", flags::HIDDEN | flags::READONLY, 5 * MB, 5 * MB, 0);
            b.push(d, "salary me 1.pdf", 0, MB, MB, NOW - 100 * DAY);
            b.push(d, "salary me 2.pdf", 0, MB, MB, NOW - 200 * DAY);
            for (n, sz) in [("me-cache", 9), ("Other", 20)] {
                let o = mkdirs(b, temp, n);
                file(b, o, "x.bin", sz * MB);
            }
        });
        let scope = t.resolve("Users\\me\\AppData\\Local\\Temp\\DiagOutputDir").unwrap();
        let mut an = Anon::new(true);
        an.learn("me");
        let inv = inventory(&t, scope, &a, &Limits::default(), NOW, &mut an);
        assert!(inv.known && inv.unexplained == 0 && inv.unmatched.is_empty());
        let f = &inv.folder;
        assert_eq!((f.files, f.bytes, f.path.as_str()), (inv.files, inv.bytes, "C:\\Users\\<user1>\\AppData\\Local\\Temp\\DiagOutputDir"));
        let rows: Vec<_> = f.patterns.iter().map(|p| (p.name.as_str(), p.files, p.bytes, p.min, p.max)).collect();
        assert_eq!(rows, [("RdClientAutoTrace-#-#.etl", 208, 2080 * MB, 10 * MB, 10 * MB + 207), ("MSRDCEventProcessor_#.etl", 3, 0, 100, 100)]);
        assert_eq!((f.patterns_more, f.patterns_rare), (None, Some(LeftOut { patterns: 2, files: 3, bytes: 7 * MB })));
        let ages: Vec<_> = f.ages.iter().map(|x| (x.age, x.files, x.bytes)).collect();
        assert_eq!(ages, [("<7d", 5, 50 * MB), ("<30d", 203, 2030 * MB), ("<6mo", 1, MB), ("<1y", 1, MB), ("older", 3, 0), ("unknown", 1, 5 * MB)]);
        assert_eq!((f.oldest.clone(), f.newest.clone()), (fmt::date(NOW - 400 * DAY), fmt::date(NOW - 2 * DAY)));
        assert_eq!(f.sizes, Some(Sizes { min: 100, median: 10 * MB + 100, max: 10 * MB + 207 }));
        // next to it, by size
        assert_eq!(f.neighbours, ["Other", "<user1>-cache"]);
        // no name of one or two files anywhere, also not as the example of a flag
        let json = serde_json::to_string(&inv).unwrap();
        assert!(!json.contains("divorce") && !json.contains("salary"), "{json}");
        let hidden = inv.flags.iter().find(|r| r.flag == "hidden").unwrap();
        assert_eq!(hidden.examples, [format!("{}\\*.pdf", f.path)]);
    }

    #[test]
    fn age_groups_end_where_they_say() {
        let (t, a) = synthetic(|b, r| {
            let d = mkdirs(b, r, "ages");
            for (i, days) in [0, 6, 7, 29, 30, 182, 183, 364, 365, 9000].into_iter().enumerate() {
                b.push(d, &format!("f{i}.dat"), 0, 1, 1, NOW - days * 1440);
            }
            // a clock that runs ahead
            b.push(d, "f10.dat", 0, 1, 1, NOW + 5000);
        });
        let inv = inventory(&t, t.resolve("ages").unwrap(), &a, &Limits::default(), NOW, &mut Anon::new(false));
        let ages: Vec<_> = inv.folder.ages.iter().map(|x| (x.age, x.files)).collect();
        assert_eq!(ages, [("<7d", 3), ("<30d", 2), ("<6mo", 2), ("<1y", 2), ("older", 2)]);
    }

    #[test]
    fn markers_name_the_project_around() {
        let (t, a) = synthetic(|b, r| {
            file(b, r, "package.json", 10);
            let g = mkdirs(b, r, "games\\Secret");
            file(b, g, "SecretGame.uproject", 10);
            let s = mkdirs(b, g, "Stuff\\Deep");
            file(b, s, "a.bin", 5 * MB);
            let me = mkdirs(b, r, "Users\\me");
            file(b, me, "package.json", 10);
            let o = mkdirs(b, me, "odd");
            file(b, o, "b.bin", 4 * MB);
        });
        let inv = inventory(&t, t.root, &a, &Limits::default(), NOW, &mut Anon::new(false));
        let row = |p: &str| inv.unmatched.iter().find(|r| r.path == p).unwrap_or_else(|| panic!("{p}: {:#?}", inv.unmatched));
        assert_eq!(row("C:\\games\\Secret\\Stuff\\Deep").markers, Some(Markers { path: "C:\\games\\Secret".into(), files: vec!["*.uproject"] }));
        // a stray file in the profile or the drive says nothing about the folders below
        assert_eq!(row("C:\\Users\\me\\odd").markers, None);
        assert!(!serde_json::to_string(&inv).unwrap().contains("SecretGame"));
    }

    #[test]
    fn described_folders_add_up() {
        let (t, a) = demo();
        let mut an = Anon::new(true);
        an.learn("sam");
        an.seed(&t);
        let lim = Limits::default();
        let inv = inventory(&t, t.root, &a, &lim, NOW, &mut an);
        let slack: Vec<u64> = t.nodes.iter().filter(|n| n.flags & flags::SLACK != 0).map(|n| n.alloc).collect();
        assert_eq!((inv.folder.files + slack.len() as u64, inv.folder.bytes + slack.iter().sum::<u64>()), (inv.files, inv.bytes));
        for f in std::iter::once(&inv.folder).chain(&inv.unmatched) {
            assert_eq!(f.ages.iter().fold((0, 0), |s, x| (s.0 + x.files, s.1 + x.bytes)), (f.files, f.bytes), "{}", f.path);
            let left = [f.patterns_more, f.patterns_rare].into_iter().flatten().fold((0, 0), |s, x| (s.0 + x.files, s.1 + x.bytes));
            assert_eq!(f.patterns.iter().fold(left, |s, x| (s.0 + x.files, s.1 + x.bytes)), (f.files, f.bytes), "{}", f.path);
            assert!(f.patterns.len() <= lim.patterns && f.patterns.iter().all(|p| p.files >= 3 && p.min <= p.max));
            assert!(sorted_desc(&f.patterns.iter().map(|p| p.bytes).collect::<Vec<_>>()));
            assert!(f.neighbours.len() <= lim.neighbours);
            let s = f.sizes.expect("files");
            assert!(s.min <= s.median && s.median <= s.max);
        }
        // no path ends in the name of a file
        let inv = inventory(&t, t.root, &a, &lim, NOW, &mut Anon::new(false));
        let paths = inv.flags.iter().flat_map(|f| &f.examples).chain(inv.rules.iter().map(|r| &r.largest));
        for p in paths {
            assert!(t.resolve(p).map_or(p.contains('*'), |id| t.is_dir(id)), "{p}");
        }
    }

    #[test]
    fn user_names_are_replaced_in_any_text() {
        let mut an = Anon::new(true);
        an.learn("sam");
        for (raw, want) in [
            ("Access to C:\\Users\\Sam\\x is denied. (os error 5)", "Access to C:\\Users\\<user1>\\x is denied. (os error 5)"),
            ("Delete \u{201c}sam\u{201d}", "Delete \u{201c}<user1>\u{201d}"),
            ("torchinductor_sam, sam.bak SAM", "torchinductor_<user1>, <user1>.bak <user1>"),
            // part of another word it is no name
            ("same samples in Samsung, flotsam", "same samples in Samsung, flotsam"),
            ("rm -rf '/home/kim/.cache'", "rm -rf '/home/<user2>/.cache'"),
            ("cannot open /home/lee: denied", "cannot open /home/<user3>: denied"),
            ("folder not found: D:\\Users\\Ann Lee\\x", "folder not found: D:\\Users\\<user4>\\x"),
            ("Ann Lee, ann, Lee", "<user4>, ann, <user3>"),
            ("\\\\?\\C:\\Users\\bob", "\\\\?\\C:\\Users\\<user5>"),
            ("in \\\\nas\\my share\\Users\\eve\\x", "in \\\\nas\\my share\\Users\\<user6>\\x"),
            ("\\\\?\\UNC\\nas\\d\\Users\\uwe\\x", "\\\\?\\UNC\\nas\\d\\Users\\<user7>\\x"),
            ("/mnt/c/Users/ida/x", "/mnt/c/Users/<user8>/x"),
            ("C:\\Users\\Public\\Desktop", "C:\\Users\\Public\\Desktop"),
            // a project's folder, a web page
            ("C:\\src\\app\\users\\list, /srv/www/home/page", "C:\\src\\app\\users\\list, /srv/www/home/page"),
            ("https://example.com/docs/users/guide", "https://example.com/docs/users/guide"),
            ("users/list home/page", "users/list home/page"),
        ] {
            assert_eq!(an.text(raw), want, "{raw}");
        }
        let sid = "S-1-5-21-3623811015-3361044348-30300820-1013";
        assert_eq!(an.text(&format!("key {sid}_Classes, {sid}-7; S-1-5-18")), "key <sid1>_Classes, <sid1>-7; S-1-5-18");
        // letters whose lower case is longer or depends on their place
        an.learn("\u{130}pek");
        an.learn("\u{393}\u{399}\u{3a9}\u{3a1}\u{393}\u{39f}\u{3a3}");
        assert_eq!(an.text("x \u{130}PEK \u{393}\u{399}\u{3a9}\u{3a1}\u{393}\u{39f}\u{3a3} \u{3b3}\u{3b9}\u{3c9}\u{3c1}\u{3b3}\u{3bf}\u{3c2}"), "x <user9> <user10> <user10>");
        // a one-letter name leaves drives alone
        let mut one = Anon::new(true);
        one.learn("c");
        assert_eq!(one.text("C:\\Users\\c\\x on /mnt/c"), "C:\\Users\\<user1>\\x on /mnt/c");
        assert_eq!(Anon::new(false).text("C:\\Users\\sam"), "C:\\Users\\sam");
    }

    #[test]
    fn a_document_is_replaced_as_a_whole() {
        // the bare name comes before the path that tells it is one
        let raw = serde_json::json!({ "title": "Delete kim", "kind": "kim", "n": 3, "list": [{ "path": "C:\\Users\\kim\\x" }, null] });
        let mut v = raw.clone();
        Anon::new(true).json(&mut v, &["kind"]);
        assert_eq!(v, serde_json::json!({ "title": "Delete <user1>", "kind": "kim", "n": 3, "list": [{ "path": "C:\\Users\\<user1>\\x" }, null] }));
        let mut v = raw.clone();
        Anon::new(false).json(&mut v, &[]);
        assert_eq!(v, raw);
    }

    #[test]
    fn an_image_with_several_volumes_tells_its_users() {
        let mut b = TreeBuilder::new(true);
        let r = b.push(NONE, "pc.vhdx", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        mkdirs(&mut b, r, "Partition 1 (NTFS)\\Users\\kim");
        mkdirs(&mut b, r, "Partition 2 (ext4)\\home\\lee");
        let t = b.finalize(TreeInfo { root_path: "D:\\pc.vhdx".into(), method: ScanMethod::Image, ..Default::default() });
        let mut an = Anon::new(true);
        an.seed(&t);
        assert_eq!((an.name("kim"), an.name("lee")), ("<user1>".into(), "<user2>".into()));
    }

    #[test]
    fn user_names_are_replaced_in_texts() {
        let mut an = Anon::new(true);
        an.learn("sam");
        // paths in messages, whatever stands around them
        for (text, want) in [
            (
                "mktemp: failed to create file via template '/home/alec/tmp/.strata.XXXXXX': No space left on device",
                "mktemp: failed to create file via template '/home/<user2>/tmp/.strata.XXXXXX': No space left on device",
            ),
            ("cannot open /home/kim: Permission denied (os error 13)", "cannot open /home/<user3>: Permission denied (os error 13)"),
            ("rm -rf '/home/kim' \"/home/alec\"", "rm -rf '/home/<user3>' \"/home/<user2>\""),
            ("sh: 1: cd: can't cd to /home/SAM", "sh: 1: cd: can't cd to /home/<user1>"),
            ("chown: invalid user: 'sam:sam'", "chown: invalid user: '<user1>:<user1>'"),
            ("open \\\\wsl.localhost\\Debian GNU\\home\\lee\\x failed", "open \\\\wsl.localhost\\Debian GNU\\home\\<user4>\\x failed"),
            ("HOME=/home/lee, /mnt/c/Users/Mia Berg/x", "HOME=/home/<user4>, /mnt/c/Users/<user5>/x"),
            ("bind /run/desktop/mnt/host/c/Users/noa/x", "bind /run/desktop/mnt/host/c/Users/<user6>/x"),
            ("samples of sam2 in C:\\src\\views\\users\\components", "samples of sam2 in C:\\src\\views\\users\\components"),
            ("C:\\Users\\Public\\x, /srv/www/home/index.tsx", "C:\\Users\\Public\\x, /srv/www/home/index.tsx"),
            ("Delete \u{201c}Sam\u{201d}", "Delete \u{201c}<user1>\u{201d}"),
            ("", ""),
        ] {
            assert_eq!(an.text(text), want);
        }
        assert_eq!(an.text("SID S-1-5-21-3623811015-3361044348-30300820-1013: denied; S-1-5-18"), "SID <sid1>: denied; S-1-5-18");
        // lists of paths: the names that are certain come first, each alone is known afterwards
        let mut list = Anon::new(true);
        assert_eq!(list.text("/home/kim,/home/lee;/home/ann/x '/home/bo'/y"), "/home/<user2>,/home/<user3>;/home/<user1>/x '/home/<user4>'/y");
        assert_eq!(list.text("kim lee ann bo"), "<user2> <user3> <user1> <user4>");
        assert_eq!(list.text("C:\\Users\\zoe, /mnt/c"), "C:\\Users\\<user5>, /mnt/c");
        for p in ["C:\\Users\\Berg, Mia\\x", "C:\\Users\\Pat O'Neil\\x"] {
            let t = list.text(p);
            assert!(["Berg", "Mia", "Pat", "Neil"].iter().all(|n| !t.contains(n)), "{t}");
        }
        // a name at the end of a message, with a space or a full stop
        let t = an.text("access denied: C:\\Users\\Ida Holm.");
        assert!(!t.contains("Ida") && !t.contains("Holm"), "{t}");
        // characters whose lowercase is longer, and names that hold them
        an.learn("J\u{fc}rgen");
        assert_eq!(an.text("\u{130}x J\u{dc}RGEN \u{130}"), format!("\u{130}x {} \u{130}", an.name("j\u{fc}rgen")));
        assert_eq!(Anon::new(false).text("/home/alec"), "/home/alec");
    }
}
