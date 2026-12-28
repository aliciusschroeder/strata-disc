//! Inventory of a scanned folder or drive for extending the knowledge base:
//! file types per extension, flags, the rules that matched, and the large
//! folders and frequent folder names nothing explains yet. Sizes, names and
//! paths only; never file contents.

use crate::fmt;
use crate::insights::{self, kb, Analysis, Category, Known, Safety};
use crate::kind::Kind;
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
    /// How often a folder name must occur to be listed.
    pub min_count: u32,
    /// Smallest unexplained folder, and smallest total of a frequent name.
    pub min_folder: u64,
    /// Example paths per flag.
    pub examples: usize,
    /// Extensions listed per unexplained folder.
    pub folder_exts: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { exts: 150, unknown: 100, folders: 100, names: 100, min_count: 3, min_folder: 1 << 20, examples: 3, folder_exts: 5 }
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
    /// The largest by size.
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

#[derive(Clone, Debug, Default, Serialize)]
pub struct FolderRow {
    pub path: String,
    /// Unexplained bytes and files below the folder.
    pub bytes: u64,
    pub files: u64,
    pub modified: String,
    /// What Strata calls the nearest folder around it ("" if nothing).
    pub within: String,
    pub exts: Vec<ExtBytes>,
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
/// Costs one walk of the scope plus linear passes over its folders.
pub fn inventory(t: &Tree, scope: u32, a: &Analysis, lim: &Limits, anon: &mut Anon) -> Inventory {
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
    // their top extensions: each file adds to the selected folders above it,
    // found through the nearest one (`near`) and the next one up (`up`)
    let mut ext_rows: Vec<FxHashMap<u16, u64>> = vec![FxHashMap::default(); rows.len()];
    if !rows.is_empty() {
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
        for i in 0..m {
            if cov[i] || near[i] == NO {
                continue;
            }
            for &c in t.children(dirs[i]) {
                let nd = t.node(c);
                if nd.flags & flags::DELETED != 0 || dir_like(nd) || !counts_as_file(nd) || is_root(c, nd) {
                    continue;
                }
                let (_, e) = kind_ext(t, c, nd);
                let mut r = near[i];
                while r != NO {
                    *ext_rows[r as usize].entry(e).or_default() += nd.alloc;
                    r = up[r as usize];
                }
            }
        }
    }
    let ext_name = |e: u16| t.exts.get(e as usize).map(|s| &**s).unwrap_or("");
    let mut unmatched: Vec<FolderRow> = Vec::with_capacity(rows.len());
    for (r, &i) in rows.iter().enumerate() {
        let id = dirs[i];
        let mut ex: Vec<(u16, u64)> = ext_rows[r].iter().map(|(&e, &b)| (e, b)).collect();
        ex.sort_unstable_by(|x, y| y.1.cmp(&x.1).then_with(|| ext_name(x.0).cmp(ext_name(y.0))));
        ex.truncate(lim.folder_exts);
        let within = t.parent(id).and_then(|p| context(t, p, a)).map(|s| anon.path(&s)).unwrap_or_default();
        unmatched.push(FolderRow {
            path: anon.path(&t.path(id)),
            bytes: ub[i],
            files: uf[i],
            modified: fmt::date(t.node(id).mtime),
            within,
            exts: ex.into_iter().map(|(e, bytes)| ExtBytes { ext: ext_name(e).to_string(), bytes }).collect(),
        });
    }
    unmatched.sort_by(|x, y| y.bytes.cmp(&x.bytes).then_with(|| x.path.cmp(&y.path)));
    inv.unmatched = unmatched;

    // 4. folder names that occur often in unexplained places
    let mut by_name: FxHashMap<u64, NameAcc> = FxHashMap::default();
    let mut buf: Vec<u8> = Vec::with_capacity(64);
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
            RuleRow { kind, group, rule, label, matches, bytes, largest: anon.path(&t.path(big.1)) }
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
            examples: r.top.iter().map(|&(_, id)| anon.path(&t.path(id))).collect(),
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
        ext: ext_name(e).to_string(),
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
        if !is_account_sid(name) {
            return None;
        }
        let l = name.to_ascii_uppercase();
        let i = self.sids.iter().position(|s| *s == l).unwrap_or_else(|| {
            self.sids.push(l);
            self.sids.len() - 1
        });
        Some(format!("<sid{}>", i + 1))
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
    /// others, unless a name learned already is there.
    fn learn_from(&mut self, s: &str, guess: bool) {
        let sep = |c: char| matches!(c, '\\' | '/');
        let mut start = 0;
        while let Some(len) = s[start..].find(sep) {
            let word = &s[start..start + len];
            let at = start + len;
            start = at + 1;
            if !(word.eq_ignore_ascii_case("users") || word.eq_ignore_ascii_case("home")) || !profiles_at(&s[..at - word.len()]) {
                continue;
            }
            let rest = s[at..].trim_start_matches(sep);
            let end = rest.find(|c: char| sep(c) || c.is_control() || matches!(c, '"' | '<' | '>' | '|' | '?' | '*' | ':' | ',' | ';')).unwrap_or(rest.len());
            let name = &rest[..end];
            let whole = end == rest.len() && s[..at - word.len()].find(char::is_whitespace).is_none();
            if name == name.trim() && (whole || rest[end..].starts_with(sep)) {
                self.learn(name);
            } else if guess && self.known_at(name, 0).is_none() {
                self.learn(name.split(|c: char| c.is_whitespace() || matches!(c, '\'' | ')')).next().unwrap_or("").trim_end_matches('.'));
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

    /// The account SID at the start of `s`, by its length.
    fn sid_len(s: &str) -> Option<usize> {
        s.get(..4).filter(|p| p.eq_ignore_ascii_case("S-1-"))?;
        let end = s[4..].find(|c: char| !(c.is_ascii_digit() || c == '-')).map_or(s.len(), |e| e + 4);
        // it may end before any `-`: the longest that is one
        std::iter::once(end).chain(s[..end].rmatch_indices('-').map(|m| m.0)).find(|&e| is_account_sid(&s[..e]))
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
            if let Some((n, p)) = Self::sid_len(&s[at..]).and_then(|n| Some((n, self.sid(&s[at..at + n])?))) {
                out.push_str(&p);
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
        |s: &str| s.chars().next_back().is_none_or(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | '[' | '=' | ':' | ',' | ';' | '<' | '>' | '|' | '\u{201c}'));
    if !before.ends_with(sep) {
        return false;
    }
    let b = before.trim_end_matches(sep);
    if starts(b) {
        // `/`, or `C:` with nothing but a boundary before it
        return true;
    }
    let Some((up, last)) = b.rsplit_once(sep) else { return false };
    if up.strip_suffix("mnt").and_then(|u| u.strip_suffix(sep)).is_some_and(starts) {
        return !last.is_empty();
    }
    // `\\host\share`, `\\?\UNC\host\share`; not `https://host/page`
    let Some((up, host)) = up.rsplit_once(sep) else { return false };
    let share = up.strip_suffix(sep).is_some_and(|u| starts(u) && !u.ends_with(':')) || up.to_ascii_uppercase().ends_with("\\\\?\\UNC");
    share && !host.is_empty() && !last.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::insights::{analyze, Env};
    use crate::tree::{TreeBuilder, TreeInfo};

    const MB: u64 = 1 << 20;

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
        let full = inventory(&t, t.root, &a, &all(), &mut Anon::new(false));
        let kb: u64 = full.kinds.iter().map(|k| k.bytes).sum();
        let eb: u64 = full.extensions.iter().map(|e| e.bytes).sum();
        let kf: u64 = full.kinds.iter().map(|k| k.files).sum();
        let ef: u64 = full.extensions.iter().map(|e| e.files).sum();
        assert_eq!((kb, eb), (full.bytes, full.bytes));
        assert_eq!((kf, ef), (full.files, full.files));
        assert_eq!(full.extensions.len(), full.extensions_total);
        assert!(full.files > 100_000 && full.dirs > 1000, "{} files, {} dirs", full.files, full.dirs);

        let inv = inventory(&t, t.root, &a, &Limits::default(), &mut Anon::new(false));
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
        let inv = inventory(&t, t.root, &a, &Limits::default(), &mut Anon::new(false));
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
        let disk = inventory(&t, vhdx, &a, &Limits::default(), &mut Anon::new(false));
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
        let inv = inventory(&t, t.root, &a, &Limits::default(), &mut Anon::new(false));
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
        let inside = inventory(&t, nm, &a, &Limits::default(), &mut Anon::new(false));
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
        let inv = inventory(&t, t.root, &a, &Limits::default(), &mut Anon::new(false));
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
        let inv = inventory(&t, t.root, &a, &Limits::default(), &mut Anon::new(false));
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
        let one = inventory(&t, t.root, &a, &Limits { names: 1, ..Default::default() }, &mut Anon::new(false));
        assert_eq!(one.names.len(), 1);
        assert!(!one.names[0].hint.is_empty());
    }

    #[test]
    fn a_folder_inventory_stays_inside() {
        let (t, a) = demo();
        let scope = t.resolve("Users\\sam\\code\\trace2sdk").unwrap();
        let inv = inventory(&t, scope, &a, &all(), &mut Anon::new(false));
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

        let inv = inventory(&t, t.root, &a, &Limits::default(), &mut an);
        let json = serde_json::to_string(&inv).unwrap();
        for leak in ["\\\\sam\\\\", "/sam/", "\"sam\"", "\\\\sam\""] {
            let at = json.find(leak).map(|i| &json[i.saturating_sub(200)..(i + 50).min(json.len())]);
            assert!(at.is_none(), "{leak} in the report: {at:?}");
        }
        assert!(json.contains("\\\\Users\\\\<user1>\\\\") && json.contains("\\\\home\\\\<user1>\\\\"));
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
}
