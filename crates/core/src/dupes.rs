//! Duplicate detection: size groups → sampled hash → full hash (within a
//! read budget). Works across grafted WSL disks so the same model weights
//! downloaded on Windows and inside Linux are found. Folders whose whole
//! contents match are found by names and sizes (`folder_groups`) and confirmed
//! by the hashes of every file inside (`confirm_folders`). `index` turns both
//! into sets in which no file is counted twice, `cards` into insights.

use crate::dupstats::{file_reason, is_file, weight, whole, Reason, Stats};
use crate::fmt;
use crate::insights::{hide_small, is_excluded, Analysis, Category, Clean, Cmd, DupCopy, Env, Insight, Item, Safety};
use crate::tree::{flags, Tree};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DupGroup {
    pub size: u64,
    pub nodes: Vec<u32>,
    /// Full-content hash verified (otherwise a sampled-hash match).
    pub verified: bool,
}

/// What the copies of a set are.
#[derive(Clone, Debug, PartialEq)]
pub enum SetKind {
    File,
    Folder,
    /// A Hugging Face or LM Studio repo ("Qwen/Qwen3-8B"): its copies are the
    /// repo folders (or a loose file), removed with the tool where it has one.
    Repo(String),
}

/// Copies of the same content.
#[derive(Clone, Debug)]
pub struct DupSet {
    pub kind: SetKind,
    /// `copies[..outside]` are not inside a copy of a duplicate folder; the
    /// rest are, and stay to that folder's set.
    pub copies: Vec<u32>,
    pub outside: usize,
    /// Logical size and files of one copy; a copy that no longer has them
    /// changed since. `files` is 0 for repos found through their files (not checked).
    pub size: u64,
    pub files: u32,
    /// Allocated bytes of the duplicated content in one copy (repos: of the matching files).
    pub each: u64,
    /// Repos found through their files: the bytes of the matching files in
    /// each copy (as `copies`), as one may hold fewer; empty when `each` is all.
    pub per: Vec<u64>,
    pub verified: bool,
}

impl DupSet {
    /// The copy is still there as it was found.
    pub fn unchanged(&self, t: &Tree, c: u32) -> bool {
        let nd = t.node(c);
        nd.flags & flags::DELETED == 0 && (self.files == 0 || (nd.size == self.size && nd.files == self.files))
    }
}

/// Duplicate sets of one tree, worked out on the dupes thread.
#[derive(Clone, Debug, Default)]
pub struct DupIndex {
    pub sets: Vec<DupSet>,
    /// copy node -> its set (the first one when a node is in two)
    pub of: FxHashMap<u32, u32>,
    /// How the search came to these sets.
    pub stats: Stats,
}

/// OS and app install locations: duplicates there are owned by installers.
pub(crate) fn skipped(t: &Tree) -> FxHashSet<u32> {
    let deny_win = ["windows", "program files", "program files (x86)", "$recycle.bin", "system volume information", "programdata", "recovery", "$winreagent"];
    let deny_linux = ["usr", "lib", "lib64", "bin", "sbin", "snap", "boot", "etc", "proc", "sys"];
    let mut skip: FxHashSet<u32> = FxHashSet::default();
    for &c in t.children(t.root) {
        if deny_win.contains(&t.name(c).to_ascii_lowercase().as_str()) {
            skip.insert(c);
        }
    }
    for g in &t.grafts {
        for &c in t.children(g.fs_root) {
            if deny_linux.contains(&t.name(c)) {
                skip.insert(c);
            }
        }
        if let Some(d) = t.resolve_from(g.fs_root, &["var", "lib", "docker"]) {
            skip.insert(d);
        }
    }
    skip
}

/// Groups of at least two files with the same logical size, largest waste first.
pub fn size_groups(t: &Tree, min: u64, max_files: usize) -> Vec<Vec<u32>> {
    size_groups_counted(t, min, max_files, &mut Stats::default())
}

/// `size_groups`, counting in `stats` what was left out.
pub fn size_groups_counted(t: &Tree, min: u64, max_files: usize, stats: &mut Stats) -> Vec<Vec<u32>> {
    let mut by: FxHashMap<u64, Vec<u32>> = FxHashMap::default();
    let skip = skipped(t);
    let mut stack = vec![t.root];
    let s = &mut stats.figures.files;
    (s.min_size, s.max_files) = (min, max_files as u64);
    while let Some(d) = stack.pop() {
        for &c in t.children(d) {
            let nd = t.node(c);
            if nd.flags & flags::DELETED != 0 {
                continue;
            }
            if skip.contains(&c) {
                let (n, bytes) = whole(nd);
                s.considered.add(n, bytes);
                s.left_out.add(Reason::SystemFolder, n, bytes);
                continue;
            }
            if nd.child_count > 0 {
                stack.push(c);
            }
            if !is_file(nd) {
                continue;
            }
            s.considered.add(1, weight(nd));
            match file_reason(nd, min) {
                Some(r) => s.left_out.add(r, 1, weight(nd)),
                None => by.entry(nd.size).or_default().push(c),
            }
        }
    }
    let mut groups: Vec<Vec<u32>> = Vec::new();
    for (size, g) in by {
        if g.len() >= 2 {
            groups.push(g);
        } else {
            s.left_out.add(Reason::NoMatch, 1, size);
        }
    }
    groups.sort_by_key(|g| Reverse(t.node(g[0]).size * (g.len() as u64 - 1)));
    let mut total = 0usize;
    groups.retain(|g| {
        total += g.len();
        let fits = total <= max_files;
        stats.file_group(t, g, fits);
        fits
    });
    groups
}

/// Content that keeps a folder from being compared: not local, not plain
/// (links, junctions, sparse), not readable, or counted elsewhere. WOF-compressed
/// files are reparse points too, but read like any other file.
fn not_plain(f: u32) -> bool {
    const BAD: u32 = flags::CLOUD
        | flags::VIRTUAL
        | flags::SYMLINK
        | flags::CONTAINER
        | flags::HARDLINK
        | flags::LINK_DUP
        | flags::LINKS_BELOW
        | flags::SPARSE
        | flags::OFFLINE
        | flags::ERROR
        | flags::MOUNT
        | flags::FREE
        | flags::ORPHANS
        | flags::SLACK
        | flags::META
        | flags::UNACCOUNTED;
    f & BAD != 0 || (f & flags::REPARSE != 0 && f & flags::WOF == 0)
}

/// Folders whose insides belong to a tool: packages, a git store, model
/// stores whose files a snapshot links to. They are not suggested on their own.
fn tool_store(name: &[u8]) -> bool {
    let is = |s: &str| name.eq_ignore_ascii_case(s.as_bytes());
    let starts = |s: &str| name.len() > s.len() && name[..s.len()].eq_ignore_ascii_case(s.as_bytes());
    is("node_modules")
        || is("site-packages")
        || is("dist-packages")
        || is(".git")
        || is("__pycache__")
        || is(".ollama")
        || is(".lmstudio")
        || is("lm-studio")
        || starts("models--")
        || starts("datasets--")
}

/// 128-bit hash of one entry: what it is (`tag`), its name and value(s).
fn h(buf: &mut Vec<u8>, tag: u8, name: &[u8], a: u128, b: u64) -> u128 {
    buf.clear();
    buf.push(tag);
    buf.extend_from_slice(&a.to_le_bytes());
    buf.extend_from_slice(&b.to_le_bytes());
    buf.extend_from_slice(name);
    xxhash_rust::xxh3::xxh3_128(buf)
}

/// A folder's signature from the sum of its entries' hashes (children are in
/// size order, the sum does not care) and how many there are.
fn seal(buf: &mut Vec<u8>, acc: u128, count: u32) -> u128 {
    h(buf, 2, &[], acc, count as u64)
}

struct Frame {
    dir: u32,
    next: usize,
    acc: u128,
    count: u32,
    /// holds something that cannot be compared
    bad: bool,
    /// strictly inside a tool's store
    inside_store: bool,
    /// logical bytes of the files directly in it
    bytes: u64,
}

impl Frame {
    fn new(dir: u32, bad: bool, inside_store: bool) -> Self {
        Frame { dir, next: 0, acc: 0, count: 0, bad, inside_store, bytes: 0 }
    }
}

/// Folders that look like copies of each other: the same names and sizes all
/// the way down, at least `min` bytes and two files, nothing that cannot be
/// compared inside (cloud placeholders, links, unreadable folders). No file is
/// read; `confirm_folders` checks the contents. Copies nested in copies are
/// kept (`index` reports the outermost). Largest waste first, as long as
/// their files fit in `max_files` (files already counted for an enclosing group are free).
pub fn folder_groups(t: &Tree, min: u64, max_files: usize) -> Vec<Vec<u32>> {
    folder_groups_counted(t, min, max_files, &mut Stats::default())
}

/// `folder_groups`, counting in `stats` what was left out.
pub fn folder_groups_counted(t: &Tree, min: u64, max_files: usize, stats: &mut Stats) -> Vec<Vec<u32>> {
    let skip = skipped(t);
    let mut buf: Vec<u8> = Vec::with_capacity(128);
    // (signature, size, files, folder, bytes of the files directly in it)
    let mut cands: Vec<(u128, u64, u32, u32, u64)> = Vec::new();
    let s = &mut stats.figures.folders;
    (s.min_size, s.max_files) = (min, max_files as u64);
    let mut stack = vec![Frame::new(t.root, false, false)];
    while let Some(top) = stack.len().checked_sub(1) {
        let dir = stack[top].dir;
        let kids = t.children(dir);
        if stack[top].next < kids.len() {
            let c = kids[stack[top].next];
            stack[top].next += 1;
            let nd = t.node(c);
            if nd.flags & flags::DELETED != 0 {
                continue;
            }
            if skip.contains(&c) {
                stack[top].bad = true;
                if nd.is_dir() {
                    s.considered.add(1, nd.size);
                    s.left_out.add(Reason::SystemFolder, 1, nd.size);
                }
                continue;
            }
            if nd.is_dir() || nd.child_count > 0 {
                // a WSL disk is no candidate, but the folders inside it are
                let inside_store = stack[top].inside_store || tool_store(t.name_bytes(dir));
                stack.push(Frame::new(c, not_plain(nd.flags), inside_store));
            } else {
                let f = &mut stack[top];
                f.bad |= not_plain(nd.flags);
                f.acc = f.acc.wrapping_add(h(&mut buf, 0, t.name_bytes(c), nd.size as u128, 0));
                f.count += 1;
                if is_file(nd) {
                    f.bytes = f.bytes.saturating_add(weight(nd));
                }
            }
            continue;
        }
        let Some(f) = stack.pop() else { break };
        let sig = seal(&mut buf, f.acc, f.count);
        let nd = t.node(f.dir);
        // (a volume or a WSL disk is no folder)
        if nd.is_dir() && nd.flags & (flags::FS_ROOT | flags::VIRTUAL | flags::CONTAINER) == 0 && f.dir != t.root {
            s.considered.add(1, f.bytes);
            let why = if f.bad {
                Some(Reason::NotComparable)
            } else if f.inside_store {
                Some(Reason::ToolStore)
            } else if nd.alloc < min {
                Some(Reason::TooSmall)
            } else if nd.files < 2 {
                Some(Reason::SingleFile)
            } else {
                None
            };
            match why {
                Some(r) => s.left_out.add(r, 1, f.bytes),
                None => cands.push((sig, nd.size, nd.files, f.dir, f.bytes)),
            }
        }
        if let Some(p) = stack.last_mut() {
            p.bad |= f.bad;
            p.acc = p.acc.wrapping_add(h(&mut buf, 1, t.name_bytes(f.dir), sig, 0));
            p.count += 1;
        }
    }
    cands.sort_unstable();
    let mut groups: Vec<&[(u128, u64, u32, u32, u64)]> = Vec::new();
    let mut i = 0;
    while i < cands.len() {
        let mut j = i + 1;
        while j < cands.len() && cands[j].0 == cands[i].0 && cands[j].1 == cands[i].1 && cands[j].2 == cands[i].2 {
            j += 1;
        }
        if j - i >= 2 {
            groups.push(&cands[i..j]);
        } else {
            s.left_out.add(Reason::NoMatch, 1, cands[i].4);
        }
        i = j;
    }
    groups.sort_by_key(|g| Reverse(t.node(g[0].3).alloc * (g.len() as u64 - 1)));
    let mut kept: FxHashSet<u32> = FxHashSet::default();
    let mut total = 0usize;
    groups.retain(|g| {
        let cost: usize = g.iter().map(|c| c.3).filter(|&m| !t.ancestors(m).any(|a| kept.contains(&a))).map(|m| t.node(m).files as usize).sum();
        let fits = total + cost <= max_files;
        g.iter().for_each(|c| stats.folder_member(c.3, c.4, fits));
        let s = &mut stats.figures.folders;
        if fits {
            s.groups += 1;
            total += cost;
            kept.extend(g.iter().map(|c| c.3));
        } else {
            s.groups_over_limit += 1;
        }
        fits
    });
    groups.into_iter().map(|g| g.iter().map(|c| c.3).collect()).collect()
}

/// The files below the folder candidates that are in none of the size
/// groups: they are read too, to compare the folders by content.
pub fn folder_files(t: &Tree, groups: &[Vec<u32>], folders: &[Vec<u32>]) -> Vec<u32> {
    let in_groups: FxHashSet<u32> = groups.iter().flatten().copied().collect();
    let mut out = Vec::new();
    let mut walked: FxHashSet<u32> = FxHashSet::default();
    for &m in folders.iter().flatten() {
        let mut stack = vec![m];
        while let Some(d) = stack.pop() {
            if !walked.insert(d) {
                continue;
            }
            for &c in t.children(d) {
                let nd = t.node(c);
                if nd.flags & flags::DELETED != 0 {
                    continue;
                }
                if nd.is_dir() || nd.child_count > 0 {
                    stack.push(c);
                } else if !in_groups.contains(&c) {
                    out.push(c);
                }
            }
        }
    }
    out
}

/// The content signature of folder `root` from each file's class (a content
/// id and whether it covers the whole file), and whether every class did.
/// `None` when a file has no class or something inside cannot be compared.
fn content_sig(
    t: &Tree,
    root: u32,
    class: &impl Fn(u32) -> Option<(u128, bool)>,
    members: &FxHashSet<u32>,
    memo: &mut FxHashMap<u32, Option<(u128, bool)>>,
    buf: &mut Vec<u8>,
) -> Option<(u128, bool)> {
    if let Some(&m) = memo.get(&root) {
        return m;
    }
    // (frame, all files read in full)
    let mut stack: Vec<(Frame, bool)> = vec![(Frame::new(root, false, false), true)];
    while let Some(top) = stack.len().checked_sub(1) {
        let dir = stack[top].0.dir;
        let kids = t.children(dir);
        if stack[top].0.next < kids.len() {
            let c = kids[stack[top].0.next];
            stack[top].0.next += 1;
            let nd = t.node(c);
            if nd.flags & flags::DELETED != 0 {
                continue;
            }
            if not_plain(nd.flags) {
                memo.insert(root, None);
                return None;
            }
            if nd.is_dir() || nd.child_count > 0 {
                match memo.get(&c) {
                    Some(&Some((sig, full))) => {
                        let (f, all) = &mut stack[top];
                        f.acc = f.acc.wrapping_add(h(buf, 1, t.name_bytes(c), sig, 0));
                        f.count += 1;
                        *all &= full;
                    }
                    Some(None) => {
                        memo.insert(root, None);
                        return None;
                    }
                    None => stack.push((Frame::new(c, false, false), true)),
                }
                continue;
            }
            let Some((id, full)) = class(c) else {
                memo.insert(root, None);
                return None;
            };
            let (f, all) = &mut stack[top];
            f.acc = f.acc.wrapping_add(h(buf, 0, t.name_bytes(c), id, nd.size));
            f.count += 1;
            *all &= full;
            continue;
        }
        let Some((f, all)) = stack.pop() else { break };
        let sig = seal(buf, f.acc, f.count);
        if members.contains(&f.dir) {
            memo.insert(f.dir, Some((sig, all)));
        }
        match stack.last_mut() {
            Some((p, pall)) => {
                p.acc = p.acc.wrapping_add(h(buf, 1, t.name_bytes(f.dir), sig, 0));
                p.count += 1;
                *pall &= all;
            }
            None => return Some((sig, all)),
        }
    }
    None
}

/// Splits candidate groups by content: `class(file)` gives a content id and
/// whether it covers the whole file (a full hash, or a sample that read all
/// of a small file). Members with a file without class drop out; groups of
/// two or more identical members remain, verified when every class was whole.
pub fn confirm_folders(t: &Tree, groups: &[Vec<u32>], class: impl Fn(u32) -> Option<(u128, bool)>) -> Vec<DupGroup> {
    let members: FxHashSet<u32> = groups.iter().flatten().copied().collect();
    let mut memo: FxHashMap<u32, Option<(u128, bool)>> = FxHashMap::default();
    let mut buf: Vec<u8> = Vec::with_capacity(128);
    let mut out = Vec::new();
    for g in groups {
        let mut by: Vec<(u128, u32, bool)> = Vec::new();
        for &m in g {
            if t.node(m).flags & flags::DELETED != 0 {
                continue;
            }
            if let Some((sig, full)) = content_sig(t, m, &class, &members, &mut memo, &mut buf) {
                by.push((sig, m, full));
            }
        }
        by.sort_unstable_by_key(|x| (x.0, x.1));
        for run in by.chunk_by(|a, b| a.0 == b.0) {
            if run.len() >= 2 {
                out.push(DupGroup { size: t.node(run[0].1).size, nodes: run.iter().map(|x| x.1).collect(), verified: run.iter().all(|x| x.2) });
            }
        }
    }
    out
}

/// Demo / fallback: folder candidates confirmed by names and sizes only.
pub fn folders_by_name(t: &Tree, groups: &[Vec<u32>]) -> Vec<DupGroup> {
    // each file's entry hashes its name and size already
    confirm_folders(t, groups, |_| Some((0, false)))
}

/// The folder a duplicate belongs to as a whole: a Hugging Face repo
/// (`models--org--name`) or an LM Studio repo. `None` for loose files.
struct Unit {
    node: u32,
    label: String,
}

fn unit_of(t: &Tree, n: u32) -> Option<Unit> {
    let mut cur = t.parent(n);
    let mut depth = 0;
    while let Some(c) = cur {
        if let Some(label) = hf_repo(t, c) {
            return Some(Unit { node: c, label });
        }
        let nm = t.name(c);
        if nm.eq_ignore_ascii_case(".lmstudio") || nm.eq_ignore_ascii_case("lm-studio") {
            let repo = t.parent(n)?;
            let publisher = t.parent(repo)?;
            return Some(Unit { node: repo, label: format!("{}/{}", t.name(publisher), t.name(repo)) });
        }
        depth += 1;
        if depth > 16 {
            break;
        }
        cur = t.parent(c);
    }
    None
}

/// "org/name" of a Hugging Face repo folder (`models--org--name`, `datasets--…`).
fn hf_repo(t: &Tree, n: u32) -> Option<String> {
    let nm = t.name(n);
    let rest = nm.strip_prefix("models--").or_else(|| nm.strip_prefix("datasets--"))?;
    t.is_dir(n).then(|| rest.replacen("--", "/", 1))
}

/// How a copy is removed: a Hugging Face repo folder with `hf cache rm` in
/// its own hub (HF_HUB_CACHE names it, as it need not be the default one),
/// anything else deleted.
pub fn clean_of(t: &Tree, node: u32) -> (Clean, Option<Cmd>) {
    let kind = if t.name(node).starts_with("datasets--") { "dataset" } else { "model" };
    let Some(id) = hf_repo(t, node).map(|r| format!("{kind}/{r}")).filter(|id| crate::insights::plain_token(id)) else {
        return (Clean::Delete, None);
    };
    let linux = t.graft_of(node).map(|g| g.distro.clone());
    let hub = t.parent(node).map(|h| if linux.is_some() { t.linux_path(h).unwrap_or_default() } else { t.path(h) }).unwrap_or_default();
    let text = match linux {
        Some(_) => "HF_HUB_CACHE={envpath} hf cache rm {id} -y",
        None => "$env:HF_HUB_CACHE = {envpath}; hf cache rm {id} -y; Remove-Item Env:HF_HUB_CACHE",
    };
    match crate::insights::fill_cmd(text, linux.is_some(), &[("envpath", &hub), ("id", &id)]) {
        Some(text) => {
            let shell = match linux {
                Some(d) => format!("wsl:{d}"),
                None => "powershell".into(),
            };
            (Clean::Command, Some(Cmd { text, shell, admin: false }))
        }
        None => (Clean::Delete, None),
    }
}

/// Duplicate sets from confirmed file and folder groups. A folder set lists
/// its outermost copies; copies nested inside those, and files inside them,
/// are listed after the outside copies of their own set (so hovers name every
/// place) but never counted again. Copies inside a Hugging Face or LM Studio
/// repo become one set per repo, since deleting single shards only makes the
/// tool download them again.
pub fn index(t: &Tree, files: &[DupGroup], folders: &[DupGroup]) -> DupIndex {
    let mut idx = DupIndex::default();
    let alive = |n: &u32| t.node(*n).flags & flags::DELETED == 0;
    let mut taken: FxHashSet<u32> = FxHashSet::default();
    let inside = |taken: &FxHashSet<u32>, n: u32| t.ancestors(n).any(|a| taken.contains(&a));
    for g in outer_first(t, folders) {
        let live: Vec<u32> = g.nodes.iter().copied().filter(alive).collect();
        let (out, inn): (Vec<u32>, Vec<u32>) = live.iter().partition(|&&n| !inside(&taken, n));
        if out.is_empty() || live.len() < 2 {
            continue;
        }
        let kind = match live.iter().map(|&n| hf_repo(t, n)).collect::<Option<Vec<String>>>() {
            Some(labels) => SetKind::Repo(labels[0].clone()),
            None => SetKind::Folder,
        };
        taken.extend(out.iter().copied());
        let nd = t.node(live[0]);
        let outside = out.len();
        idx.sets.push(DupSet { kind, copies: out.into_iter().chain(inn).collect(), outside, size: g.size, files: nd.files, each: nd.alloc, per: Vec::new(), verified: g.verified });
    }
    // one set per repo, whichever of its copies hold a file: (set, each copy, inside a
    // duplicate folder, bytes of its matching files)
    let mut repos: FxHashMap<String, (usize, Vec<(u32, bool, u64)>)> = FxHashMap::default();
    for g in files {
        let live: Vec<u32> = g.nodes.iter().copied().filter(alive).collect();
        let (out, inn): (Vec<u32>, Vec<u32>) = live.iter().partition(|&&n| !inside(&taken, n));
        if out.is_empty() || live.len() < 2 {
            continue;
        }
        let each = t.node(live[0]).alloc;
        let units: FxHashMap<u32, Unit> = live.iter().filter_map(|&n| unit_of(t, n).map(|u| (n, u))).collect();
        if let Some(label) = live.iter().find_map(|n| units.get(n)).map(|u| u.label.clone()) {
            let at = |n: u32| units.get(&n).map_or(n, |u| u.node);
            // a repo with this file both outside and inside a duplicate folder counts as outside
            let mut cs: Vec<(u32, bool)> = out.iter().map(|&n| (at(n), false)).chain(inn.iter().map(|&n| (at(n), true))).collect();
            cs.sort_unstable();
            cs.dedup_by_key(|c| c.0);
            if cs.len() < 2 {
                continue;
            }
            let (k, have) = repos.entry(label.clone()).or_insert_with(|| {
                idx.sets.push(DupSet { kind: SetKind::Repo(label), copies: Vec::new(), outside: 0, size: 0, files: 0, each: 0, per: Vec::new(), verified: true });
                (idx.sets.len() - 1, Vec::new())
            });
            idx.sets[*k].verified &= g.verified;
            for (c, inn) in cs {
                match have.iter_mut().find(|h| h.0 == c) {
                    Some(h) => {
                        h.1 &= inn;
                        h.2 += each;
                    }
                    None => have.push((c, inn, each)),
                }
            }
            continue;
        }
        let outside = out.len();
        idx.sets.push(DupSet { kind: SetKind::File, copies: out.into_iter().chain(inn).collect(), outside, size: g.size, files: 1, each, per: Vec::new(), verified: g.verified });
    }
    for (k, mut have) in repos.into_values() {
        // the copies outside duplicate folders first
        have.sort_by_key(|h| h.1);
        let s = &mut idx.sets[k];
        s.outside = have.iter().filter(|h| !h.1).count();
        s.copies = have.iter().map(|h| h.0).collect();
        s.per = have.iter().map(|h| h.2).collect();
        s.each = s.per.iter().copied().max().unwrap_or(0);
    }
    for (si, s) in idx.sets.iter().enumerate() {
        for &c in &s.copies {
            idx.of.entry(c).or_insert(si as u32);
        }
    }
    idx
}

/// Folder groups in the order `index` takes them, the outermost copies
/// first: the biggest first, as a copy nested in another is never bigger. As
/// big, the folders around it up to the outer copy hold nothing else (an
/// archive extracted with one folder inside); that group goes first.
fn outer_first<'a>(t: &Tree, folders: &'a [DupGroup]) -> Vec<&'a DupGroup> {
    let key = |g: &DupGroup| (g.size, t.node(g.nodes[0]).files);
    let mut order: Vec<&DupGroup> = folders.iter().filter(|g| !g.nodes.is_empty()).collect();
    order.sort_by_cached_key(|g| (Reverse(key(g)), g.nodes.iter().map(|&n| t.depth(n)).min()));
    let mut out = Vec::with_capacity(order.len());
    for run in order.chunk_by(|a, b| key(a) == key(b)) {
        // waits[i]: groups holding a member of group i; holds[j]: the groups group j holds
        let mut waits = vec![0usize; run.len()];
        let mut holds: Vec<Vec<usize>> = vec![Vec::new(); run.len()];
        if run.len() > 1 {
            let of: FxHashMap<u32, usize> = run.iter().enumerate().flat_map(|(i, g)| g.nodes.iter().map(move |&n| (n, i))).collect();
            for (i, g) in run.iter().enumerate() {
                let (size, files) = key(g);
                for &m in &g.nodes {
                    // up through the folders as big as the copy, holding nothing else
                    for a in t.ancestors(m).take_while(|&a| t.node(a).size == size && t.node(a).files == files) {
                        if let Some(&j) = of.get(&a).filter(|&&j| j != i) {
                            holds[j].push(i);
                            waits[i] += 1;
                        }
                    }
                }
            }
        }
        let mut done = vec![false; run.len()];
        for _ in 0..run.len() {
            // the first free to go, in size order (a member holds a copy of the other: no cycle)
            let Some(i) = (0..run.len()).find(|&i| !done[i] && waits[i] == 0).or_else(|| done.iter().position(|d| !d)) else { break };
            done[i] = true;
            out.push(run[i]);
            for &k in &holds[i] {
                waits[k] = waits[k].saturating_sub(1);
            }
        }
    }
    out
}

/// Below a Downloads or temp folder: the copy to lose first.
fn transient(t: &Tree, c: u32) -> bool {
    t.ancestors(c).any(|a| {
        let nm = t.name(a);
        nm.eq_ignore_ascii_case("downloads") || nm.eq_ignore_ascii_case("temp") || nm.eq_ignore_ascii_case("tmp")
    })
}

/// How the paths excluded from insights touch a copy: `Some(true)` when it is
/// one of them (the user excluded that duplicate), `Some(false)` when it is
/// inside one or (a folder) holds one: it stays, deleting it would go around
/// that path and free less than shown.
fn excluded(t: &Tree, c: u32, ex: &[String]) -> Option<bool> {
    let p = t.path(c).to_ascii_lowercase();
    if ex.iter().any(|e| e.trim_end_matches(['\\', '/']) == p) {
        return Some(true);
    }
    let held = is_excluded(&p, ex) || (t.is_dir(c) && ex.iter().any(|e| e.len() > p.len() && e.starts_with(&p) && matches!(e.as_bytes()[p.len()], b'\\' | b'/')));
    held.then_some(false)
}

/// Where each copy is, as short as it can be while telling the copies apart:
/// the end of its folder's path, one more folder at a time for those that
/// still look alike (at most 8, then the whole path), the distro first for
/// WSL copies when the set is on more than one side, and the name for a copy
/// named differently from the first.
pub fn places(t: &Tree, copies: &[u32], kind: &SetKind) -> Vec<String> {
    struct P {
        /// the parent folder and its ancestors up to the volume or distro root, innermost first
        up: Vec<u32>,
        full: String,
        sep: char,
        prefix: String,
        suffix: String,
    }
    let sides: FxHashSet<Option<&str>> = copies.iter().map(|&c| t.graft_of(c).map(|g| g.distro.as_str())).collect();
    let first = copies.first().map(|&c| t.name(c)).unwrap_or("");
    let ps: Vec<P> = copies
        .iter()
        .map(|&c| {
            let g = t.graft_of(c);
            let sep = if g.is_some() || t.info.linux { '/' } else { '\\' };
            let parent = t.parent(c).unwrap_or(c);
            let mut up = Vec::new();
            let mut cur = parent;
            while cur != t.root && t.node(cur).flags & flags::FS_ROOT == 0 {
                up.push(cur);
                match t.parent(cur) {
                    Some(p) => cur = p,
                    None => break,
                }
            }
            let full = match g {
                Some(_) => t.linux_path(parent).unwrap_or_default(),
                None => t.path(parent),
            };
            let prefix = match g {
                Some(g) if sides.len() > 1 => format!("{} ", g.distro),
                _ => String::new(),
            };
            let suffix = if !matches!(kind, SetKind::Repo(_)) && t.name(c) != first { t.name(c).to_string() } else { String::new() };
            P { up, full, sep, prefix, suffix }
        })
        .collect();
    let render = |p: &P, k: usize| -> String {
        let mut s = p.prefix.clone();
        if k > p.up.len() {
            s.push_str(&p.full);
        } else {
            for (i, &d) in p.up[..k].iter().rev().enumerate() {
                if i > 0 {
                    s.push(p.sep);
                }
                s.push_str(t.name(d));
            }
        }
        if !p.suffix.is_empty() {
            if !s.ends_with(p.sep) {
                s.push(p.sep);
            }
            s.push_str(&p.suffix);
        }
        s
    };
    let mut k = vec![1usize; ps.len()];
    loop {
        let out: Vec<String> = ps.iter().zip(&k).map(|(p, &k)| render(p, k)).collect();
        let mut seen: FxHashMap<String, usize> = FxHashMap::default();
        for s in &out {
            *seen.entry(s.to_lowercase()).or_default() += 1;
        }
        let mut grew = false;
        for (i, p) in ps.iter().enumerate() {
            if k[i] <= p.up.len() && seen[&out[i].to_lowercase()] > 1 {
                k[i] = if k[i] >= 8 { p.up.len() + 1 } else { k[i] + 1 };
                grew = true;
            }
        }
        if !grew {
            return out;
        }
    }
}

/// The item for one set, or `None` when it has nothing to offer: fewer than
/// two copies left as found, a copy excluded from insights, nothing freed.
fn set_item(t: &Tree, s: &DupSet, env: &Env) -> Option<Item> {
    let mut out: Vec<u32> = s.copies[..s.outside].iter().copied().filter(|&c| s.unchanged(t, c)).collect();
    let mut inn: Vec<u32> = s.copies[s.outside..].iter().copied().filter(|&c| s.unchanged(t, c)).collect();
    if out.is_empty() || out.len() + inn.len() < 2 {
        return None;
    }
    // a copy in or around an excluded path stays and the others are still offered; copies
    // inside duplicate folders stay anyway, so an excluded folder holding one changes nothing
    let mut held: FxHashSet<u32> = FxHashSet::default();
    if !env.excluded.is_empty() {
        for &c in &out {
            match excluded(t, c, &env.excluded) {
                Some(true) => return None,
                Some(false) => {
                    held.insert(c);
                }
                None => {}
            }
        }
    }
    let repo = matches!(s.kind, SetKind::Repo(_));
    let bytes_of = |c: u32| match s.copies.iter().position(|&x| x == c).and_then(|k| s.per.get(k)) {
        Some(&b) => b,
        None if repo => s.each,
        None => t.exclusive_alloc(c),
    };
    // copies that free nothing (hard linked elsewhere) come first and all stay, then one a
    // cloud provider syncs (deleting it there deletes it everywhere), one outside Downloads
    // and Temp, on Windows rather than inside WSL, the oldest
    let order = |c: &u32| {
        let nd = t.node(*c);
        (bytes_of(*c) != 0, nd.flags & flags::SYNCED == 0, transient(t, *c), nd.flags & flags::LINUX != 0, nd.mtime, t.path(*c).len())
    };
    out.sort_by_cached_key(order);
    inn.sort_by_cached_key(order);
    // a set with copies inside duplicate folders keeps those: the folders' set keeps one of
    // them. The first synced copy stays either way (a synced folder is never a duplicate
    // folder, so it is outside): deleting it would delete it in the cloud too
    let kept = if inn.is_empty() { 1 } else { 0 };
    let synced = out.iter().position(|&c| t.node(c).flags & flags::SYNCED != 0);
    let all: Vec<u32> = out.iter().chain(&inn).copied().collect();
    let places = places(t, &all, &s.kind);
    let copies: Vec<DupCopy> = all
        .iter()
        .zip(&places)
        .enumerate()
        .map(|(i, (&c, place))| {
            let bytes = bytes_of(c);
            let keep = i < kept || synced == Some(i) || i >= out.len() || bytes == 0 || held.contains(&c);
            DupCopy { node: c, place: place.clone(), keep, inside: i >= out.len(), bytes }
        })
        .collect();
    let bytes: u64 = copies.iter().filter(|c| !c.keep).map(|c| c.bytes).sum();
    if bytes == 0 {
        return None;
    }
    // the item stands for the copy to lose first (a click shows it, Exclude names it)
    let node = copies[..out.len()].iter().rev().find(|c| !c.keep)?.node;
    let (clean, cmd) = clean_of(t, node);
    let n = copies.len();
    let head = if s.verified { format!("{n} copies") } else { format!("{n} likely copies") };
    let label = match &s.kind {
        SetKind::Repo(l) => l.clone(),
        _ => t.name(all[0]).to_string(),
    };
    Some(Item {
        node,
        bytes,
        size: bytes,
        label,
        note: format!("{head} · {}", places.join(", ")),
        mtime: t.node(node).mtime,
        selected: false,
        clean,
        cmd,
        admin: false,
        shared: 0,
        mode_label: String::new(),
        alts: Vec::new(),
        keep: Vec::new(),
        copies,
        rule: String::new(),
    })
}

/// One duplicates card while it is filled.
#[derive(Default)]
struct Card {
    items: Vec<Item>,
    /// the items (by node) that are model repos
    repos: FxHashSet<u32>,
}

impl Card {
    /// Copies deleted by default.
    fn extra(&self) -> String {
        let n: usize = self.items.iter().map(|it| it.copies.iter().filter(|c| !c.keep).count()).sum();
        fmt::count_of(n as u64, "extra copy", "extra copies")
    }

    fn repos(&self) -> u64 {
        self.items.iter().filter(|it| self.repos.contains(&it.node)).count() as u64
    }

    /// `cross`: a set with copies on Windows and in WSL (said for files: the folders
    /// card's line is long already, and its repos are about that anyway).
    fn insight(mut self, id: &str, title: &str, summary: String, cross: bool, what: &str, how: String) -> Option<Insight> {
        if self.items.is_empty() {
            return None;
        }
        self.items.sort_by(|a, b| b.bytes.cmp(&a.bytes));
        let bytes: u64 = self.items.iter().map(|i| i.bytes).sum();
        Some(Insight {
            id: id.into(),
            title: title.into(),
            summary: if cross { format!("{summary} · Windows and WSL") } else { summary },
            what: what.into(),
            how,
            category: Category::Duplicates,
            safety: Safety::Review,
            bytes,
            items: self.items,
            cmd: None,
            cmds: Vec::new(),
            link: None,
            score: bytes as f64 * 0.5,
            // copies on both sides of the WSL boundary are the point: never split per distro
            distro: None,
        })
    }
}

/// Adds the duplicate cards (`cards`) to analysis `a`, the items the size
/// threshold left out to what it says it hid.
pub fn add_cards(t: &Tree, idx: &DupIndex, env: &Env, a: &mut Analysis) {
    let (cards, hidden) = cards_hiding(t, idx, env);
    a.insights.extend(cards);
    a.add_hidden(t, hidden);
}

/// The "Duplicate folders" and "Duplicate files" cards. Items below the
/// insight threshold are left out as on every card (`hide_small`; copies are
/// never split per side), and with them a card left empty.
pub fn cards(t: &Tree, idx: &DupIndex, env: &Env) -> Vec<Insight> {
    cards_hiding(t, idx, env).0
}

/// `cards`, and the items the threshold left out as (node, bytes).
fn cards_hiding(t: &Tree, idx: &DupIndex, env: &Env) -> (Vec<Insight>, Vec<(u32, u64)>) {
    let [mut folders, mut files] = [Card::default(), Card::default()];
    for s in &idx.sets {
        let Some(it) = set_item(t, s, env) else { continue };
        let of_folders = match s.kind {
            SetKind::Folder => true,
            SetKind::Repo(_) => it.copies.iter().all(|c| t.is_dir(c.node)),
            SetKind::File => false,
        };
        let c = if of_folders { &mut folders } else { &mut files };
        if matches!(s.kind, SetKind::Repo(_)) {
            c.repos.insert(it.node);
        }
        c.items.push(it);
    }
    let mut hidden = Vec::new();
    for c in [&mut folders, &mut files] {
        hidden.extend(hide_small(&mut c.items, env.min_bytes, |_| ()));
    }
    let cross = files.items.iter().any(|it| {
        let linux = it.copies.iter().filter(|c| t.node(c.node).flags & flags::LINUX != 0).count();
        linux > 0 && linux < it.copies.len()
    });
    let keeper = "Cleaning keeps one copy, preferring one synced by OneDrive or another cloud provider (deleting it would delete it in the cloud too), then one outside Downloads and Temp, then one on Windows rather than inside WSL, then the oldest. Clean selected lists every copy to pick which go.";
    let some = |n: u64, one: &str, many: &str| (n > 0).then(|| fmt::count_of(n, one, many));
    let repos = folders.repos();
    let plain = folders.items.len() as u64 - repos;
    let of_folders = [some(plain, "folder", "folders"), some(repos, "model repo", "model repos")].into_iter().flatten().collect::<Vec<_>>().join(" and ");
    let folders_summary = format!("{} of {of_folders}", folders.extra());
    let files_summary = format!("{} of {}", files.extra(), fmt::count_of(files.items.len() as u64, "file", "files"));
    let folders = folders.insight(
        "duplicate-folders",
        "Duplicate folders",
        folders_summary,
        false,
        "Folders whose whole contents are identical: the same files, names and content. Model repos stored on both Windows and WSL (Hugging Face, LM Studio) are listed here too.",
        format!("{keeper} For models used from both Windows and WSL, keep them on one side and point the other side's cache there (for example HF_HOME); reading Windows files from WSL through /mnt/c is slower than the Linux disk."),
    );
    let files = files.insight(
        "duplicates",
        "Duplicate files",
        files_summary,
        cross,
        "Files with identical content stored more than once. Files inside a folder of the Duplicate folders card are not listed again. Hard links are not counted: they already share their bytes. Likely copies have the same size and sampled content but were not read in full.",
        format!("{keeper} On the same NTFS volume, a hard link (`New-Item -ItemType HardLink`) keeps both paths with one copy of the bytes."),
    );
    (folders.into_iter().chain(files).collect(), hidden)
}

/// What a hover says about the copies of `node` or of the duplicate folder it
/// is in: a header and the other copies' paths (at most `max`, `more` counts the rest).
#[derive(Clone, Debug, PartialEq)]
pub struct CopyLines {
    pub header: String,
    pub paths: Vec<String>,
    pub more: usize,
}

/// The other copies of `node`, or of the duplicate folder holding it (with
/// the same path inside each copy). O(depth + copies).
pub fn copy_lines(t: &Tree, idx: &DupIndex, node: u32, max: usize) -> Option<CopyLines> {
    if node as usize >= t.nodes.len() || idx.of.is_empty() {
        return None;
    }
    let mut at = node;
    let mut steps = 0;
    let si = loop {
        if let Some(&s) = idx.of.get(&at) {
            break s;
        }
        steps += 1;
        if steps > 64 {
            return None;
        }
        at = t.parent(at)?;
    };
    let s = idx.sets.get(si as usize)?;
    if !s.unchanged(t, at) {
        return None;
    }
    let others: Vec<u32> = s.copies.iter().copied().filter(|&c| c != at && s.unchanged(t, c)).collect();
    if others.is_empty() {
        return None;
    }
    let places = fmt::count_of(others.len() as u64, "other place", "other places");
    let header = if at == node { format!("Also stored in {places}") } else { format!("In a duplicate folder, also stored in {places}") };
    let sep = if t.info.linux { "/" } else { "\\" };
    let rel = (at != node && s.kind == SetKind::Folder).then(|| t.rel_path(at, node).replace(['/', '\\'], sep));
    let paths = others
        .iter()
        .take(max)
        .map(|&c| match &rel {
            Some(r) => format!("{}{sep}{r}", t.path(c)),
            None => t.path(c),
        })
        .collect();
    Some(CopyLines { header, paths, more: others.len().saturating_sub(max) })
}

/// Demo / fallback: groups by identical name and size (no file access).
pub fn by_name_and_size(t: &Tree, groups: &[Vec<u32>]) -> Vec<DupGroup> {
    let mut out = Vec::new();
    for g in groups {
        let mut by: FxHashMap<&str, Vec<u32>> = FxHashMap::default();
        for &n in g {
            by.entry(t.name(n)).or_default().push(n);
        }
        for (_, v) in by {
            if v.len() >= 2 {
                out.push(DupGroup { size: t.node(v[0]).size, nodes: v, verified: false });
            }
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::tree::{TreeBuilder, TreeInfo, NONE};

    pub(crate) const MB: u64 = 1 << 20;

    /// (path, size, flags, mtime); HARDLINK entries are all links of one file.
    pub(crate) type F<'a> = (&'a str, u64, u32, u32);

    pub(crate) fn f(p: &str, size: u64) -> F<'_> {
        (p, size, 0, 0)
    }

    fn fill(b: &mut TreeBuilder, files: &[F]) {
        let mut dirs: FxHashMap<String, u32> = FxHashMap::default();
        for &(path, size, fl, mtime) in files {
            let comps: Vec<&str> = path.split(['\\', '/']).filter(|c| !c.is_empty()).collect();
            let mut cur = b.root;
            let mut at = String::new();
            for c in &comps[..comps.len() - 1] {
                at.push('/');
                at.push_str(c);
                let p = cur;
                cur = *dirs.entry(at.clone()).or_insert_with(|| b.push(p, c, flags::DIR, 0, 0, 0));
            }
            let n = b.push(cur, comps[comps.len() - 1], fl & !flags::HARDLINK, size, size.div_ceil(4096) * 4096, mtime);
            if fl & flags::HARDLINK != 0 {
                b.link_keys.push((n, 1));
            }
        }
    }

    pub(crate) fn win(files: &[F]) -> Tree {
        let mut b = TreeBuilder::new(true);
        b.root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        fill(&mut b, files);
        b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() })
    }

    /// `files` on C: and `linux` in a WSL distro "Ubuntu".
    pub(crate) fn with_wsl(files: &[F], linux: &[F]) -> Tree {
        let mut all = files.to_vec();
        all.push(("wsl\\ext4.vhdx", 8 << 30, 0, 0));
        let mut t = win(&all);
        let mut lb = TreeBuilder::new(false);
        lb.root = lb.push(NONE, "/", flags::DIR | flags::FS_ROOT, 0, 4096, 0);
        fill(&mut lb, linux);
        let inner = crate::wsl::wrap_for_graft(lb, &Default::default(), 8 << 30, "Ubuntu");
        let vhdx = t.resolve("wsl\\ext4.vhdx").unwrap();
        t.graft(vhdx, &inner, "Ubuntu");
        t
    }

    fn sorted(v: &[u32]) -> Vec<u32> {
        let mut v = v.to_vec();
        v.sort_unstable();
        v
    }

    fn env(min: u64) -> Env {
        Env { min_bytes: min, ..Default::default() }
    }

    fn card<'a>(cs: &'a [Insight], id: &str) -> Option<&'a Insight> {
        cs.iter().find(|c| c.id == id)
    }

    /// A == B, D like them but its z differs, C\x a loose copy of x.
    fn abcd() -> (Tree, DupIndex) {
        let t = win(&[
            f("A\\x", 64 * MB),
            f("A\\y", 1024),
            f("A\\sub\\z", 40 * MB),
            f("B\\x", 64 * MB),
            f("B\\y", 1024),
            f("B\\sub\\z", 40 * MB),
            f("D\\x", 64 * MB),
            f("D\\y", 1024),
            f("D\\sub\\z", 40 * MB),
            f("C\\x", 64 * MB),
        ]);
        let n = |p: &str| t.resolve(p).unwrap();
        let cands = folder_groups(&t, 32 * MB, 100_000);
        let top = cands.iter().find(|g| g.contains(&n("A"))).expect("A is a candidate");
        assert_eq!(sorted(top), sorted(&[n("A"), n("B"), n("D")]));
        let dz = n("D\\sub\\z");
        let dirs = confirm_folders(&t, &cands, |c| Some((if c == dz { 2 } else { 1 }, true)));
        assert_eq!(dirs.len(), 1, "{dirs:?}");
        assert_eq!(sorted(&dirs[0].nodes), sorted(&[n("A"), n("B")]));
        assert!(dirs[0].verified);
        let files = vec![
            DupGroup { size: 64 * MB, nodes: vec![n("A\\x"), n("B\\x"), n("C\\x"), n("D\\x")], verified: true },
            DupGroup { size: 40 * MB, nodes: vec![n("A\\sub\\z"), n("B\\sub\\z")], verified: true },
        ];
        let idx = index(&t, &files, &dirs);
        (t, idx)
    }

    #[test]
    fn identical_folders_are_one_set_and_their_files_are_not_repeated() {
        let (t, idx) = abcd();
        let n = |p: &str| t.resolve(p).unwrap();
        // the folders, then x outside them (C, D) with its copies inside them; z only inside: no set
        assert_eq!(idx.sets.len(), 2, "{:?}", idx.sets);
        let (dir, file) = (&idx.sets[0], &idx.sets[1]);
        assert_eq!((&dir.kind, dir.outside, sorted(&dir.copies)), (&SetKind::Folder, 2, sorted(&[n("A"), n("B")])));
        assert_eq!(
            (&file.kind, sorted(&file.copies[..file.outside]), sorted(&file.copies[file.outside..])),
            (&SetKind::File, sorted(&[n("C\\x"), n("D\\x")]), sorted(&[n("A\\x"), n("B\\x")]))
        );
        assert_eq!(idx.of.get(&n("A\\x")), Some(&1));
        let cs = cards(&t, &idx, &env(1));
        let folders = card(&cs, "duplicate-folders").expect("folders card");
        let files = card(&cs, "duplicates").expect("files card");
        assert_eq!(folders.items.len(), 1);
        let it = &files.items[0];
        assert_eq!(files.items.len(), 1);
        // with copies inside the duplicate folders, both outside copies go and the inside ones stay
        let keep: Vec<(u32, bool, bool)> = it.copies.iter().map(|c| (c.node, c.keep, c.inside)).collect();
        assert_eq!(keep.len(), 4);
        assert!(keep[..2].iter().all(|c| !c.1 && !c.2) && keep[2..].iter().all(|c| c.1 && c.2), "{keep:?}");
        assert!([n("C\\x"), n("D\\x")].contains(&it.node));
        assert_eq!(it.bytes, 2 * 64 * MB);
        assert_eq!(it.note, "4 copies · C, D, A, B");
        assert_eq!((folders.summary.as_str(), files.summary.as_str()), ("1 extra copy of 1 folder", "2 extra copies of 1 file"));
        // every byte counted once: one folder copy, two loose copies of x
        assert_eq!(folders.bytes + files.bytes, t.node(n("B")).alloc + 2 * 64 * MB);
    }

    #[test]
    fn only_the_outermost_copy_is_reported() {
        let ab = [f("A\\sub\\p", 40 * MB), f("A\\sub\\q", 1024), f("A\\r", 10 * MB), f("B\\sub\\p", 40 * MB), f("B\\sub\\q", 1024), f("B\\r", 10 * MB)];
        let t = win(&ab);
        let dirs = confirm_folders(&t, &folder_groups(&t, 32 * MB, 100_000), |_| Some((1, true)));
        assert_eq!(index(&t, &[], &dirs).sets.len(), 1, "A\\sub and B\\sub are part of A and B");
        // a third copy of sub elsewhere: a set of its own naming the two inside
        let mut more = ab.to_vec();
        more.extend([f("E\\sub\\p", 40 * MB), f("E\\sub\\q", 1024)]);
        let t = win(&more);
        let n = |p: &str| t.resolve(p).unwrap();
        let dirs = confirm_folders(&t, &folder_groups(&t, 32 * MB, 100_000), |_| Some((1, true)));
        let idx = index(&t, &[], &dirs);
        assert_eq!(idx.sets.len(), 2);
        assert_eq!(sorted(&idx.sets[0].copies), sorted(&[n("A"), n("B")]));
        let s = &idx.sets[1];
        assert_eq!((s.outside, s.copies[0], sorted(&s.copies[1..])), (1, n("E\\sub"), sorted(&[n("A\\sub"), n("B\\sub")])));
        let cs = cards(&t, &idx, &env(1));
        let items = &card(&cs, "duplicate-folders").unwrap().items;
        let e = items.iter().find(|it| it.node == n("E\\sub")).expect("E\\sub goes");
        assert_eq!(e.bytes, t.node(n("E\\sub")).alloc);
        assert!(e.copies[1..].iter().all(|c| c.keep && c.inside));
    }

    #[test]
    fn a_copy_as_big_as_the_folder_around_it_is_inside_that_folder_set() {
        // an archive extracted twice, one folder inside, and a third copy of that folder: the groups
        // of photos-export and photos are as big, and photos has the bigger waste
        let t = win(&[
            f("Users\\sam\\Downloads\\photos-export\\photos\\a.jpg", 40 * MB),
            f("Users\\sam\\Downloads\\photos-export\\photos\\b.jpg", 30 * MB),
            f("Users\\sam\\Desktop\\photos-export\\photos\\a.jpg", 40 * MB),
            f("Users\\sam\\Desktop\\photos-export\\photos\\b.jpg", 30 * MB),
            f("Users\\sam\\Pictures\\photos\\a.jpg", 40 * MB),
            f("Users\\sam\\Pictures\\photos\\b.jpg", 30 * MB),
            f("Users\\sam\\Pictures\\other.jpg", 3 * MB),
            f("Users\\sam\\Downloads\\setup.exe", 5 * MB),
            f("Users\\sam\\Desktop\\notes.txt", MB),
        ]);
        let n = |p: &str| t.resolve(&format!("Users\\sam\\{p}")).unwrap();
        let dirs = confirm_folders(&t, &folder_groups(&t, 32 * MB, 100_000), |_| Some((1, true)));
        assert_eq!(dirs.len(), 2);
        assert_eq!(dirs[0].nodes.len(), 3, "photos first by waste: the order index must not keep");
        let idx = index(&t, &[], &dirs);
        assert_eq!(idx.sets.len(), 2, "{:?}", idx.sets);
        let (outer, inner) = (&idx.sets[0], &idx.sets[1]);
        assert_eq!((outer.outside, sorted(&outer.copies)), (2, sorted(&[n("Downloads\\photos-export"), n("Desktop\\photos-export")])));
        assert_eq!((inner.outside, inner.copies[0]), (1, n("Pictures\\photos")));
        assert_eq!(sorted(&inner.copies[1..]), sorted(&[n("Downloads\\photos-export\\photos"), n("Desktop\\photos-export\\photos")]));
        // one copy of photos stays (in the photos-export kept), the other two go: 140 MB
        let cs = cards(&t, &idx, &env(1));
        let folders = card(&cs, "duplicate-folders").unwrap();
        assert_eq!(folders.bytes, 140 * MB);
        let gone: Vec<u32> = folders.items.iter().flat_map(|it| it.copies.iter().filter(|c| !c.keep).map(|c| c.node)).collect();
        assert_eq!(sorted(&gone), sorted(&[n("Downloads\\photos-export"), n("Pictures\\photos")]));
    }

    #[test]
    fn a_repo_is_one_item_also_when_a_hub_holds_part_of_it() {
        // s1 in two hubs, s2 in three (one download stopped half way)
        let t = with_wsl(
            &[f("hub\\models--a--b\\blobs\\s1", 40 * MB), f("hub\\models--a--b\\blobs\\s2", 50 * MB)],
            &[f("home/u/hub/models--a--b/blobs/s1", 40 * MB), f("home/u/hub/models--a--b/blobs/s2", 50 * MB), f("home/u/old/hub/models--a--b/blobs/s2", 50 * MB)],
        );
        let wsl = |p: &str| t.resolve(&format!("\\\\wsl.localhost\\Ubuntu\\home\\u\\{p}\\models--a--b")).unwrap();
        let idx = index(&t, &by_name_and_size(&t, &size_groups(&t, 32 * MB, 6000)), &[]);
        assert_eq!(idx.sets.len(), 1, "{:?}", idx.sets);
        let cs = cards(&t, &idx, &env(1));
        let items = &card(&cs, "duplicate-folders").unwrap().items;
        assert_eq!(items.len(), 1);
        let it = &items[0];
        // the Windows copy stays; the full one in WSL frees both files, the partial one its one
        assert_eq!(it.copies.iter().map(|c| (c.node, c.keep, c.bytes)).collect::<Vec<_>>()[0], (t.resolve("hub\\models--a--b").unwrap(), true, 90 * MB));
        let mut gone: Vec<(u32, u64)> = it.copies.iter().filter(|c| !c.keep).map(|c| (c.node, c.bytes)).collect();
        gone.sort_unstable();
        let mut want = vec![(wsl("hub"), 90 * MB), (wsl("old\\hub"), 50 * MB)];
        want.sort_unstable();
        assert_eq!((gone, it.bytes), (want, 140 * MB));
    }

    #[test]
    fn identical_subfolders_count_when_their_parents_differ() {
        let t = win(&[f("A\\sub\\p", 40 * MB), f("A\\sub\\q", 1024), f("A\\other", 8 * MB), f("B\\sub\\p", 40 * MB), f("B\\sub\\q", 1024), f("B\\other", 8 * MB)]);
        let n = |p: &str| t.resolve(p).unwrap();
        let cands = folder_groups(&t, 32 * MB, 100_000);
        assert_eq!(cands.len(), 2, "A, B and the folders inside them");
        let bo = n("B\\other");
        let dirs = confirm_folders(&t, &cands, |c| Some((if c == bo { 2 } else { 1 }, true)));
        let idx = index(&t, &[], &dirs);
        assert_eq!(idx.sets.len(), 1);
        assert_eq!((sorted(&idx.sets[0].copies), idx.sets[0].outside), (sorted(&[n("A\\sub"), n("B\\sub")]), 2));
    }

    #[test]
    fn folders_that_cannot_be_compared_never_qualify() {
        let t = win(&[
            // a file that could not be hashed
            f("N1\\a", 40 * MB),
            f("N1\\b", 1024),
            f("N2\\a", 40 * MB),
            f("N2\\b", 1024),
            // a cloud placeholder
            f("C1\\a", 40 * MB),
            ("C1\\c", 1024, flags::CLOUD, 0),
            f("C2\\a", 40 * MB),
            ("C2\\c", 1024, flags::CLOUD, 0),
            // a hard link, its other name elsewhere
            f("H1\\a", 40 * MB),
            ("H1\\h", 1024, flags::HARDLINK, 0),
            f("H2\\a", 40 * MB),
            f("H2\\h", 1024),
            ("Z\\h", 1024, flags::HARDLINK, 0),
            // a symlink
            f("S1\\a", 40 * MB),
            ("S1\\s", 0, flags::SYMLINK, 0),
            f("S2\\a", 40 * MB),
            ("S2\\s", 0, flags::SYMLINK, 0),
            // packages inside node_modules
            f("P\\node_modules\\pkg\\a", 40 * MB),
            f("P\\node_modules\\pkg\\b", 1024),
            f("Q\\node_modules\\pkg\\a", 40 * MB),
            f("Q\\node_modules\\pkg\\b", 1024),
        ]);
        let n = |p: &str| t.resolve(p).unwrap();
        let cands = folder_groups(&t, 32 * MB, 100_000);
        for p in ["C1", "C2", "H1", "H2", "S1", "S2", "P\\node_modules\\pkg", "Q\\node_modules\\pkg"] {
            assert!(cands.iter().all(|g| !g.contains(&n(p))), "{p} in {cands:?}");
        }
        assert!(cands.iter().any(|g| g.contains(&n("N1"))));
        let nb = n("N2\\b");
        let dirs = confirm_folders(&t, &cands, |c| (c != nb).then_some((1, true)));
        assert!(dirs.iter().all(|g| !g.nodes.contains(&n("N1")) && !g.nodes.contains(&n("N2"))), "{dirs:?}");
        // handed in directly, a placeholder inside still stops the check
        assert!(confirm_folders(&t, &[vec![n("C1"), n("C2")]], |_| Some((1, true))).is_empty());
    }

    #[test]
    fn model_stores_are_compared_by_repo_not_by_blobs() {
        // with symlinked snapshots the blobs folders match exactly; deleting one would break its cache
        let t = with_wsl(
            &[
                f("hub\\models--a--b\\blobs\\sha1", 40 * MB),
                f("hub\\models--a--b\\blobs\\sha2", 1024),
                ("hub\\models--a--b\\snapshots\\x\\model.safetensors", 0, flags::SYMLINK, 0),
            ],
            &[
                f("home/u/hub/models--a--b/blobs/sha1", 40 * MB),
                f("home/u/hub/models--a--b/blobs/sha2", 1024),
                ("home/u/hub/models--a--b/snapshots/x/model.safetensors", 0, flags::SYMLINK, 0),
            ],
        );
        let wsl = t.resolve("\\\\wsl.localhost\\Ubuntu\\home\\u\\hub\\models--a--b").unwrap();
        let cands = folder_groups(&t, 32 * MB, 100_000);
        assert!(cands.is_empty(), "{:?}", cands.iter().map(|g| t.path(g[0])).collect::<Vec<_>>());
        let files = by_name_and_size(&t, &size_groups(&t, 32 * MB, 6000));
        let idx = index(&t, &files, &[]);
        assert_eq!(idx.sets.len(), 1);
        assert_eq!(idx.sets[0].kind, SetKind::Repo("a/b".into()));
        let cs = cards(&t, &idx, &env(1));
        let it = &card(&cs, "duplicate-folders").expect("repos are folders").items[0];
        assert_eq!((it.label.as_str(), it.node, it.clean.clone()), ("a/b", wsl, Clean::Command));
        assert_eq!(it.cmd.as_ref().unwrap().text, "HF_HUB_CACHE=/home/u/hub hf cache rm model/a/b -y");
    }

    #[test]
    fn the_copy_kept_is_outside_downloads_then_windows_then_oldest() {
        let t = with_wsl(
            &[
                ("Users\\u\\Downloads\\a.iso", 100 * MB, 0, 10),
                ("Users\\u\\Docs\\a.iso", 100 * MB, 0, 50),
                ("Archive\\a.iso", 100 * MB, 0, 20),
                ("Users\\u\\Downloads\\b.bin", 50 * MB, 0, 1),
                ("x\\c.bin", 60 * MB, 0, 100),
            ],
            &[("home/u/b.bin", 50 * MB, 0, 5), ("home/u/c.bin", 60 * MB, 0, 1)],
        );
        let n = |p: &str| t.resolve(p).unwrap();
        let wsl = |p: &str| n(&format!("\\\\wsl.localhost\\Ubuntu\\home\\u\\{p}"));
        let idx = index(&t, &by_name_and_size(&t, &size_groups(&t, 32 * MB, 6000)), &[]);
        let cs = cards(&t, &idx, &env(1));
        let files = card(&cs, "duplicates").unwrap();
        let of = |name: &str| files.items.iter().find(|it| it.label == name).unwrap();
        let copies = |it: &Item| it.copies.iter().map(|c| (c.node, c.keep)).collect::<Vec<_>>();
        // the oldest outside Downloads
        let a = of("a.iso");
        assert_eq!(copies(a), vec![(n("Archive\\a.iso"), true), (n("Users\\u\\Docs\\a.iso"), false), (n("Users\\u\\Downloads\\a.iso"), false)]);
        // the item stands for the copy to lose first
        assert_eq!((a.node, a.bytes), (n("Users\\u\\Downloads\\a.iso"), 200 * MB));
        assert_eq!(a.note, "3 likely copies · Archive, Docs, Downloads");
        // WSL rather than Downloads; Windows rather than WSL, even when newer
        assert_eq!(copies(of("b.bin")), vec![(wsl("b.bin"), true), (n("Users\\u\\Downloads\\b.bin"), false)]);
        assert_eq!(of("b.bin").note, "2 likely copies · Ubuntu u, Downloads");
        assert_eq!(copies(of("c.bin")), vec![(n("x\\c.bin"), true), (wsl("c.bin"), false)]);
        assert_eq!(files.summary, "4 extra copies of 3 files · Windows and WSL");
    }

    #[test]
    fn copies_that_free_nothing_stay() {
        // A\x and B\x are hard linked elsewhere (Z): deleting them frees nothing
        let t = win(&[("A\\x", 64 * MB, flags::HARDLINK, 0), ("B\\x", 64 * MB, flags::HARDLINK, 0), ("Z\\x", 64 * MB, flags::HARDLINK, 0), f("C\\x", 64 * MB), f("D\\x", 64 * MB)]);
        let n = |p: &str| t.resolve(p).unwrap();
        let nodes = vec![n("A\\x"), n("B\\x"), n("C\\x"), n("D\\x")];
        assert!(nodes[..2].iter().all(|&c| t.exclusive_alloc(c) == 0));
        let idx = index(&t, &[DupGroup { size: 64 * MB, nodes, verified: true }], &[]);
        let cs = cards(&t, &idx, &env(1));
        let it = &card(&cs, "duplicates").unwrap().items[0];
        let keep = |p: &str| it.copies.iter().find(|c| c.node == n(p)).unwrap().keep;
        // both stay, and keep the content: the copies that free something go
        assert!(keep("A\\x") && keep("B\\x") && !keep("C\\x") && !keep("D\\x"));
        assert_eq!(it.bytes, 2 * 64 * MB);
        assert!([n("C\\x"), n("D\\x")].contains(&it.node));
    }

    #[test]
    fn copies_changed_since_drop_out() {
        let mut t = win(&[f("A\\x", 64 * MB), f("A\\y", 1024), f("B\\x", 64 * MB), f("B\\y", 1024)]);
        let idx = index(&t, &[], &folders_by_name(&t, &folder_groups(&t, 32 * MB, 100_000)));
        let ax = t.resolve("A\\x").unwrap();
        assert_eq!(card(&cards(&t, &idx, &env(1)), "duplicate-folders").map(|c| c.items.len()), Some(1));
        assert!(copy_lines(&t, &idx, ax, 4).is_some());
        let by = t.resolve("B\\y").unwrap();
        t.remove_subtree(by);
        assert!(cards(&t, &idx, &env(1)).is_empty());
        assert!(copy_lines(&t, &idx, ax, 4).is_none());
    }

    #[test]
    fn places_tell_copies_apart() {
        let t = win(&[
            f("a\\cache\\x", 40 * MB),
            f("b\\cache\\x", 40 * MB),
            f("Downloads\\u.iso", 40 * MB),
            f("Downloads\\u (1).iso", 40 * MB),
            f("x.bin", 40 * MB),
            f("D\\x.bin", 40 * MB),
            f("y.bin", 40 * MB),
        ]);
        let n = |p: &str| t.resolve(p).unwrap();
        let p = |v: &[&str], k: SetKind| places(&t, &v.iter().map(|x| n(x)).collect::<Vec<_>>(), &k);
        assert_eq!(p(&["a\\cache\\x", "b\\cache\\x"], SetKind::File), ["a\\cache", "b\\cache"]);
        assert_eq!(p(&["Downloads\\u.iso", "Downloads\\u (1).iso"], SetKind::File), ["Downloads", "Downloads\\u (1).iso"]);
        assert_eq!(p(&["x.bin", "D\\x.bin"], SetKind::File), ["C:\\", "D"]);
        assert_eq!(p(&["x.bin", "y.bin"], SetKind::File), ["C:\\", "C:\\y.bin"]);
        // across Windows and WSL, and copies deep inside duplicate folders (the demo)
        let (t, _) = crate::demo::build(42);
        let n = |p: &str| t.resolve(p).unwrap_or_else(|| panic!("{p}"));
        let home = "C:\\Users\\sam\\";
        let iso = "ubuntu-24.04.2-desktop-amd64.iso";
        let v = [n(&format!("{home}Documents\\ISOs\\{iso}")), n(&format!("{home}Downloads\\{iso}")), n(&format!("\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam\\isos\\{iso}"))];
        assert_eq!(places(&t, &v, &SetKind::File), ["ISOs", "Downloads", "Ubuntu-24.04 isos"]);
        let wav = "interviews\\interview-01.wav";
        let v = [n(&format!("{home}Downloads\\interview-01.wav")), n(&format!("{home}Documents\\Thesis 2023\\{wav}")), n(&format!("{home}Documents\\Backup\\Thesis 2023\\{wav}"))];
        assert_eq!(places(&t, &v, &SetKind::File), ["Downloads", "Documents\\Thesis 2023\\interviews", "Backup\\Thesis 2023\\interviews"]);
        let hub = "\\.cache\\huggingface\\hub\\models--Qwen--Qwen3-8B";
        let v = [n(&format!("C:\\Users\\sam{hub}")), n(&format!("\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam{hub}"))];
        assert_eq!(places(&t, &v, &SetKind::Repo("Qwen/Qwen3-8B".into())), ["hub", "Ubuntu-24.04 hub"]);
    }

    #[test]
    fn copy_lines_name_every_other_copy() {
        let (t, idx) = abcd();
        let n = |p: &str| t.resolve(p).unwrap();
        // a loose copy: every other one, inside the duplicate folders too
        let c = copy_lines(&t, &idx, n("C\\x"), 4).unwrap();
        assert_eq!(c.header, "Also stored in 3 other places");
        assert_eq!(sorted(&c.paths.iter().map(|p| n(p)).collect::<Vec<_>>()), sorted(&[n("A\\x"), n("B\\x"), n("D\\x")]));
        // a copy inside a duplicate folder names the loose ones too
        let c = copy_lines(&t, &idx, n("B\\x"), 4).unwrap();
        assert_eq!(c.paths.len(), 3);
        assert!(c.paths.contains(&"C:\\C\\x".to_string()) && c.paths.contains(&"C:\\A\\x".to_string()));
        // anything else in a duplicate folder: the same path in the other copy
        let c = copy_lines(&t, &idx, n("A\\sub\\z"), 4).unwrap();
        assert_eq!((c.header.as_str(), c.paths.as_slice(), c.more), ("In a duplicate folder, also stored in 1 other place", ["C:\\B\\sub\\z".to_string()].as_slice(), 0));
        assert_eq!(copy_lines(&t, &idx, n("B"), 4).unwrap().paths, ["C:\\A"]);
        // capped
        let c = copy_lines(&t, &idx, n("C\\x"), 1).unwrap();
        assert_eq!((c.paths.len(), c.more), (1, 2));
        // not a duplicate
        assert!(copy_lines(&t, &idx, n("D\\y"), 4).is_none());
        assert!(copy_lines(&t, &idx, t.root, 4).is_none());
    }

    fn demo() -> (Tree, Env, DupIndex) {
        let (t, e) = crate::demo::build(42);
        let files = by_name_and_size(&t, &size_groups(&t, 32 << 20, 6000));
        let dirs = folders_by_name(&t, &folder_groups(&t, 32 << 20, 100_000));
        let idx = index(&t, &files, &dirs);
        (t, e, idx)
    }

    #[test]
    fn model_copies_are_removed_from_their_own_hub() {
        let (t, e, idx) = demo();
        let cs = cards(&t, &idx, &e);
        let it = card(&cs, "duplicate-folders").unwrap().items.iter().find(|i| i.label == "Qwen/Qwen3-8B").expect("model copy");
        assert_eq!(it.copies.len(), 2);
        assert!(t.graft_of(it.node).is_some(), "the Windows copy is kept");
        let c = it.cmd.as_ref().unwrap();
        assert_eq!((c.text.as_str(), c.shell.as_str()), ("HF_HUB_CACHE=/home/sam/.cache/huggingface/hub hf cache rm model/Qwen/Qwen3-8B -y", "wsl:Ubuntu-24.04"));
        let (clean, cmd) = clean_of(&t, it.copies[0].node);
        assert_eq!(clean, Clean::Command);
        assert_eq!(cmd.unwrap().text, "$env:HF_HUB_CACHE = 'C:\\Users\\sam\\.cache\\huggingface\\hub'; hf cache rm model/Qwen/Qwen3-8B -y; Remove-Item Env:HF_HUB_CACHE");
        assert_eq!(clean_of(&t, t.resolve("C:\\Users\\sam\\Downloads").unwrap()).0, Clean::Delete);
    }

    #[test]
    fn demo_lists_folders_and_files_without_repeats() {
        let (t, e, idx) = demo();
        let n = |p: &str| t.resolve(p).unwrap_or_else(|| panic!("{p}"));
        let docs = "C:\\Users\\sam\\Documents";
        let (thesis, backup) = (n(&format!("{docs}\\Thesis 2023")), n(&format!("{docs}\\Backup\\Thesis 2023")));
        let qwen = "\\.cache\\huggingface\\hub\\models--Qwen--Qwen3-8B";
        let (qw, ql) = (n(&format!("C:\\Users\\sam{qwen}")), n(&format!("\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam{qwen}")));
        // exactly these folder sets: nothing else in the demo looks alike by accident
        let mut dirs: Vec<Vec<u32>> = idx.sets.iter().filter(|s| s.kind != SetKind::File && s.copies.iter().all(|&c| t.is_dir(c))).map(|s| sorted(&s.copies)).collect();
        dirs.sort();
        let mut want = vec![sorted(&[thesis, backup]), sorted(&[qw, ql])];
        want.sort();
        assert_eq!(dirs, want);
        let cs = cards(&t, &idx, &e);
        let folders = card(&cs, "duplicate-folders").unwrap();
        let th = folders.items.iter().find(|i| i.label == "Thesis 2023").expect("thesis");
        assert_eq!((th.node, th.note.as_str()), (backup, "2 likely copies · Documents, Backup"));
        assert_eq!(folders.items.len(), 2);
        let files = card(&cs, "duplicates").unwrap();
        let iso = files.items.iter().find(|i| i.label == "ubuntu-24.04.2-desktop-amd64.iso").expect("iso");
        assert_eq!(iso.copies.iter().map(|c| c.keep).collect::<Vec<_>>(), [true, false, false]);
        assert_eq!(iso.copies[0].node, n(&format!("{docs}\\ISOs\\ubuntu-24.04.2-desktop-amd64.iso")));
        // the recording: the OneDrive copy is synced and stays besides the two inside the thesis copies
        let wav = files.items.iter().find(|i| i.label == "interview-01.wav").expect("recording");
        assert_eq!((wav.node, wav.bytes, wav.copies.len()), (n("C:\\Users\\sam\\Downloads\\interview-01.wav"), 182 * MB, 4));
        assert_eq!(wav.copies[0].node, n("C:\\Users\\sam\\OneDrive\\Recordings\\interview-01.wav"));
        assert_eq!(wav.copies.iter().map(|c| (c.keep, c.inside)).collect::<Vec<_>>(), [(true, false), (false, false), (true, true), (true, true)]);
        // nothing inside a thesis copy is an item of its own
        for c in &cs {
            for it in &c.items {
                assert!(it.node == thesis || it.node == backup || !(t.is_ancestor(thesis, it.node) || t.is_ancestor(backup, it.node)), "{}", it.label);
            }
        }
    }

    #[test]
    fn cards_respect_the_size_threshold() {
        let t = win(&[f("a\\big.iso", 200 * MB), f("b\\big.iso", 200 * MB), f("a\\small.bin", 40 * MB), f("b\\small.bin", 40 * MB), f("c\\cache.tmp", 10 * MB)]);
        let idx = index(&t, &by_name_and_size(&t, &size_groups(&t, 32 * MB, 6000)), &[]);
        assert_eq!(card(&cards(&t, &idx, &env(1)), "duplicates").unwrap().items.len(), 2);
        // the smaller item goes, the bigger one in the same card stays
        let cs = cards(&t, &idx, &env(64 * MB));
        let files = card(&cs, "duplicates").unwrap();
        assert_eq!((files.items.len(), files.items[0].label.as_str(), files.bytes), (1, "big.iso", 200 * MB));
        assert!(cards(&t, &idx, &env(1 << 30)).is_empty());
        // what was left out is counted with the analysis' own
        let at = |p: &str| t.resolve_from(t.root, &[p]).unwrap();
        let mut a = Analysis::default();
        a.add_hidden(&t, [(at("c"), 10 * MB)]);
        add_cards(&t, &idx, &env(64 * MB), &mut a);
        assert_eq!((a.insights.len(), a.hidden), (1, (2, 50 * MB)));
        // a small copy inside folders other cards left out is in their size already
        let mut a = Analysis::default();
        a.add_hidden(&t, [(at("a"), 240 * MB), (at("b"), 240 * MB)]);
        add_cards(&t, &idx, &env(64 * MB), &mut a);
        assert_eq!(a.hidden, (2, 480 * MB));
    }

    #[test]
    fn excluding_a_copy_leaves_its_set_out() {
        let (t, mut e, idx) = demo();
        let labels = |e: &Env| {
            let mut v: Vec<String> = cards(&t, &idx, e).iter().flat_map(|c| c.items.iter().map(|i| i.label.clone())).collect();
            v.sort();
            v
        };
        let all = labels(&e);
        for l in ["Thesis 2023", "Qwen/Qwen3-8B", "ubuntu-24.04.2-desktop-amd64.iso", "interview-01.wav"] {
            assert!(all.iter().any(|x| x == l), "{l} in {all:?}");
        }
        let without = |gone: &[&str]| all.iter().filter(|l| !gone.contains(&l.as_str())).cloned().collect::<Vec<_>>();
        let iso = "ubuntu-24.04.2-desktop-amd64.iso";
        let of = |e: &Env, label: &str| cards(&t, &idx, e).into_iter().flat_map(|c| c.items).find(|i| i.label == label);
        let kept = |it: &Item| it.copies.iter().filter(|c| c.keep).map(|c| t.path(c.node)).collect::<Vec<_>>();
        // one copy, by its own path (what Exclude on the row stores): the set
        e.excluded = vec![format!("c:\\users\\sam\\downloads\\{iso}")];
        assert_eq!(labels(&e), without(&[iso]));
        // a folder holding a copy, inside WSL too: that copy stays, the others are still offered
        e.excluded = vec!["\\\\wsl.localhost\\ubuntu-24.04\\home\\sam".into()];
        assert_eq!(labels(&e), without(&["Qwen/Qwen3-8B"]), "the Qwen copy on Windows is the one kept");
        let it = of(&e, iso).unwrap();
        assert_eq!(kept(&it), [format!("C:\\Users\\sam\\Documents\\ISOs\\{iso}"), format!("\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam\\isos\\{iso}")]);
        assert_eq!(t.path(it.node), format!("C:\\Users\\sam\\Downloads\\{iso}"));
        // the folder of the copy kept anyway: nothing changes
        let before = of(&Env { excluded: Vec::new(), ..e.clone() }, iso).unwrap();
        e.excluded = vec!["c:\\users\\sam\\documents\\isos".into()];
        assert_eq!(of(&e, iso).unwrap().bytes, before.bytes);
        // a folder copy with an excluded path inside stays (deleting it would go around that path)
        e.excluded = vec!["c:\\users\\sam\\documents\\backup\\thesis 2023\\figures".into()];
        assert_eq!(labels(&e), without(&["Thesis 2023"]));
        // a folder holding a duplicate folder copy and copies of a file inside it: the file's
        // copy outside is still offered, those inside stay anyway
        e.excluded = vec!["c:\\users\\sam\\documents\\backup".into()];
        assert_eq!(labels(&e), without(&["Thesis 2023"]));
        assert_eq!(of(&e, "interview-01.wav").unwrap().bytes, 182 * MB);
    }

    #[test]
    fn the_synced_copy_is_kept_and_small_copies_follow_the_threshold() {
        let mut b = TreeBuilder::new(true);
        let r = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        let me = b.push(r, "Users", flags::DIR, 0, 0, 0);
        let me = b.push(me, "me", flags::DIR, 0, 0, 0);
        let synced = flags::REPARSE | flags::SYNCED;
        let od = b.push(me, "OneDrive", flags::DIR | synced, 0, 0, 0);
        let dl = b.push(me, "Docs", flags::DIR, 0, 0, 0);
        // the OneDrive copy is the newer one, yet the one kept
        b.push(dl, "a.iso", 0, 100 * MB, 100 * MB, 10);
        b.push(od, "a.iso", synced, 100 * MB, 100 * MB, 20);
        b.push(dl, "b.zip", 0, 80 * MB, 80 * MB, 10);
        b.push(od, "b.zip", synced, 80 * MB, 80 * MB, 20);
        let old = b.push(od, "old", flags::DIR | synced, 0, 0, 0);
        b.push(old, "b.zip", synced, 80 * MB, 80 * MB, 30);
        b.push(dl, "x.bin", 0, 40 * MB, 40 * MB, 10);
        b.push(od, "x.bin", 0, 40 * MB, 40 * MB, 20);
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let n = |p: &str| t.resolve(p).unwrap();
        let groups: Vec<DupGroup> = ["a.iso", "b.zip", "x.bin"]
            .iter()
            .map(|nm| {
                let nodes: Vec<u32> = (0..t.nodes.len() as u32).filter(|&i| t.name(i) == *nm).collect();
                DupGroup { size: t.node(nodes[0]).size, nodes, verified: true }
            })
            .collect();
        let idx = index(&t, &groups, &[]);
        let kept = |it: &Item| it.copies.iter().filter(|c| c.keep).map(|c| t.rel_path(t.root, c.node)).collect::<Vec<_>>();
        let cs = cards(&t, &idx, &env(64 * MB));
        let files = card(&cs, "duplicates").unwrap();
        // the 40 MB set alone is under the threshold
        let mut labels: Vec<&str> = files.items.iter().map(|i| i.label.as_str()).collect();
        labels.sort();
        assert_eq!(labels, ["a.iso", "b.zip"]);
        assert_eq!((files.bytes, files.summary.as_str()), (260 * MB, "3 extra copies of 2 files"));
        for it in &files.items {
            assert_eq!(kept(it), [format!("Users\\me\\OneDrive\\{}", it.label)]);
        }
        // a second synced copy is not kept for being synced: one copy stays
        let bz = files.items.iter().find(|i| i.label == "b.zip").unwrap();
        assert!(bz.copies.iter().any(|c| c.node == n("Users\\me\\OneDrive\\old\\b.zip") && !c.keep));
        let cs = cards(&t, &idx, &env(MB));
        let files = card(&cs, "duplicates").unwrap();
        assert_eq!((files.items.len(), files.bytes, files.summary.as_str()), (3, 300 * MB, "4 extra copies of 3 files"));
        // without a synced copy, the oldest
        let x = files.items.iter().find(|i| i.label == "x.bin").unwrap();
        assert_eq!(kept(x), ["Users\\me\\Docs\\x.bin"]);
        // small ones that together reach the threshold stay
        let small = win(&[f("a\\p.bin", 40 * MB), f("b\\p.bin", 40 * MB), f("a\\q.bin", 40 * MB), f("b\\q.bin", 40 * MB)]);
        let sidx = index(&small, &by_name_and_size(&small, &size_groups(&small, 32 * MB, 6000)), &[]);
        assert_eq!(card(&cards(&small, &sidx, &env(64 * MB)), "duplicates").map(|c| c.items.len()), Some(2));
        assert!(cards(&t, &idx, &env(400 * MB)).is_empty());
        // copies inside duplicate folders do not take its place: the folders' set keeps one of
        // those and the synced copy stays too; with no other copy outside, nothing is offered
        let t = win(&[
            ("OneDrive\\t.wav", 100 * MB, synced, 20),
            ("OneDrive\\v.wav", 90 * MB, synced, 20),
            ("Docs\\t.wav", 100 * MB, 0, 10),
            ("Docs\\Thesis\\t.wav", 100 * MB, 0, 10),
            ("Docs\\Thesis\\v.wav", 90 * MB, 0, 10),
            ("Docs\\Backup\\Thesis\\t.wav", 100 * MB, 0, 10),
            ("Docs\\Backup\\Thesis\\v.wav", 90 * MB, 0, 10),
        ]);
        let idx = index(&t, &by_name_and_size(&t, &size_groups(&t, 32 * MB, 6000)), &folders_by_name(&t, &folder_groups(&t, 32 * MB, 100_000)));
        let cs = cards(&t, &idx, &env(64 * MB));
        assert_eq!(card(&cs, "duplicate-folders").map(|c| c.items.len()), Some(1));
        let files = card(&cs, "duplicates").unwrap();
        assert_eq!(files.items.len(), 1, "v.wav has no copy to offer");
        let tw = &files.items[0];
        assert_eq!((tw.label.as_str(), t.rel_path(t.root, tw.node).as_str(), tw.bytes), ("t.wav", "Docs\\t.wav", 100 * MB));
        let kept: Vec<(String, bool)> = tw.copies.iter().filter(|c| c.keep).map(|c| (t.rel_path(t.root, c.node), c.inside)).collect();
        assert_eq!(kept, [("OneDrive\\t.wav".into(), false), ("Docs\\Thesis\\t.wav".into(), true), ("Docs\\Backup\\Thesis\\t.wav".into(), true)]);
    }
}
