//! Compact in-memory filesystem tree.
//!
//! Nodes are 48-byte records in one vector, children are stored in CSR form
//! (one shared `children` array, each directory owns a slice sorted by
//! allocated size descending). Names live in one UTF-8 arena.

use crate::kind::{self, Kind};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::BinaryHeap;

pub const NONE: u32 = u32::MAX;

pub mod flags {
    pub const DIR: u32 = 1 << 0;
    pub const HIDDEN: u32 = 1 << 1;
    pub const SYSTEM: u32 = 1 << 2;
    pub const COMPRESSED: u32 = 1 << 3;
    pub const SPARSE: u32 = 1 << 4;
    pub const REPARSE: u32 = 1 << 5;
    /// Online-only file (cloud sync or HSM): its data is not, or not all, on this disk.
    pub const CLOUD: u32 = 1 << 6;
    pub const HARDLINK: u32 = 1 << 7;
    /// Secondary hard link: displayed, but its bytes are counted at the primary link.
    pub const LINK_DUP: u32 = 1 << 8;
    pub const SYMLINK: u32 = 1 << 9;
    pub const DELETED: u32 = 1 << 10;
    /// Synthetic node (free space, slack, metadata, unaccounted).
    pub const VIRTUAL: u32 = 1 << 11;
    /// A virtual disk whose interior filesystem has been grafted as children.
    pub const CONTAINER: u32 = 1 << 12;
    /// Node belongs to a Linux filesystem (grafted WSL disk or Linux scan).
    pub const LINUX: u32 = 1 << 13;
    /// Root of a filesystem ("/" of a grafted disk, or the volume root).
    pub const FS_ROOT: u32 = 1 << 14;
    /// Directory could not be read.
    pub const ERROR: u32 = 1 << 15;
    /// Free-space pseudo node; excluded from parent totals.
    pub const FREE: u32 = 1 << 16;
    /// Mount point of another filesystem; not descended.
    pub const MOUNT: u32 = 1 << 17;
    pub const ENCRYPTED: u32 = 1 << 18;
    /// FILE_ATTRIBUTE_OFFLINE; any app can set it, so on its own it is not CLOUD.
    pub const OFFLINE: u32 = 1 << 19;
    pub const IN_USE: u32 = 1 << 20;
    pub const ORPHANS: u32 = 1 << 21;
    /// Unused space inside a virtual disk file (reclaimable by compacting).
    pub const SLACK: u32 = 1 << 22;
    /// Filesystem metadata / reserved blocks pseudo node.
    pub const META: u32 = 1 << 23;
    pub const UNACCOUNTED: u32 = 1 << 24;
    /// Windows Overlay Filter compression (CompactOS / compact /exe).
    pub const WOF: u32 = 1 << 25;
    pub const PINNED: u32 = 1 << 26;
    pub const READONLY: u32 = 1 << 27;
    /// Directory whose subtree contains hard-linked files (freed-if-deleted
    /// needs a walk); without it the directory's own total is exact.
    pub const LINKS_BELOW: u32 = 1 << 28;
    /// Synced by a cloud provider (its reparse tag says so), whether its data is here or not:
    /// deleting it deletes it in the cloud too.
    pub const SYNCED: u32 = 1 << 29;

    /// Nodes that do not contribute bytes to their parent.
    pub const NO_TOTALS: u32 = LINK_DUP | FREE | DELETED;
}

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct Node {
    /// Logical bytes (directories: subtree total).
    pub size: u64,
    /// Allocated bytes on disk (directories: subtree total).
    pub alloc: u64,
    pub parent: u32,
    pub first_child: u32,
    pub child_count: u32,
    pub name_off: u32,
    /// Files in subtree (1 for files).
    pub files: u32,
    /// Minutes since Unix epoch; directories hold the newest file below them.
    pub mtime: u32,
    pub flags: u32,
    pub name_len: u16,
    pub ext: u16,
}

const _: () = assert!(std::mem::size_of::<Node>() == 48);

impl Node {
    #[inline]
    pub fn is_dir(&self) -> bool {
        self.flags & flags::DIR != 0
    }
    #[inline]
    pub fn has(&self, f: u32) -> bool {
        self.flags & f != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ScanMethod {
    #[default]
    Mft,
    Walk,
    WslHelper,
    Snapshot,
    /// Read out of a virtual disk image (see `image::scan`): nothing in it is a file on this PC.
    Image,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TreeInfo {
    /// Short label ("C:", "Ubuntu").
    pub label: String,
    /// Root path as the OS shows it ("C:\", "/").
    pub root_path: String,
    pub fs: String,
    pub method: ScanMethod,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub scan_ms: u64,
    pub records: u64,
    pub bytes_read: u64,
    pub errors: u64,
    pub serial: u64,
    pub scanned_at: i64,
    pub linux: bool,
    /// What an image scan read: "VHDX, dynamic, GPT".
    #[serde(default)]
    pub source: String,
    /// What went wrong and how long it took, for the diagnostics.
    #[serde(default)]
    pub diag: crate::diag::ScanDiag,
    /// What the scan of a drive counted against what the system reports as used, as of the scan.
    #[serde(default)]
    pub check: Option<crate::sizecheck::SizeCheck>,
}

/// A Linux filesystem grafted into a host tree under a virtual-disk container.
#[derive(Clone, Debug, Default)]
pub struct Graft {
    pub container: u32,
    pub fs_root: u32,
    pub distro: String,
    pub first_node: u32,
    pub prev_children: (u32, u32),
    /// Array lengths (nodes, children, names) before and right after grafting;
    /// the graft can be truncated away only while nothing was appended since.
    pub prev_lens: Option<((usize, usize, usize), (usize, usize, usize))>,
    pub fs_used: u64,
    pub fs_total: u64,
    pub files: u64,
}

/// What a rescan changed at one place (see `Tree::splice`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spliced {
    /// Allocated bytes of the place before and after (0 once it is gone).
    pub before: u64,
    pub after: u64,
    pub gone: bool,
    /// Folders below it the rescan could not read: they keep what the tree had.
    pub unread: u32,
    /// Bytes the place let go of that stay on disk through hard links elsewhere.
    pub linked: u64,
}

/// Attributes a node carries itself; a walked folder's root reports none.
const ATTRS: u32 = flags::HIDDEN
    | flags::SYSTEM
    | flags::READONLY
    | flags::COMPRESSED
    | flags::ENCRYPTED
    | flags::SPARSE
    | flags::REPARSE
    | flags::SYMLINK
    | flags::CLOUD
    | flags::OFFLINE
    | flags::PINNED
    | flags::WOF;

/// How a file is stored: compaction, compression and dehydration change one of these.
const STORAGE: u32 = flags::WOF | flags::COMPRESSED | flags::SPARSE | flags::CLOUD | flags::OFFLINE | flags::PINNED;

/// What a node adds to its folder's totals (size, alloc, files), as `aggregate` adds it.
fn counted(nd: &Node) -> (u64, u64, u32) {
    if nd.flags & (flags::DELETED | flags::IN_USE) != flags::IN_USE || nd.flags & (flags::FREE | flags::LINK_DUP) == flags::FREE {
        (0, 0, 0)
    } else if nd.flags & flags::LINK_DUP != 0 {
        (0, 0, nd.files)
    } else {
        (nd.size, nd.alloc, nd.files)
    }
}

/// `v` moved by a signed difference, kept within its range.
fn shift<T: TryFrom<i128> + Into<i128> + Copy>(v: T, d: i128) -> T {
    T::try_from((v.into() + d).max(0)).unwrap_or(v)
}

#[derive(Default, Clone)]
pub struct Tree {
    pub nodes: Vec<Node>,
    pub children: Vec<u32>,
    pub names: Vec<u8>,
    pub exts: Vec<Box<str>>,
    pub ext_kind: Vec<Kind>,
    pub root: u32,
    /// Hard link ring: node -> next node of the same file.
    pub links: FxHashMap<u32, u32>,
    pub grafts: Vec<Graft>,
    pub info: TreeInfo,
}

/// Raw nodes plus names, produced by scanners before finalization.
#[derive(Default)]
pub struct TreeBuilder {
    pub nodes: Vec<Node>,
    pub names: Vec<u8>,
    /// (node, file identity) for files that may be hard linked.
    pub link_keys: Vec<(u32, u64)>,
    pub root: u32,
    /// Windows trees: use '\' separators and case-insensitive heuristics.
    pub windows: bool,
}

pub struct SyncPtr<T>(pub *mut T);
unsafe impl<T> Send for SyncPtr<T> {}
unsafe impl<T> Sync for SyncPtr<T> {}
impl<T> Clone for SyncPtr<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for SyncPtr<T> {}
impl<T> SyncPtr<T> {
    #[inline]
    pub fn get(self) -> *mut T {
        self.0
    }
}

pub fn filetime_to_minutes(ft: u64) -> u32 {
    // FILETIME: 100ns ticks since 1601-01-01.
    const EPOCH_DIFF_SECS: u64 = 11_644_473_600;
    let secs = ft / 10_000_000;
    if secs <= EPOCH_DIFF_SECS {
        return 0;
    }
    ((secs - EPOCH_DIFF_SECS) / 60).min(u32::MAX as u64) as u32
}

pub fn unix_to_minutes(secs: i64) -> u32 {
    if secs <= 0 {
        0
    } else {
        ((secs as u64) / 60).min(u32::MAX as u64) as u32
    }
}

/// Age bucket for files without a modification time.
pub const AGE_UNKNOWN: u8 = 6;

/// Age bucket of a modification time (minutes): 0 past week, 1 past month,
/// 2 past 3 months, 3 past year, 4 one to two years, 5 older.
pub fn age_bucket(mtime: u32, now: u32) -> u8 {
    if mtime == 0 {
        return AGE_UNKNOWN;
    }
    match now.saturating_sub(mtime) / 1440 {
        0..=7 => 0,
        8..=30 => 1,
        31..=90 => 2,
        91..=365 => 3,
        366..=730 => 4,
        _ => 5,
    }
}

/// One disjoint piece of a subtree (see `Tree::breakdown`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub node: u32,
    pub bytes: u64,
    /// A folder's own allocation (index blocks), not its contents.
    pub own: bool,
}

impl TreeBuilder {
    pub fn new(windows: bool) -> Self {
        TreeBuilder { windows, ..Default::default() }
    }

    pub fn push_name(&mut self, name: &str) -> (u32, u16) {
        let off = self.names.len() as u32;
        let bytes = name.as_bytes();
        let len = bytes.len().min(u16::MAX as usize);
        self.names.extend_from_slice(&bytes[..len]);
        (off, len as u16)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push(&mut self, parent: u32, name: &str, fl: u32, size: u64, alloc: u64, mtime: u32) -> u32 {
        let (name_off, name_len) = self.push_name(name);
        let id = self.nodes.len() as u32;
        self.nodes.push(Node {
            size,
            alloc,
            parent,
            first_child: 0,
            child_count: 0,
            name_off,
            files: if fl & flags::DIR != 0 { 0 } else { 1 },
            mtime,
            flags: fl | flags::IN_USE,
            name_len,
            ext: 0,
        });
        id
    }

    /// The node at `rel` below `from` (names from the top down), found before
    /// `finalize` builds the children lists, in one pass over the nodes. Names
    /// compare without case in a Windows tree.
    pub fn find_path(&self, from: u32, rel: &[&str]) -> Option<u32> {
        let name = |id: u32| {
            let n = &self.nodes[id as usize];
            &self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize]
        };
        let eq = |a: &[u8], b: &str| if self.windows { a.eq_ignore_ascii_case(b.as_bytes()) } else { a == b.as_bytes() };
        let (leaf, up) = rel.split_last()?;
        (0..self.nodes.len() as u32).find(|&id| {
            if id == from || !eq(name(id), leaf) {
                return false;
            }
            let mut cur = self.nodes[id as usize].parent;
            for seg in up.iter().rev() {
                if cur as usize >= self.nodes.len() || cur == from || !eq(name(cur), seg) {
                    return false;
                }
                cur = self.nodes[cur as usize].parent;
            }
            cur == from
        })
    }

    /// Adds the nodes of `sub` below `parent`, its root named `name` (a rescan
    /// puts several scans under one root). Returns the new id of `sub`'s root.
    pub fn adopt(&mut self, parent: u32, sub: TreeBuilder, name: &str) -> u32 {
        let TreeBuilder { nodes, names, link_keys, root, .. } = sub;
        if root as usize >= nodes.len() {
            return NONE;
        }
        let base = self.nodes.len() as u32;
        let nbase = self.names.len() as u32;
        self.names.extend_from_slice(&names);
        self.nodes.extend(nodes.into_iter().map(|mut nd| {
            nd.parent = if nd.parent == NONE { NONE } else { nd.parent + base };
            nd.name_off += nbase;
            nd
        }));
        let r = base + root;
        let (off, len) = self.push_name(name);
        let rn = &mut self.nodes[r as usize];
        rn.parent = parent;
        rn.name_off = off;
        rn.name_len = len;
        self.link_keys.extend(link_keys.into_iter().map(|(n, k)| (n + base, k)));
        r
    }

    /// Builds CSR children, resolves hard links, aggregates sizes and sorts.
    pub fn finalize(self, info: TreeInfo) -> Tree {
        let TreeBuilder { mut nodes, names, link_keys, root, windows } = self;
        let n = nodes.len();
        let timing = std::env::var_os("STRATA_TIMING").is_some();
        let t0 = std::time::Instant::now();
        let lap = |what: &str| {
            if timing {
                eprintln!("  finalize {what}: {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0);
            }
        };

        // Files start with files=1; directories accumulate.
        // (Scanners may have set this already; normalize.)
        nodes.par_iter_mut().for_each(|nd| {
            nd.files = if nd.flags & (flags::DIR | flags::VIRTUAL) != 0 { 0 } else { 1 };
            nd.child_count = 0;
        });

        // 1. CSR children: sort (parent, child) pairs.
        let mut keys: Vec<u64> = nodes
            .par_iter()
            .enumerate()
            .filter_map(|(i, nd)| {
                let p = nd.parent;
                (i as u32 != root && nd.flags & flags::IN_USE != 0 && (p as usize) < n).then_some(((p as u64) << 32) | i as u64)
            })
            .collect();
        keys.par_sort_unstable();
        let children: Vec<u32> = keys.par_iter().map(|&k| k as u32).collect();
        let mut i = 0usize;
        while i < keys.len() {
            let p = (keys[i] >> 32) as usize;
            let mut j = i + 1;
            while j < keys.len() && (keys[j] >> 32) as usize == p {
                j += 1;
            }
            nodes[p].first_child = i as u32;
            nodes[p].child_count = (j - i) as u32;
            i = j;
        }
        drop(keys);

        let mut tree = Tree { nodes, children, names, exts: vec!["".into()], ext_kind: vec![Kind::Other], root, links: FxHashMap::default(), grafts: Vec::new(), info };

        lap("csr");
        // 2. Hard links.
        tree.resolve_links(link_keys, windows);
        lap("links");

        // 3. Extensions.
        tree.assign_exts();
        lap("exts");

        // 4. Depth-first numbering: subtree walks become mostly sequential
        //    memory access, unused MFT slots disappear.
        tree.renumber();
        lap("renumber");

        // 5. Aggregate.
        tree.aggregate();
        lap("aggregate");

        // 6. Sort children by allocated size.
        tree.sort_all_children();
        lap("sort");
        tree
    }
}

impl Tree {
    #[inline]
    pub fn node(&self, id: u32) -> &Node {
        &self.nodes[id as usize]
    }

    #[inline]
    pub fn name(&self, id: u32) -> &str {
        let n = &self.nodes[id as usize];
        let b = &self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize];
        // Names are always stored as UTF-8.
        std::str::from_utf8(b).unwrap_or("?")
    }

    #[inline]
    pub fn name_bytes(&self, id: u32) -> &[u8] {
        let n = &self.nodes[id as usize];
        &self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize]
    }

    #[inline]
    pub fn children(&self, id: u32) -> &[u32] {
        let n = &self.nodes[id as usize];
        &self.children[n.first_child as usize..(n.first_child + n.child_count) as usize]
    }

    #[inline]
    pub fn is_dir(&self, id: u32) -> bool {
        self.nodes[id as usize].flags & flags::DIR != 0
    }

    #[inline]
    pub fn kind(&self, id: u32) -> Kind {
        let n = &self.nodes[id as usize];
        if n.flags & flags::DIR != 0 {
            return Kind::Other;
        }
        if n.flags & flags::SYSTEM != 0 {
            if let Some(k) = kind::kind_of_special_name(self.name(id)) {
                return k;
            }
        }
        if n.ext == 0 && n.flags & flags::VIRTUAL == 0 {
            if let Some(k) = self.blob_kind(id) {
                return k;
            }
        }
        self.ext_kind.get(n.ext as usize).copied().unwrap_or(Kind::Other)
    }

    /// Model stores keep weights as hash-named blobs without an extension:
    /// `.ollama/models/blobs/sha256-…` and `huggingface/hub/models--org--name/blobs/<hash>`.
    fn blob_kind(&self, id: u32) -> Option<Kind> {
        let p = self.parent(id)?;
        if !self.name_bytes(p).eq_ignore_ascii_case(b"blobs") {
            return None;
        }
        let g = self.parent(p)?;
        let gn = self.name_bytes(g);
        if gn.starts_with(b"models--") {
            return Some(Kind::Model);
        }
        if gn.starts_with(b"datasets--") {
            return Some(Kind::Data);
        }
        if gn.eq_ignore_ascii_case(b"models")
            && self.parent(g).is_some_and(|o| self.name_bytes(o).eq_ignore_ascii_case(b".ollama") || self.name_bytes(o).eq_ignore_ascii_case(b"ollama"))
        {
            return Some(Kind::Model);
        }
        None
    }

    pub fn ext_str(&self, id: u32) -> &str {
        &self.exts[self.nodes[id as usize].ext as usize]
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn parent(&self, id: u32) -> Option<u32> {
        let p = self.nodes[id as usize].parent;
        if id == self.root || p == NONE {
            None
        } else {
            Some(p)
        }
    }

    pub fn ancestors(&self, id: u32) -> Ancestors<'_> {
        Ancestors { tree: self, cur: self.parent(id) }
    }

    pub fn depth(&self, id: u32) -> usize {
        self.ancestors(id).count()
    }

    pub fn is_ancestor(&self, anc: u32, mut id: u32) -> bool {
        loop {
            if id == anc {
                return true;
            }
            match self.parent(id) {
                Some(p) => id = p,
                None => return false,
            }
        }
    }

    /// The graft (Linux filesystem) containing `id`, if any.
    pub fn graft_of(&self, id: u32) -> Option<&Graft> {
        if self.info.linux || self.nodes[id as usize].flags & flags::LINUX == 0 {
            return None;
        }
        self.grafts.iter().filter(|g| g.first_node <= id).max_by_key(|g| g.first_node)
    }

    /// Path components from the root (exclusive) to `id` (inclusive).
    fn components(&self, id: u32, stop_at: u32) -> Vec<u32> {
        let mut v = Vec::with_capacity(16);
        let mut cur = id;
        while cur != stop_at && cur != self.root {
            v.push(cur);
            match self.parent(cur) {
                Some(p) => cur = p,
                None => break,
            }
        }
        v.reverse();
        v
    }

    /// Full path as the host OS would show it. Nodes inside a grafted Linux
    /// disk get a `\\wsl.localhost\<distro>\...` path on Windows trees.
    pub fn path(&self, id: u32) -> String {
        // pseudo nodes next to a grafted filesystem ("Unused space…")
        if self.nodes[id as usize].flags & flags::VIRTUAL != 0 {
            if let Some(p) = self.parent(id) {
                if self.nodes[p as usize].flags & flags::CONTAINER != 0 {
                    return format!("{} \u{203a} {}", self.path(p), self.name(id));
                }
            }
        }
        if let Some(g) = self.graft_of(id) {
            let lp = self.linux_path(id).unwrap_or_default();
            if self.info.linux {
                return lp;
            }
            return format!("\\\\wsl.localhost\\{}{}", g.distro, lp.replace('/', "\\"));
        }
        if self.info.linux {
            let lp = self.linux_path(id).unwrap_or_else(|| "/".into());
            // a folder scan ("/mnt/backup") keeps its place: "/mnt/backup/home/x", not "/home/x"
            let rp = self.info.root_path.trim_end_matches('/');
            return if rp.is_empty() {
                lp
            } else if id == self.root {
                self.info.root_path.clone()
            } else {
                format!("{rp}{lp}")
            };
        }
        let mut s = self.info.root_path.clone();
        if id == self.root {
            return s;
        }
        // drive roots end in a backslash ("C:\\"), folder roots do not ("C:\\Data")
        if !s.is_empty() && !s.ends_with(['\\', '/']) {
            s.push('\\');
        }
        let comps = self.components(id, self.root);
        for (i, c) in comps.iter().enumerate() {
            if i > 0 {
                s.push('\\');
            }
            s.push_str(self.name(*c));
        }
        s
    }

    /// POSIX path inside a Linux filesystem (graft or native Linux tree).
    pub fn linux_path(&self, id: u32) -> Option<String> {
        let stop = if let Some(g) = self.graft_of(id) {
            g.fs_root
        } else if self.info.linux {
            self.root
        } else {
            return None;
        };
        if id == stop {
            return Some("/".into());
        }
        let mut s = String::new();
        for c in self.components(id, stop) {
            if self.nodes[c as usize].flags & (flags::VIRTUAL) != 0 {
                return Some(format!("[{}]", self.name(c)));
            }
            s.push('/');
            s.push_str(self.name(c));
        }
        Some(s)
    }

    /// Path of `id` relative to `anc`, for display. Windows parts are joined with `\\`,
    /// parts inside a grafted Linux filesystem with `/`.
    pub fn rel_path(&self, anc: u32, id: u32) -> String {
        let mut s = String::new();
        let mut prev_linux = false;
        for (i, &c) in self.components(id, anc).iter().enumerate() {
            let nd = &self.nodes[c as usize];
            if nd.flags & flags::FS_ROOT != 0 {
                if i > 0 {
                    s.push_str(" \u{203a} ");
                }
                s.push('/');
                prev_linux = true;
                continue;
            }
            let linux = nd.flags & flags::LINUX != 0 || self.info.linux;
            if i > 0 && !s.ends_with('/') {
                s.push(if prev_linux && linux { '/' } else { '\\' });
            }
            s.push_str(self.name(c));
            prev_linux = linux;
        }
        s
    }

    pub fn find_child_ci(&self, dir: u32, name: &str) -> Option<u32> {
        let nb = name.as_bytes();
        self.children(dir).iter().copied().find(|&c| {
            let cb = self.name_bytes(c);
            cb.len() == nb.len() && cb.eq_ignore_ascii_case(nb) && self.nodes[c as usize].flags & flags::DELETED == 0
        })
    }

    pub fn find_child_exact(&self, dir: u32, name: &str) -> Option<u32> {
        self.children(dir).iter().copied().find(|&c| self.name_bytes(c) == name.as_bytes() && self.nodes[c as usize].flags & flags::DELETED == 0)
    }

    /// Resolves a path like `C:\Users\x` or `Users\x` relative to the root
    /// (case-insensitive), or `\\wsl.localhost\<distro>\…` inside a grafted
    /// distro (exact case first, as Linux names are case-sensitive).
    pub fn resolve(&self, path: &str) -> Option<u32> {
        self.resolve_walk(path, false)
    }

    /// Like `resolve`, but stops at the deepest folder that still exists.
    pub fn resolve_nearest(&self, path: &str) -> u32 {
        self.resolve_walk(path, true).unwrap_or(self.root)
    }

    fn resolve_walk(&self, path: &str, nearest: bool) -> Option<u32> {
        let prefix_of = |p: &str| path.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p));
        // the tree's own root first ("C:\\Data" must not match "C:\\Database"),
        // so folder scans of \\wsl.localhost\… resolve like any other folder
        let rp = self.info.root_path.trim_end_matches(['\\', '/']);
        let own = !rp.is_empty() && prefix_of(rp) && path[rp.len()..].chars().next().is_none_or(|c| c == '\\' || c == '/');
        for pre in ["\\\\wsl.localhost\\", "\\\\wsl$\\", "//wsl.localhost/", "//wsl$/"] {
            if own {
                break;
            }
            if !prefix_of(pre) {
                continue;
            }
            let rest = &path[pre.len()..];
            let (distro, inner) = rest.split_once(['\\', '/']).unwrap_or((rest, ""));
            let g = self.grafts.iter().find(|g| g.distro.eq_ignore_ascii_case(distro))?;
            let mut cur = g.fs_root;
            for comp in inner.split(['\\', '/']).filter(|c| !c.is_empty()) {
                match self.find_child_exact(cur, comp).or_else(|| self.find_child_ci(cur, comp)) {
                    Some(c) => cur = c,
                    None if nearest => return Some(cur),
                    None => return None,
                }
            }
            return Some(cur);
        }
        let mut rest = path;
        if own {
            rest = &path[rp.len()..];
        } else if !rp.is_empty() && (path.contains(':') || path.starts_with("\\\\") || path.starts_with('/')) {
            // an absolute path somewhere else
            return None;
        }
        let mut cur = self.root;
        for comp in rest.split(['\\', '/']).filter(|c| !c.is_empty()) {
            match self.find_child_exact(cur, comp).or_else(|| self.find_child_ci(cur, comp)) {
                Some(c) => cur = c,
                None if nearest => return Some(cur),
                None => return None,
            }
        }
        Some(cur)
    }

    /// Resolve components starting from a given node.
    pub fn resolve_from(&self, mut cur: u32, comps: &[&str]) -> Option<u32> {
        for comp in comps {
            cur = self.find_child_ci(cur, comp)?;
        }
        Some(cur)
    }

    fn assign_exts(&mut self) {
        // Compute extension keys in parallel, intern sequentially per chunk, merge.
        const CH: usize = 1 << 16;
        let names = &self.names;
        let nodes = &self.nodes;
        let locals: Vec<(Vec<(u32, u16)>, Vec<Box<str>>)> = nodes
            .par_chunks(CH)
            .enumerate()
            .map(|(ci, chunk)| {
                let mut map: FxHashMap<[u8; 16], u16> = FxHashMap::default();
                let mut list: Vec<Box<str>> = Vec::new();
                let mut out = Vec::new();
                for (j, nd) in chunk.iter().enumerate() {
                    if nd.flags & (flags::DIR | flags::VIRTUAL) != 0 || nd.flags & flags::IN_USE == 0 {
                        continue;
                    }
                    let nm = &names[nd.name_off as usize..nd.name_off as usize + nd.name_len as usize];
                    if let Some((a, b)) = kind::ext_range(nm) {
                        let mut key = [0u8; 16];
                        for (k, &ch) in nm[a..b].iter().enumerate() {
                            key[k] = ch.to_ascii_lowercase();
                        }
                        let lid = *map.entry(key).or_insert_with(|| {
                            let s = String::from_utf8_lossy(&key[..b - a]).into_owned();
                            list.push(s.into_boxed_str());
                            (list.len() - 1) as u16
                        });
                        out.push(((ci * CH + j) as u32, lid));
                    }
                }
                (out, list)
            })
            .collect();
        let mut global: FxHashMap<Box<str>, u16> = FxHashMap::default();
        let mut remaps: Vec<Vec<u16>> = Vec::with_capacity(locals.len());
        for (_, list) in &locals {
            let mut rm = Vec::with_capacity(list.len());
            for e in list {
                let id = match global.get(e) {
                    Some(&g) => g,
                    None => {
                        if self.exts.len() >= u16::MAX as usize {
                            0
                        } else {
                            let g = self.exts.len() as u16;
                            self.exts.push(e.clone());
                            self.ext_kind.push(kind::kind_of_ext(e));
                            global.insert(e.clone(), g);
                            g
                        }
                    }
                };
                rm.push(id);
            }
            remaps.push(rm);
        }
        let ptr = SyncPtr(self.nodes.as_mut_ptr());
        locals.par_iter().zip(remaps.par_iter()).for_each(|((out, _), rm)| {
            for &(id, lid) in out {
                unsafe { (*ptr.get().add(id as usize)).ext = rm[lid as usize] };
            }
        });
    }

    /// Ext id for a given extension string, interning if new.
    pub fn intern_ext(&mut self, e: &str) -> u16 {
        if let Some(p) = self.exts.iter().position(|x| &**x == e) {
            return p as u16;
        }
        if self.exts.len() >= u16::MAX as usize {
            return 0;
        }
        self.exts.push(e.into());
        self.ext_kind.push(kind::kind_of_ext(e));
        (self.exts.len() - 1) as u16
    }

    fn resolve_links(&mut self, mut keys: Vec<(u32, u64)>, windows: bool) {
        if keys.is_empty() {
            return;
        }
        keys.par_sort_unstable_by_key(|&(n, k)| (k, n));
        let mut i = 0;
        while i < keys.len() {
            let mut j = i + 1;
            while j < keys.len() && keys[j].1 == keys[i].1 {
                j += 1;
            }
            if j - i > 1 {
                let group: Vec<u32> = keys[i..j].iter().map(|x| x.0).collect();
                // Choose primary: highest priority, ties broken by first.
                let mut best = group[0];
                let mut best_p = i32::MIN;
                for &g in &group {
                    let p = self.link_priority(g, windows);
                    if p > best_p {
                        best_p = p;
                        best = g;
                    }
                }
                for (k, &g) in group.iter().enumerate() {
                    let nd = &mut self.nodes[g as usize];
                    nd.flags |= flags::HARDLINK;
                    if g != best {
                        nd.flags |= flags::LINK_DUP;
                    } else {
                        nd.flags &= !flags::LINK_DUP;
                    }
                    let next = group[(k + 1) % group.len()];
                    self.links.insert(g, next);
                }
            } else {
                let g = keys[i].0;
                self.nodes[g as usize].flags &= !(flags::HARDLINK | flags::LINK_DUP);
            }
            i = j;
        }
    }

    /// Which link of a hard-linked file should own its bytes.
    /// Package stores own shared data; WinSxS yields to the System32 copy.
    fn link_priority(&self, id: u32, _windows: bool) -> i32 {
        let mut prev: &[u8] = b"";
        let mut cur = self.nodes[id as usize].parent;
        let mut steps = 0;
        while cur != NONE && cur != self.root && steps < 64 {
            let nm = self.name_bytes(cur);
            if nm.eq_ignore_ascii_case(b"winsxs") {
                return 0;
            }
            if nm.eq_ignore_ascii_case(b".pnpm-store")
                || nm.eq_ignore_ascii_case(b"pnpm-store")
                || nm.eq_ignore_ascii_case(b"archive-v0")
                || nm.eq_ignore_ascii_case(b"pkgs")
                || (nm.eq_ignore_ascii_case(b"pnpm") && prev.eq_ignore_ascii_case(b"store"))
            {
                return 2;
            }
            prev = nm;
            cur = self.nodes[cur as usize].parent;
            steps += 1;
        }
        1
    }

    /// BFS order of reachable nodes starting at root.
    pub fn bfs_order(&self) -> Vec<u32> {
        let mut order = Vec::with_capacity(self.nodes.len());
        order.push(self.root);
        let mut i = 0;
        while i < order.len() {
            let id = order[i];
            i += 1;
            let nd = &self.nodes[id as usize];
            let s = nd.first_child as usize;
            order.extend_from_slice(&self.children[s..s + nd.child_count as usize]);
        }
        order
    }

    /// Adds every node's totals into its parent, bottom-up. Directories start
    /// with their own allocation (index blocks); runs once, in finalize.
    pub fn aggregate(&mut self) {
        let root = self.root;
        let nodes = &self.nodes;
        let ordered = (0..nodes.len()).into_par_iter().all(|i| {
            let p = nodes[i].parent;
            i as u32 == root || p == NONE || (p as usize) < i
        });
        let order: Vec<u32> = if ordered { (0..self.nodes.len() as u32).collect() } else { self.bfs_order() };
        for &id in order.iter().rev() {
            let nd = self.nodes[id as usize];
            if id == root || nd.parent == NONE || nd.flags & flags::DELETED != 0 || nd.flags & flags::IN_USE == 0 {
                continue;
            }
            if nd.flags & flags::NO_TOTALS != 0 && nd.flags & flags::LINK_DUP == 0 {
                continue;
            }
            let pn = &mut self.nodes[nd.parent as usize];
            pn.files = pn.files.saturating_add(nd.files);
            if nd.flags & (flags::HARDLINK | flags::LINKS_BELOW) != 0 {
                pn.flags |= flags::LINKS_BELOW;
            }
            // a second name of a hard link: its time counts, its size does not
            if nd.mtime > pn.mtime {
                pn.mtime = nd.mtime;
            }
            if nd.flags & flags::LINK_DUP != 0 {
                continue;
            }
            // (a damaged volume can claim sizes no disk has: the totals stop at the top, they do not wrap)
            pn.size = pn.size.saturating_add(nd.size);
            pn.alloc = pn.alloc.saturating_add(nd.alloc);
        }
    }

    /// Renumbers live nodes in depth-first pre-order (parents before
    /// children, each subtree contiguous at the time of the call) and drops
    /// unreachable or deleted nodes, compacting the name arena too.
    /// Returns the old → new id map (`NONE` for dropped nodes).
    pub fn renumber(&mut self) -> Vec<u32> {
        let n = self.nodes.len();
        let mut order: Vec<u32> = Vec::with_capacity(n);
        let mut stack: Vec<u32> = vec![self.root];
        while let Some(id) = stack.pop() {
            let nd = &self.nodes[id as usize];
            if nd.flags & flags::DELETED != 0 {
                continue;
            }
            order.push(id);
            let s = nd.first_child as usize;
            let e = s + nd.child_count as usize;
            stack.extend(self.children[s..e].iter().rev().copied());
        }
        let mut new_of = vec![NONE; n];
        {
            let ptr = SyncPtr(new_of.as_mut_ptr());
            order.par_iter().enumerate().for_each(|(i, &o)| unsafe { *ptr.get().add(o as usize) = i as u32 });
        }
        let m = order.len();
        let old = &self.nodes;
        let kids = &self.children;
        // live child counts, then offsets for children and names
        let cnt: Vec<(u32, u32)> = order
            .par_iter()
            .map(|&o| {
                let nd = &old[o as usize];
                let s = nd.first_child as usize;
                let c = kids[s..s + nd.child_count as usize].iter().filter(|&&c| new_of[c as usize] != NONE).count() as u32;
                (c, nd.name_len as u32)
            })
            .collect();
        let mut first = Vec::with_capacity(m);
        let mut noff = Vec::with_capacity(m);
        let (mut ca, mut na) = (0u32, 0u32);
        for &(c, l) in &cnt {
            first.push(ca);
            ca += c;
            noff.push(na);
            na += l;
        }
        let root = self.root;
        let new_nodes: Vec<Node> = order
            .par_iter()
            .enumerate()
            .map(|(i, &o)| {
                let mut nd = old[o as usize];
                nd.parent = if o == root || nd.parent == NONE { NONE } else { new_of[nd.parent as usize] };
                nd.first_child = first[i];
                nd.child_count = cnt[i].0;
                nd.name_off = noff[i];
                nd
            })
            .collect();
        let mut new_children = vec![0u32; ca as usize];
        let mut new_names = vec![0u8; na as usize];
        {
            let cp = SyncPtr(new_children.as_mut_ptr());
            let np = SyncPtr(new_names.as_mut_ptr());
            let names = &self.names;
            order.par_iter().enumerate().for_each(|(i, &o)| {
                let nd = &old[o as usize];
                let s = nd.first_child as usize;
                let mut k = first[i] as usize;
                for &c in &kids[s..s + nd.child_count as usize] {
                    let nc = new_of[c as usize];
                    if nc != NONE {
                        unsafe { *cp.get().add(k) = nc };
                        k += 1;
                    }
                }
                let a = nd.name_off as usize;
                let src = &names[a..a + nd.name_len as usize];
                unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), np.get().add(noff[i] as usize), src.len()) };
            });
        }
        // hard-link rings: skip dropped members
        let mut links = FxHashMap::default();
        links.reserve(self.links.len());
        for (&k, &v0) in &self.links {
            if new_of[k as usize] == NONE {
                continue;
            }
            let mut v = v0;
            let mut guard = 0;
            while new_of[v as usize] == NONE && v != k && guard < 1 << 16 {
                v = *self.links.get(&v).unwrap_or(&k);
                guard += 1;
            }
            if v != k && new_of[v as usize] != NONE {
                links.insert(new_of[k as usize], new_of[v as usize]);
            }
        }
        for g in &mut self.grafts {
            g.container = new_of[g.container as usize];
            g.fs_root = if g.fs_root == NONE { NONE } else { new_of[g.fs_root as usize] };
            g.first_node = g.container.saturating_add(1);
            g.prev_children = (0, 0);
            g.prev_lens = None;
        }
        self.grafts.retain(|g| g.container != NONE);
        self.nodes = new_nodes;
        self.children = new_children;
        self.names = new_names;
        self.links = links;
        self.root = new_of[root as usize];
        new_of
    }

    pub fn sort_all_children(&mut self) {
        let mut slices: Vec<(u32, u32)> = Vec::new();
        for nd in &self.nodes {
            if nd.child_count > 1 && nd.flags & flags::IN_USE != 0 {
                slices.push((nd.first_child, nd.child_count));
            }
        }
        let nodes = &self.nodes;
        let ptr = SyncPtr(self.children.as_mut_ptr());
        slices.par_iter().for_each(|&(s, c)| {
            let sl = unsafe { std::slice::from_raw_parts_mut(ptr.get().add(s as usize), c as usize) };
            sl.sort_unstable_by(|&a, &b| {
                let na = &nodes[a as usize];
                let nb = &nodes[b as usize];
                nb.alloc.cmp(&na.alloc).then(nb.size.cmp(&na.size)).then(a.cmp(&b))
            });
        });
    }

    /// Re-sorts one directory's children (after a size change).
    pub fn sort_children_of(&mut self, id: u32) {
        let nd = self.nodes[id as usize];
        let s = nd.first_child as usize;
        let e = s + nd.child_count as usize;
        let nodes = &self.nodes;
        self.children[s..e].sort_by(|&a, &b| {
            let na = &nodes[a as usize];
            let nb = &nodes[b as usize];
            nb.alloc.cmp(&na.alloc).then(nb.size.cmp(&na.size)).then(a.cmp(&b))
        });
    }

    /// Appends a synthetic child (free space, slack…) to `parent`.
    pub fn add_virtual_child(&mut self, parent: u32, name: &str, fl: u32, size: u64, alloc: u64) -> u32 {
        self.add_child_impl(parent, name, fl, size, alloc, true)
    }

    /// Like `add_virtual_child`, for space the parent's total already
    /// contains (the unused part of a virtual disk file).
    pub fn add_pseudo_child(&mut self, parent: u32, name: &str, fl: u32, alloc: u64) -> u32 {
        self.add_child_impl(parent, name, fl, 0, alloc, false)
    }

    fn add_child_impl(&mut self, parent: u32, name: &str, fl: u32, size: u64, alloc: u64, propagate: bool) -> u32 {
        let off = self.names.len() as u32;
        self.names.extend_from_slice(name.as_bytes());
        let id = self.nodes.len() as u32;
        let inherit = self.nodes[parent as usize].flags & flags::LINUX;
        self.nodes.push(Node {
            size,
            alloc,
            parent,
            first_child: 0,
            child_count: 0,
            name_off: off,
            files: 0,
            mtime: 0,
            flags: fl | flags::VIRTUAL | flags::IN_USE | inherit,
            name_len: name.len() as u16,
            ext: 0,
        });
        // Move parent's child slice to the end so it can grow.
        let p = self.nodes[parent as usize];
        let start = self.children.len() as u32;
        let old: Vec<u32> = self.children(parent).to_vec();
        self.children.extend_from_slice(&old);
        self.children.push(id);
        let pn = &mut self.nodes[parent as usize];
        pn.first_child = start;
        pn.child_count = p.child_count + 1;
        if propagate && fl & flags::NO_TOTALS == 0 {
            let mut cur = Some(parent);
            while let Some(c) = cur {
                let cn = &mut self.nodes[c as usize];
                cn.size = cn.size.saturating_add(size);
                cn.alloc = cn.alloc.saturating_add(alloc);
                cur = self.parent(c);
            }
        }
        self.sort_children_of(parent);
        id
    }

    /// Adds `bytes` of allocation to `id` and its ancestors (space that moved
    /// there, e.g. into the Recycle Bin or a virtual disk's unused space).
    pub fn credit(&mut self, id: u32, bytes: u64) {
        if bytes == 0 {
            return;
        }
        self.nodes[id as usize].alloc += bytes;
        if self.nodes[id as usize].flags & flags::NO_TOTALS == 0 {
            let mut cur = self.parent(id);
            while let Some(c) = cur {
                // a virtual disk file's size does not follow its interior
                if self.nodes[c as usize].flags & flags::CONTAINER != 0 {
                    break;
                }
                self.nodes[c as usize].alloc += bytes;
                cur = self.parent(c);
            }
        }
        let mut cur = self.parent(id);
        while let Some(c) = cur {
            self.sort_children_of(c);
            cur = self.parent(c);
        }
    }

    /// Bytes that deleting `id` would actually free, honoring hard links:
    /// a hard-linked file is only freed if all of its links are inside.
    pub fn exclusive_alloc(&self, id: u32) -> u64 {
        let root_nd = &self.nodes[id as usize];
        if !root_nd.is_dir() && root_nd.child_count == 0 {
            return self.file_freeable(id, id);
        }
        if root_nd.flags & flags::LINKS_BELOW == 0 {
            return root_nd.alloc;
        }
        let mut total = 0u64;
        let mut stack = vec![id];
        while let Some(d) = stack.pop() {
            for &c in self.children(d) {
                let nd = &self.nodes[c as usize];
                if nd.flags & (flags::DELETED | flags::FREE) != 0 {
                    continue;
                }
                if nd.is_dir() {
                    if nd.child_count > 0 {
                        stack.push(c);
                    }
                    // own allocation of directory (index) is negligible; skip
                } else {
                    total += self.file_freeable(c, id);
                }
            }
        }
        total
    }

    fn file_freeable(&self, f: u32, within: u32) -> u64 {
        let nd = &self.nodes[f as usize];
        if nd.flags & flags::HARDLINK == 0 {
            return nd.alloc;
        }
        if nd.flags & flags::LINK_DUP != 0 {
            return 0;
        }
        // primary: all ring members must be inside `within`
        let mut cur = f;
        loop {
            cur = match self.links.get(&cur) {
                Some(&n) => n,
                None => break,
            };
            if cur == f {
                break;
            }
            if self.nodes[cur as usize].flags & flags::DELETED != 0 {
                continue;
            }
            if !self.is_ancestor(within, cur) {
                return 0;
            }
        }
        nd.alloc
    }

    /// Bytes of a subtree that are hard links shared with places outside of it.
    pub fn shared_alloc(&self, id: u32) -> u64 {
        let nd = &self.nodes[id as usize];
        let mut linked_in = 0u64;
        let mut stack = vec![id];
        if !nd.is_dir() {
            stack.clear();
        }
        while let Some(d) = stack.pop() {
            for &c in self.children(d) {
                let cn = &self.nodes[c as usize];
                if cn.is_dir() {
                    stack.push(c);
                } else if cn.flags & flags::HARDLINK != 0 {
                    // bytes that appear here through links but are not freed with it
                    let p = self.primary_of(c);
                    if !self.is_ancestor(id, p) || self.file_freeable(p, id) == 0 {
                        linked_in += self.primary_alloc(c);
                    }
                }
            }
        }
        linked_in
    }

    fn primary_of(&self, f: u32) -> u32 {
        let mut cur = f;
        loop {
            if self.nodes[cur as usize].flags & flags::LINK_DUP == 0 {
                return cur;
            }
            cur = match self.links.get(&cur) {
                Some(&n) if n != f => n,
                _ => return f,
            };
        }
    }

    fn primary_alloc(&self, f: u32) -> u64 {
        self.nodes[self.primary_of(f) as usize].alloc
    }

    /// Removes a subtree (after it was deleted on disk) and updates totals.
    /// Returns allocated bytes removed from the tree totals.
    pub fn remove_subtree(&mut self, id: u32) -> u64 {
        if id == self.root || self.nodes[id as usize].flags & flags::DELETED != 0 {
            return 0;
        }
        let nd = self.nodes[id as usize];
        // a second name of a hard link counts as a file; its bytes are the other name's
        let (ds, da, df) = match nd.flags & flags::NO_TOTALS {
            0 => (nd.size, nd.alloc, nd.files),
            flags::LINK_DUP => (0, 0, nd.files),
            _ => (0, 0, 0),
        };
        // Mark deleted, collect hard-link primaries that need reassignment.
        let mut reassign = Vec::new();
        let mut stack = vec![id];
        while let Some(c) = stack.pop() {
            let cn = &mut self.nodes[c as usize];
            cn.flags |= flags::DELETED;
            if cn.flags & flags::HARDLINK != 0 && cn.flags & flags::LINK_DUP == 0 {
                reassign.push(c);
            }
            let s = cn.first_child as usize;
            let e = s + cn.child_count as usize;
            stack.extend_from_slice(&self.children[s..e]);
        }
        // Subtract from ancestors, up to the virtual disk file holding a
        // grafted filesystem: the file keeps its size until it is compacted.
        let mut cur = self.parent(id);
        while let Some(c) = cur {
            let cn = &mut self.nodes[c as usize];
            if cn.flags & flags::CONTAINER != 0 {
                break;
            }
            cn.size = cn.size.saturating_sub(ds);
            cn.alloc = cn.alloc.saturating_sub(da);
            cn.files = cn.files.saturating_sub(df);
            cur = self.parent(c);
        }
        // Detach from parent's child slice.
        if let Some(p) = self.parent(id) {
            let pn = self.nodes[p as usize];
            let s = pn.first_child as usize;
            let e = s + pn.child_count as usize;
            if let Some(pos) = self.children[s..e].iter().position(|&x| x == id) {
                self.children.copy_within(s + pos + 1..e, s + pos);
                self.nodes[p as usize].child_count -= 1;
            }
        }
        // Hard links whose primary was removed: promote a surviving link.
        let mut readd = 0u64;
        for f in reassign {
            let start = f;
            let mut cur = f;
            let mut survivor = None;
            loop {
                cur = match self.links.get(&cur) {
                    Some(&n) => n,
                    None => break,
                };
                if cur == start {
                    break;
                }
                if self.nodes[cur as usize].flags & flags::DELETED == 0 {
                    survivor = Some(cur);
                    break;
                }
            }
            if let Some(s) = survivor {
                let (sz, al) = (self.nodes[f as usize].size, self.nodes[f as usize].alloc);
                self.nodes[s as usize].flags &= !flags::LINK_DUP;
                let mut a = self.parent(s);
                while let Some(c) = a {
                    let cn = &mut self.nodes[c as usize];
                    if cn.flags & flags::CONTAINER != 0 {
                        break;
                    }
                    cn.size += sz;
                    cn.alloc += al;
                    a = self.parent(c);
                }
                readd += al;
            }
        }
        // Re-sort ancestors' sibling lists.
        let mut cur = self.parent(id);
        while let Some(c) = cur {
            if let Some(p) = self.parent(c) {
                self.sort_children_of(p);
            }
            cur = self.parent(c);
        }
        if let Some(p) = self.parent(id) {
            self.sort_children_of(p);
        }
        da.saturating_sub(readd)
    }

    /// Visits every live node below `id` (inclusive) depth-first.
    pub fn for_each_in<F: FnMut(u32, &Node)>(&self, id: u32, mut f: F) {
        let mut stack = vec![id];
        while let Some(c) = stack.pop() {
            let nd = &self.nodes[c as usize];
            if nd.flags & flags::DELETED != 0 {
                continue;
            }
            f(c, nd);
            let s = nd.first_child as usize;
            stack.extend_from_slice(&self.children[s..s + nd.child_count as usize]);
        }
    }

    /// Grafts `other` (a Linux filesystem tree whose root is a synthetic
    /// container with children "/", metadata, slack) under `container`.
    pub fn graft(&mut self, container: u32, other: &Tree, distro: &str) {
        self.ungraft(container);
        let base = self.nodes.len() as u32;
        let cbase = self.children.len() as u32;
        let nbase = self.names.len() as u32;
        let prev = (self.nodes[container as usize].first_child, self.nodes[container as usize].child_count);
        let before = (self.nodes.len(), self.children.len(), self.names.len());
        // ext remap
        let mut remap: Vec<u16> = Vec::with_capacity(other.exts.len());
        for e in &other.exts {
            remap.push(if e.is_empty() { 0 } else { self.intern_ext(e) });
        }
        let oroot = other.root;
        let mut fs_root = NONE;
        let mut files = 0u64;
        self.nodes.reserve(other.nodes.len());
        for (i, nd) in other.nodes.iter().enumerate() {
            let mut n = *nd;
            n.parent = if nd.parent == NONE { NONE } else { nd.parent + base };
            n.first_child += cbase;
            n.name_off += nbase;
            n.ext = remap.get(nd.ext as usize).copied().unwrap_or(0);
            n.flags |= flags::LINUX;
            if nd.flags & flags::FS_ROOT != 0 && i as u32 != oroot && fs_root == NONE {
                fs_root = base + i as u32;
            }
            self.nodes.push(n);
        }
        self.children.reserve(other.children.len());
        self.children.extend(other.children.iter().map(|&c| c + base));
        self.names.extend_from_slice(&other.names);
        for (k, v) in &other.links {
            self.links.insert(k + base, v + base);
        }
        // container adopts the other root's children
        let ornd = other.nodes[oroot as usize];
        {
            let cn = &mut self.nodes[container as usize];
            cn.first_child = ornd.first_child + cbase;
            cn.child_count = ornd.child_count;
            cn.flags |= flags::CONTAINER;
        }
        let kids: Vec<u32> = self.children(container).to_vec();
        for k in kids {
            self.nodes[k as usize].parent = container;
        }
        if fs_root != NONE {
            files = self.nodes[fs_root as usize].files as u64;
        }
        // orphan the copied root
        self.nodes[(base + oroot) as usize].flags &= !flags::IN_USE;
        self.nodes[(base + oroot) as usize].flags |= flags::DELETED;
        if !other.links.is_empty() || ornd.flags & flags::LINKS_BELOW != 0 {
            self.nodes[container as usize].flags |= flags::LINKS_BELOW;
            let mut cur = self.parent(container);
            while let Some(c) = cur {
                self.nodes[c as usize].flags |= flags::LINKS_BELOW;
                cur = self.parent(c);
            }
        }
        let after = (self.nodes.len(), self.children.len(), self.names.len());
        // the part of the disk file Linux does not use
        let interior: u64 = self.children(container).iter().map(|&c| self.nodes[c as usize].alloc).sum();
        let file = self.nodes[container as usize].alloc;
        let has_slack = self.children(container).iter().any(|&c| self.nodes[c as usize].flags & flags::SLACK != 0);
        let after = if !has_slack && file > interior + (64 << 20) {
            self.add_pseudo_child(container, "Unused space inside the virtual disk", flags::SLACK, file - interior);
            None
        } else {
            Some(after)
        };
        self.grafts.push(Graft {
            container,
            fs_root: if fs_root == NONE { container } else { fs_root },
            distro: distro.to_string(),
            first_node: base,
            prev_children: prev,
            prev_lens: after.map(|a| (before, a)),
            fs_used: other.info.total_bytes.saturating_sub(other.info.free_bytes),
            fs_total: other.info.total_bytes,
            files,
        });
        self.sort_children_of(container);
    }

    /// Removes a graft at `container` if present. The arrays are truncated
    /// only when nothing was appended after the graft; otherwise the old
    /// nodes stay behind as unreachable garbage (dropped by `renumber`).
    pub fn ungraft(&mut self, container: u32) {
        if let Some(pos) = self.grafts.iter().position(|g| g.container == container) {
            let g = self.grafts.remove(pos);
            // detach and mark the old subtree deleted
            let kids: Vec<u32> = self.children(container).to_vec();
            for k in kids {
                let mut stack = vec![k];
                while let Some(c) = stack.pop() {
                    let cn = &mut self.nodes[c as usize];
                    cn.flags |= flags::DELETED;
                    let s = cn.first_child as usize;
                    stack.extend_from_slice(&self.children[s..s + cn.child_count as usize]);
                }
            }
            let cn = &mut self.nodes[container as usize];
            cn.first_child = g.prev_children.0;
            cn.child_count = g.prev_children.1;
            cn.flags &= !flags::CONTAINER;
            let now = (self.nodes.len(), self.children.len(), self.names.len());
            if let Some((before, after)) = g.prev_lens {
                if now == after && before.0 == g.first_node as usize {
                    self.nodes.truncate(before.0);
                    self.children.truncate(before.1);
                    self.names.truncate(before.2);
                    self.links.retain(|k, _| *k < g.first_node);
                }
            }
        }
    }

    /// The file type holding the most bytes below each node (see
    /// `dominant_by`), as `Kind as u8`. Unused space inside a virtual disk
    /// counts as a disk image; other pseudo nodes as other files.
    pub fn dominant_kinds(&self) -> Vec<u8> {
        let leaf = |id: u32, nd: &Node| {
            if nd.flags & flags::SLACK != 0 {
                Kind::DiskImage as u8
            } else if nd.flags & (flags::DIR | flags::VIRTUAL) == 0 {
                self.kind(id) as u8
            } else {
                Kind::Other as u8
            }
        };
        let own = |nd: &Node| if nd.flags & flags::CONTAINER != 0 { Kind::DiskImage as u8 } else { Kind::Other as u8 };
        self.dominant_by(Kind::Other as u8, leaf, |nd| nd.flags & flags::NO_TOTALS == 0, own)
    }

    /// Per node, the file types (bit `Kind as u8`) of the files at or below
    /// it, classed as in `dominant_kinds`; a virtual disk file is a disk
    /// image whatever it holds, and other pseudo nodes are no type. One
    /// reverse pass, as children have higher ids than their parent.
    pub fn kinds_below(&self) -> Vec<u16> {
        let n = self.nodes.len();
        let mut m = vec![0u16; n];
        for id in (0..n).rev() {
            let nd = &self.nodes[id];
            if nd.flags & flags::DELETED != 0 {
                continue;
            }
            if nd.flags & flags::SLACK != 0 || nd.flags & flags::CONTAINER != 0 {
                m[id] |= 1 << Kind::DiskImage as u8;
            } else if nd.child_count == 0 && nd.flags & (flags::DIR | flags::VIRTUAL) == 0 {
                m[id] |= 1 << (self.kind(id as u32) as u8 & 15);
            }
            if nd.flags & flags::NO_TOTALS == 0 {
                if let Some(p) = self.parent(id as u32).filter(|&p| (p as usize) < id) {
                    m[p as usize] |= m[id];
                }
            }
        }
        m
    }

    /// The age bucket (`age_bucket`) holding the most bytes below each node
    /// (see `dominant_by`); files carry their own, unused space inside a
    /// virtual disk the disk file's. Other pseudo nodes have no age and do
    /// not count.
    pub fn dominant_ages(&self, now: u32) -> Vec<u8> {
        let leaf = |id: u32, nd: &Node| {
            if nd.flags & flags::SLACK != 0 {
                self.parent(id).map(|p| age_bucket(self.nodes[p as usize].mtime, now)).unwrap_or(AGE_UNKNOWN)
            } else if nd.flags & flags::VIRTUAL != 0 {
                AGE_UNKNOWN
            } else {
                age_bucket(nd.mtime, now)
            }
        };
        let counts = |nd: &Node| nd.flags & flags::NO_TOTALS == 0 && !(nd.flags & flags::VIRTUAL != 0 && nd.flags & flags::SLACK == 0 && nd.child_count == 0);
        self.dominant_by(AGE_UNKNOWN, leaf, counts, |nd| age_bucket(nd.mtime, now))
    }

    /// Per node, the class (< 16) holding the most bytes below it, summed
    /// over the whole subtree rather than voted level by level, so a folder's
    /// colour says what most of its bytes are. `leaf` classes a node without
    /// children, `counts` says whether a node's bytes go to its parent, and
    /// `own` classes a folder with nothing counted below it and the part of
    /// a virtual disk file its interior does not fill. Children have higher
    /// ids than their parent (depth-first numbering, grafts and pseudo nodes
    /// appended), so one reverse pass completes a folder's sums before it
    /// gets there; only the folders on the way down hold sums at a time.
    fn dominant_by(&self, init: u8, leaf: impl Fn(u32, &Node) -> u8, counts: impl Fn(&Node) -> bool, own: impl Fn(&Node) -> u8) -> Vec<u8> {
        /// Makes `acc` the sums of folder `p`, putting back the ones it held.
        fn hold(sums: &mut FxHashMap<u32, [u64; 16]>, cur: &mut u32, acc: &mut [u64; 16], p: u32) {
            if *cur != p {
                if *cur != NONE {
                    sums.insert(*cur, *acc);
                }
                *cur = p;
                *acc = sums.remove(&p).unwrap_or_default();
            }
        }
        let n = self.nodes.len();
        let mut dom = vec![init; n];
        let mut sums: FxHashMap<u32, [u64; 16]> = FxHashMap::default();
        // the sums being added to stay out of the map: siblings mostly come in a row
        let (mut cur, mut acc) = (NONE, [0u64; 16]);
        for id in (0..n).rev() {
            let nd = &self.nodes[id];
            if nd.flags & flags::DELETED != 0 {
                continue;
            }
            let up = if counts(nd) { self.parent(id as u32).filter(|&p| (p as usize) < id) } else { None };
            if nd.child_count == 0 {
                let k = leaf(id as u32, nd);
                dom[id] = k;
                if let Some(p) = up {
                    hold(&mut sums, &mut cur, &mut acc, p);
                    acc[k as usize & 15] += nd.alloc;
                }
                continue;
            }
            let mut h = if cur == id as u32 {
                cur = NONE;
                std::mem::take(&mut acc)
            } else {
                sums.remove(&(id as u32)).unwrap_or_default()
            };
            let mine = own(nd);
            if nd.flags & flags::CONTAINER != 0 {
                // the disk file keeps space its interior gave back until it is compacted
                let inside: u64 = h.iter().sum();
                h[mine as usize & 15] += nd.alloc.saturating_sub(inside);
            }
            let mut best = (mine, 0u64);
            for (k, &b) in h.iter().enumerate() {
                if b > best.1 {
                    best = (k as u8, b);
                }
            }
            dom[id] = best.0;
            if let Some(p) = up {
                hold(&mut sums, &mut cur, &mut acc, p);
                for (a, b) in acc.iter_mut().zip(h) {
                    *a += b;
                }
            }
        }
        dom
    }

    /// Splits the space below `start` into disjoint pieces: files, folders
    /// left closed, and the folders' own allocation. The largest folder opens
    /// first, until `max_open` folders are open or opening one would make more
    /// than `max_pieces` pieces. Pieces sum to the starts' allocation (a
    /// virtual disk whose interior outgrows the file can exceed it).
    pub fn breakdown(&self, start: &[u32], max_open: usize, max_pieces: usize) -> Vec<Piece> {
        let mut pieces = Vec::new();
        let mut heap = BinaryHeap::new();
        let put = |c: u32, pieces: &mut Vec<Piece>, heap: &mut BinaryHeap<(u64, Reverse<u32>)>| {
            let nd = &self.nodes[c as usize];
            if nd.flags & flags::NO_TOTALS != 0 {
                return;
            }
            if nd.child_count > 0 {
                heap.push((nd.alloc, Reverse(c)));
            } else {
                pieces.push(Piece { node: c, bytes: nd.alloc, own: false });
            }
        };
        for &s in start {
            put(s, &mut pieces, &mut heap);
        }
        let mut opened = 0usize;
        while let Some((alloc, Reverse(d))) = heap.pop() {
            let kids = self.children(d);
            // every folder still queued becomes at least one piece
            if opened >= max_open || pieces.len() + heap.len() + kids.len() + 1 > max_pieces {
                pieces.push(Piece { node: d, bytes: alloc, own: false });
                continue;
            }
            opened += 1;
            let mut sum = 0u64;
            for &c in kids {
                let cn = &self.nodes[c as usize];
                if cn.flags & flags::NO_TOTALS == 0 {
                    sum += cn.alloc;
                }
                put(c, &mut pieces, &mut heap);
            }
            if alloc > sum {
                pieces.push(Piece { node: d, bytes: alloc - sum, own: true });
            }
        }
        pieces
    }

    /// A node's own size and allocation: a folder's without what is below it.
    fn own_values(&self, id: u32) -> (u64, u64) {
        let nd = &self.nodes[id as usize];
        let (mut s, mut a) = (nd.size, nd.alloc);
        for &k in self.children(id) {
            let (cs, ca, _) = counted(&self.nodes[k as usize]);
            s = s.saturating_sub(cs);
            a = a.saturating_sub(ca);
        }
        (s, a)
    }

    /// The members of `f`'s hard-link ring, `f` first. Walks at most 1<<16
    /// steps and stops at a repeat: deletions leave rings open until `renumber`.
    fn ring(&self, f: u32) -> Vec<u32> {
        let mut v = vec![f];
        let mut seen: FxHashSet<u32> = FxHashSet::default();
        let mut cur = f;
        while let Some(&n) = self.links.get(&cur) {
            if n == f || v.len() >= 1 << 16 {
                break;
            }
            // short rings are the rule; index only long ones
            if v.len() < 32 {
                if v.contains(&n) {
                    break;
                }
            } else {
                if seen.is_empty() {
                    seen.extend(v.iter().copied());
                }
                if !seen.insert(n) {
                    break;
                }
            }
            v.push(n);
            cur = n;
        }
        v
    }

    /// The link of `f`'s file that holds its bytes.
    fn link_holder(&self, f: u32) -> u32 {
        let mut cur = f;
        for _ in 0..1 << 16 {
            if self.nodes[cur as usize].flags & flags::LINK_DUP == 0 {
                return cur;
            }
            match self.links.get(&cur) {
                Some(&n) if n != f => cur = n,
                _ => break,
            }
        }
        f
    }

    /// The link that should hold the bytes: the highest `link_priority`, ties to the first.
    fn best_link(&self, cands: &[u32]) -> Option<u32> {
        let mut best: Option<(u32, i32)> = None;
        for &c in cands {
            let p = self.link_priority(c, true);
            if best.is_none_or(|(_, b)| p > b) {
                best = Some((c, p));
            }
        }
        best.map(|b| b.0)
    }

    /// Links `members` into one ring with `primary` holding the bytes. A lone
    /// member is no hard link any more (unless nothing held its bytes before).
    fn set_ring(&mut self, members: &[u32], primary: Option<u32>) {
        if members.len() < 2 {
            for &m in members {
                self.links.remove(&m);
                if primary == Some(m) {
                    self.nodes[m as usize].flags &= !(flags::HARDLINK | flags::LINK_DUP);
                }
            }
            return;
        }
        for (i, &m) in members.iter().enumerate() {
            self.links.insert(m, members[(i + 1) % members.len()]);
            let nd = &mut self.nodes[m as usize];
            nd.flags |= flags::HARDLINK;
            match primary {
                Some(p) if p == m => nd.flags &= !flags::LINK_DUP,
                Some(_) => nd.flags |= flags::LINK_DUP,
                None => {}
            }
        }
    }

    /// The virtual disk file `id` lies in, if any.
    fn disk_of(&self, id: u32) -> Option<u32> {
        self.ancestors(id).find(|&a| self.nodes[a as usize].flags & flags::CONTAINER != 0)
    }

    /// Sets the unused space of virtual disk `c` to what its interior leaves of
    /// the file; adds that node when there is none and the gap is worth showing.
    fn fit_slack(&mut self, c: u32) {
        let mut slack = None;
        let mut used = 0u64;
        for &k in self.children(c) {
            let kn = &self.nodes[k as usize];
            if kn.flags & flags::DELETED != 0 {
                continue;
            }
            if kn.flags & flags::SLACK != 0 {
                slack.get_or_insert(k);
            } else {
                used += kn.alloc;
            }
        }
        let gap = self.nodes[c as usize].alloc.saturating_sub(used);
        match slack {
            Some(s) => {
                self.nodes[s as usize].alloc = gap;
                self.sort_children_of(c);
            }
            None if gap > 64 << 20 => {
                self.add_pseudo_child(c, "Unused space inside the virtual disk", flags::SLACK, gap);
            }
            None => {}
        }
    }

    /// Adds a hard link's bytes to the folders above it (it now holds them).
    fn promote(&mut self, m: u32, dirty: &mut Vec<u32>) -> u64 {
        let (sz, al) = (self.nodes[m as usize].size, self.nodes[m as usize].alloc);
        self.nodes[m as usize].flags &= !flags::LINK_DUP;
        let mut a = self.parent(m);
        while let Some(c) = a {
            dirty.push(c);
            let cn = &mut self.nodes[c as usize];
            if cn.flags & flags::CONTAINER != 0 {
                break;
            }
            cn.size += sz;
            cn.alloc += al;
            a = self.parent(c);
        }
        al
    }

    /// Copies node `id` and everything below it into `b` under `parent`, its
    /// root named `name`, as a fresh scan of that place would deliver it: own
    /// sizes (folders without their contents), hard-link keys (the link that
    /// holds the bytes, + 1), no LINK_DUP / CONTAINER / LINKS_BELOW / LINUX;
    /// virtual and deleted nodes are left out and a WSL disk is copied as its
    /// file alone. A copied folder root gets FS_ROOT like a walked one. `edit`
    /// may change a node's own values or return false to leave it (and what is
    /// below) out. Returns the copy's root, NONE when it was left out.
    pub fn copy_into(&self, id: u32, b: &mut TreeBuilder, parent: u32, name: &str, edit: &mut dyn FnMut(&Tree, u32, &mut Node) -> bool) -> u32 {
        const DROP: u32 = flags::HARDLINK | flags::LINK_DUP | flags::CONTAINER | flags::LINKS_BELOW | flags::LINUX | flags::FS_ROOT | flags::IN_USE;
        let mut out = NONE;
        let mut stack = vec![(id, parent)];
        while let Some((o, p)) = stack.pop() {
            let nd = self.nodes[o as usize];
            if nd.flags & (flags::DELETED | flags::VIRTUAL) != 0 {
                continue;
            }
            let disk = nd.flags & flags::CONTAINER != 0;
            let (size, alloc) = if disk { (nd.size, nd.alloc) } else { self.own_values(o) };
            let mut c = Node { size, alloc, mtime: nd.mtime, flags: nd.flags & !DROP, ..Default::default() };
            if o == id && nd.is_dir() {
                c.flags |= flags::FS_ROOT;
            }
            if !edit(self, o, &mut c) {
                continue;
            }
            let n = b.push(p, if o == id { name } else { self.name(o) }, c.flags, c.size, c.alloc, c.mtime);
            if o == id {
                out = n;
            }
            if nd.flags & flags::HARDLINK != 0 {
                b.link_keys.push((n, self.link_holder(o) as u64 + 1));
            }
            if !disk {
                stack.extend(self.children(o).iter().rev().map(|&k| (k, n)));
            }
        }
        out
    }

    /// Folder `id` and everything below it as a tree of its own, as a scan of
    /// that folder would deliver it (see `copy_into`), its root named `name`.
    /// `info` describes the new tree; its record count is the copy's.
    pub fn subtree(&self, id: u32, name: &str, mut info: TreeInfo) -> Tree {
        let mut b = TreeBuilder::new(!self.info.linux);
        b.root = self.copy_into(id, &mut b, NONE, name, &mut |_, _, _| true);
        info.records = b.nodes.len() as u64;
        b.finalize(info)
    }

    /// Whether a rescan can put `id` back by its path: not the root, not "/"
    /// of a grafted disk (look inside the distro again instead), nothing
    /// virtual or below a virtual folder, no mount point, no NTFS metafile
    /// (`$…` files at a drive root, `$Extend` and what is in it: listings do
    /// not show them), and no name on the way that lost bytes to UTF-8
    /// (U+FFFD) or holds a `\` (a Linux name a path cannot carry).
    pub fn rescannable(&self, id: u32) -> bool {
        if id == self.root || id as usize >= self.nodes.len() || self.nodes[id as usize].flags & (flags::FS_ROOT | flags::MOUNT) != 0 {
            return false;
        }
        // what is inside a disk image has no path on this PC
        if self.info.method == ScanMethod::Image {
            return false;
        }
        let drive = !self.info.linux && self.info.root_path.ends_with(":\\");
        let mut cur = id;
        loop {
            let nd = &self.nodes[cur as usize];
            let nm = self.name_bytes(cur);
            if nd.flags & (flags::VIRTUAL | flags::DELETED) != 0 || nm.contains(&b'\\') || nm.windows(3).any(|w| w == "\u{FFFD}".as_bytes()) {
                return false;
            }
            match self.parent(cur) {
                Some(p) if p == self.root => {
                    let meta = nm.first() == Some(&b'$') && (!nd.is_dir() || nm.eq_ignore_ascii_case(b"$Extend"));
                    return !(drive && nd.flags & flags::LINUX == 0 && meta);
                }
                Some(p) => cur = p,
                None => return false,
            }
        }
    }

    /// Puts what rescans found in place of what the tree had. Each part is a
    /// fresh tree (its root holds one child per place rescanned) with pairs
    /// `(at, Some(sub))`: node `sub` of the fresh tree and everything below it
    /// replace `at` (which keeps its name), or `(at, None)`: `at` is gone.
    /// Folders around get their totals updated (inside a grafted disk up to
    /// the disk file, whose unused space takes what the place lost or gained);
    /// hard links to places outside, the own allocation of folders (a
    /// directory walk reports none), the allocation of files nothing says
    /// changed, WSL disks inside and folders the walk could not open keep
    /// what the tree knew, matched by path.
    /// Pairs that are not `rescannable`, lie inside another pair (a disk's
    /// interior is not inside the disk: rescanning the disk keeps it) or whose
    /// place could not be read are left out (None). Returns one result per
    /// pair, in order. The tree is numbered anew once at the end.
    pub fn splice(&mut self, parts: &[(&Tree, &[(u32, Option<u32>)])]) -> Vec<Option<Spliced>> {
        let mut out = Vec::new();
        for &(fresh, pairs) in parts {
            let at = out.len();
            out.resize(at + pairs.len(), None);
            self.splice_part(fresh, pairs, &mut out[at..]);
        }
        self.renumber();
        for g in &mut self.grafts {
            if g.fs_root != g.container && (g.fs_root as usize) < self.nodes.len() {
                g.files = self.nodes[g.fs_root as usize].files as u64;
            }
        }
        out
    }

    fn splice_part(&mut self, fresh: &Tree, pairs: &[(u32, Option<u32>)], res: &mut [Option<Spliced>]) {
        let valid = |t: &Tree, &(at, sub): &(u32, Option<u32>)| {
            t.rescannable(at) && sub.is_none_or(|s| (s as usize) < fresh.nodes.len() && fresh.nodes[s as usize].flags & (flags::DELETED | flags::ERROR) == 0)
        };
        let cand: FxHashSet<u32> = pairs.iter().filter(|p| valid(self, p)).map(|p| p.0).collect();
        let mut taken: FxHashSet<u32> = FxHashSet::default();
        let mut gone = Vec::new();
        let mut keep = Vec::new();
        for (i, p) in pairs.iter().enumerate() {
            if !valid(self, p) || !taken.insert(p.0) {
                continue;
            }
            // inside another place of this rescan; a disk's interior is not inside the disk
            let inside = self.ancestors(p.0).take_while(|&a| self.nodes[a as usize].flags & flags::CONTAINER == 0).any(|a| cand.contains(&a));
            if inside {
                continue;
            }
            match p.1 {
                None => gone.push(i),
                Some(s) => keep.push((i, p.0, s)),
            }
        }
        let before: Vec<u64> = pairs.iter().map(|p| self.nodes.get(p.0 as usize).map_or(0, |n| n.alloc)).collect();
        let mut touched: Vec<u32> = Vec::new();
        let mut dirty: Vec<u32> = Vec::new();

        // 1. places that are gone
        for i in gone {
            let at = pairs[i].0;
            touched.extend(self.disk_of(at));
            let freed = self.remove_subtree(at);
            // what stays with links elsewhere, all of it for a second name of a hard link
            res[i] = Some(Spliced { before: before[i], gone: true, linked: before[i].saturating_sub(freed), ..Default::default() });
        }
        keep.retain(|&(_, at, _)| self.nodes[at as usize].flags & flags::DELETED == 0);
        let old_cnt: Vec<(u64, u64, u32)> = keep.iter().map(|&(_, at, _)| counted(&self.nodes[at as usize])).collect();

        // 2. copy each fresh subtree to the end, depth-first (parents before children)
        let first = self.nodes.len() as u32;
        let mut new_of = vec![NONE; fresh.nodes.len()];
        let mut src: Vec<u32> = Vec::new();
        let mut own: Vec<(u64, u64)> = Vec::new();
        let mut unread = vec![0u32; keep.len()];
        let mut roots = vec![NONE; keep.len()];
        let mut ranges = vec![(0u32, 0u32); keep.len()];
        let ext_map: Vec<u16> = fresh.exts.iter().map(|e| if e.is_empty() { 0 } else { self.intern_ext(e) }).collect();
        for (k, &(_, at, sub)) in keep.iter().enumerate() {
            if new_of[sub as usize] != NONE {
                continue;
            }
            let atn = self.nodes[at as usize];
            let start = self.nodes.len() as u32;
            let mut stack = vec![sub];
            while let Some(f) = stack.pop() {
                let fnd = fresh.nodes[f as usize];
                if fnd.flags & flags::DELETED != 0 {
                    continue;
                }
                let id = self.nodes.len() as u32;
                new_of[f as usize] = id;
                let mut nd = fnd;
                let mut fl = fnd.flags & !(flags::FS_ROOT | flags::CONTAINER | flags::LINKS_BELOW | flags::LINUX);
                if f == sub {
                    nd.parent = atn.parent;
                    (nd.name_off, nd.name_len, nd.ext) = (atn.name_off, atn.name_len, atn.ext);
                    // a walked folder's root reports no attributes of its own
                    if fnd.flags & flags::FS_ROOT != 0 {
                        fl = (fl & !ATTRS) | (atn.flags & ATTRS);
                    }
                    if nd.mtime == 0 {
                        nd.mtime = atn.mtime;
                    }
                } else {
                    nd.parent = new_of[fnd.parent as usize];
                    nd.name_off = self.names.len() as u32;
                    self.names.extend_from_slice(fresh.name_bytes(f));
                    nd.ext = ext_map.get(fnd.ext as usize).copied().unwrap_or(0);
                }
                nd.flags = fl | (atn.flags & flags::LINUX) | flags::IN_USE;
                (nd.first_child, nd.child_count) = (0, 0);
                if fl & (flags::DIR | flags::ERROR) == flags::DIR | flags::ERROR {
                    unread[k] += 1;
                }
                self.nodes.push(nd);
                src.push(f);
                own.push(fresh.own_values(f));
                stack.extend(fresh.children(f).iter().rev());
            }
            // children slices, while `new_of` holds this copy
            for id in start..self.nodes.len() as u32 {
                let cs = self.children.len();
                for &c in fresh.children(src[(id - first) as usize]) {
                    if new_of[c as usize] != NONE {
                        self.children.push(new_of[c as usize]);
                    }
                }
                let nd = &mut self.nodes[id as usize];
                nd.first_child = cs as u32;
                nd.child_count = (self.children.len() - cs) as u32;
            }
            roots[k] = start;
            ranges[k] = (start, self.nodes.len() as u32);
        }
        // the fresh tree's hard links among what was copied, the main tree's rule for which link holds the bytes
        let mut ringed: FxHashSet<u32> = FxHashSet::default();
        for &f in &src {
            if fresh.nodes[f as usize].flags & flags::HARDLINK == 0 || ringed.contains(&f) {
                continue;
            }
            let ring = fresh.ring(f);
            ringed.extend(ring.iter().copied());
            let group: Vec<u32> = ring.iter().map(|&m| new_of[m as usize]).filter(|&n| n != NONE).collect();
            let p = self.best_link(&group);
            self.set_ring(&group, p);
        }

        // 3. match the old places to the new ones by path
        let mut extra = vec![0u64; src.len()];
        let mut link_match: FxHashMap<u32, u32> = FxHashMap::default();
        let mut disks: Vec<(u32, u32)> = Vec::new();
        let mut held: Vec<(u32, u32)> = Vec::new();
        for (k, &(_, at, _)) in keep.iter().enumerate() {
            if roots[k] == NONE {
                continue;
            }
            let mut stack = vec![(at, roots[k])];
            while let Some((o, n)) = stack.pop() {
                let (on, nn) = (&self.nodes[o as usize], &self.nodes[n as usize]);
                let j = (n - first) as usize;
                if on.flags & flags::CONTAINER != 0 {
                    if !nn.is_dir() && nn.child_count == 0 {
                        disks.push((o, n));
                    }
                } else if on.is_dir() {
                    if !nn.is_dir() {
                        continue;
                    }
                    // a folder the walk could not read keeps what the tree had in it
                    if nn.flags & flags::ERROR != 0 && nn.child_count == 0 {
                        held.push((o, n));
                        continue;
                    }
                    // the folder's own allocation (NTFS index blocks) that a directory walk does not report
                    let own_old = self.own_values(o).1;
                    if own[j].1 == 0 && own_old > 0 {
                        extra[j] += own_old;
                    }
                    let kids = self.children(n);
                    let index: Option<FxHashMap<&[u8], u32>> = (kids.len() > 32).then(|| kids.iter().map(|&c| (self.name_bytes(c), c)).collect());
                    let mut folded: Option<FxHashMap<Vec<u8>, u32>> = None;
                    for &oc in self.children(o) {
                        if self.nodes[oc as usize].flags & (flags::DELETED | flags::VIRTUAL) != 0 {
                            continue;
                        }
                        let nm = self.name_bytes(oc);
                        let hit = match &index {
                            Some(m) => m.get(nm).copied(),
                            None => kids.iter().copied().find(|&c| self.name_bytes(c) == nm),
                        };
                        // Windows names ignore case; Linux names do not
                        let hit = hit.or_else(|| {
                            if on.flags & flags::LINUX != 0 || self.info.linux {
                                return None;
                            }
                            if kids.len() <= 32 {
                                return kids.iter().copied().find(|&c| self.name_bytes(c).eq_ignore_ascii_case(nm));
                            }
                            let m = folded.get_or_insert_with(|| kids.iter().map(|&c| (self.name_bytes(c).to_ascii_lowercase(), c)).collect());
                            m.get(&nm.to_ascii_lowercase()).copied()
                        });
                        if let Some(nc) = hit {
                            stack.push((oc, nc));
                        }
                    }
                } else if !nn.is_dir() {
                    // a directory listing and the MFT count a file's streams differently
                    // (WOF, alternate streams): keep the tree's figure while nothing says it changed
                    let same = on.size == nn.size && on.mtime == nn.mtime && (on.flags ^ nn.flags) & STORAGE == 0 && on.flags & (flags::SPARSE | flags::WOF) != flags::SPARSE;
                    if same {
                        own[j].1 = on.alloc;
                    }
                    if on.flags & flags::HARDLINK != 0 {
                        link_match.insert(o, n);
                    }
                }
            }
        }

        // 4. the old places go (not into a disk's interior, nor what unread folders hold), their hard links noted
        let held_old: FxHashSet<u32> = held.iter().map(|h| h.0).collect();
        let mut old_linked: Vec<u32> = Vec::new();
        let mut pair_of: FxHashMap<u32, usize> = FxHashMap::default();
        for (k, &(_, at, _)) in keep.iter().enumerate() {
            if roots[k] == NONE {
                continue;
            }
            let mut stack = vec![at];
            while let Some(c) = stack.pop() {
                let cn = &mut self.nodes[c as usize];
                cn.flags |= flags::DELETED;
                if cn.flags & flags::HARDLINK != 0 {
                    old_linked.push(c);
                    pair_of.insert(c, k);
                }
                if cn.flags & flags::CONTAINER == 0 && !held_old.contains(&c) {
                    let s = cn.first_child as usize;
                    stack.extend_from_slice(&self.children[s..s + cn.child_count as usize]);
                }
            }
        }

        // 5. WSL disks inside keep their interior and their graft, unread folders their content
        let mut moved: FxHashMap<u32, u32> = FxHashMap::default();
        let mut kept = vec![(0u64, 0u64, 0u32, 0u32); src.len()];
        for &(o, n) in disks.iter().chain(&held) {
            let on = self.nodes[o as usize];
            let nn = &mut self.nodes[n as usize];
            (nn.first_child, nn.child_count) = (on.first_child, on.child_count);
            if on.flags & flags::CONTAINER != 0 {
                nn.flags |= flags::CONTAINER | (on.flags & flags::LINKS_BELOW);
                for g in self.grafts.iter_mut().filter(|g| g.container == o) {
                    g.container = n;
                }
                moved.insert(o, n);
                touched.push(n);
            } else {
                // the folder's figures as the tree had them, its own allocation included
                nn.mtime = nn.mtime.max(on.mtime);
                let j = (n - first) as usize;
                (own[j], extra[j], kept[j]) = ((0, 0), 0, (on.size, on.alloc, on.files, on.flags & flags::LINKS_BELOW));
            }
            for i in on.first_child..on.first_child + on.child_count {
                let c = self.children[i as usize];
                self.nodes[c as usize].parent = n;
            }
        }

        // 6. hard links that reach outside the old places
        let mut linked = vec![0u64; keep.len()];
        let mut seen: FxHashSet<u32> = FxHashSet::default();
        let mut claimed: FxHashSet<u32> = FxHashSet::default();
        for &o in &old_linked {
            if seen.contains(&o) {
                continue;
            }
            let ring = self.ring(o);
            seen.extend(ring.iter().copied());
            let outside: Vec<u32> = ring.iter().copied().filter(|&m| self.nodes[m as usize].flags & flags::DELETED == 0).collect();
            if outside.is_empty() {
                continue; // the file lived inside and went with it
            }
            let dup = |t: &Tree, m: u32| t.nodes[m as usize].flags & flags::LINK_DUP != 0;
            let p_out = outside.iter().copied().find(|&m| !dup(self, m));
            let p_in = ring.iter().copied().find(|&m| pair_of.contains_key(&m) && !dup(self, m));
            // the new copies of the links that were inside, with the links they have among themselves
            let mut fresh_m = Vec::new();
            for m in p_in.into_iter().chain(ring.iter().copied().filter(|m| pair_of.contains_key(m))) {
                let Some(&n) = link_match.get(&m) else { continue };
                if claimed.insert(n) {
                    fresh_m.push(n);
                    for x in self.ring(n) {
                        if claimed.insert(x) {
                            fresh_m.push(x);
                        }
                    }
                }
            }
            for &m in &ring {
                if self.nodes[m as usize].flags & flags::DELETED != 0 {
                    self.links.remove(&m);
                    self.nodes[m as usize].flags &= !flags::HARDLINK;
                }
            }
            // a link outside that holds the bytes keeps them, so totals outside stay put
            let primary = if p_out.is_some() {
                p_out
            } else if !fresh_m.is_empty() {
                self.best_link(&fresh_m)
            } else if let (Some(pi), Some(b)) = (p_in, self.best_link(&outside)) {
                // the link that held the bytes is gone: one outside holds them now
                linked[pair_of[&pi]] += self.promote(b, &mut dirty);
                Some(b)
            } else {
                None
            };
            let members: Vec<u32> = outside.into_iter().chain(fresh_m).collect();
            self.set_ring(&members, primary);
        }

        // 7. totals of the copies, bottom-up (a disk inside counts as its file)
        for &(s, e) in &ranges {
            for id in s..e {
                let (sz, al) = own[(id - first) as usize];
                let ex = extra[(id - first) as usize];
                let (ks, ka, kf, kl) = kept[(id - first) as usize];
                let nd = &mut self.nodes[id as usize];
                if nd.is_dir() {
                    (nd.size, nd.alloc, nd.files) = (sz + ks, al + ex + ka, kf);
                    nd.flags = (nd.flags & !flags::LINKS_BELOW) | kl;
                } else {
                    (nd.size, nd.alloc) = (sz, al);
                    nd.files = if nd.flags & flags::VIRTUAL != 0 { 0 } else { 1 };
                }
            }
            for id in (s + 1..e).rev() {
                let nd = self.nodes[id as usize];
                if nd.flags & flags::NO_TOTALS != 0 && nd.flags & flags::LINK_DUP == 0 {
                    continue;
                }
                let pn = &mut self.nodes[nd.parent as usize];
                pn.files = pn.files.saturating_add(nd.files);
                pn.mtime = pn.mtime.max(nd.mtime);
                if nd.flags & (flags::HARDLINK | flags::LINKS_BELOW) != 0 {
                    pn.flags |= flags::LINKS_BELOW;
                }
                if nd.flags & flags::LINK_DUP == 0 {
                    pn.size += nd.size;
                    pn.alloc += nd.alloc;
                }
            }
            for id in s..e {
                if self.nodes[id as usize].is_dir() && self.nodes[id as usize].child_count > 1 {
                    self.sort_children_of(id);
                }
            }
        }

        // 8. into place: the folders above take the difference, up to a disk file
        for (k, &(i, at, _)) in keep.iter().enumerate() {
            let r = roots[k];
            if r == NONE {
                continue;
            }
            let p = self.nodes[at as usize].parent;
            let pn = self.nodes[p as usize];
            let s = pn.first_child as usize;
            if let Some(pos) = self.children[s..s + pn.child_count as usize].iter().position(|&c| c == at) {
                self.children[s + pos] = r;
            }
            let rn = self.nodes[r as usize];
            let (now, was) = (counted(&rn), old_cnt[k]);
            let d = (now.0 as i128 - was.0 as i128, now.1 as i128 - was.1 as i128, now.2 as i128 - was.2 as i128);
            let links = rn.flags & (flags::HARDLINK | flags::LINKS_BELOW) != 0;
            let mut inside = true;
            let mut cur = Some(p);
            while let Some(c) = cur {
                let cn = &mut self.nodes[c as usize];
                if inside {
                    dirty.push(c);
                    if cn.flags & flags::CONTAINER != 0 {
                        inside = false;
                        touched.push(c);
                    } else {
                        cn.size = shift(cn.size, d.0);
                        cn.alloc = shift(cn.alloc, d.1);
                        cn.files = shift(cn.files, d.2);
                        cn.mtime = cn.mtime.max(rn.mtime);
                    }
                }
                if links {
                    cn.flags |= flags::LINKS_BELOW;
                } else if !inside {
                    break;
                }
                cur = self.parent(c);
            }
            res[i] = Some(Spliced { before: before[i], after: rn.alloc, gone: false, unread: unread[k], linked: linked[k] });
        }

        // 9. the unused space of each disk touched, then the order of every folder that changed
        touched.sort_unstable();
        touched.dedup();
        for c in touched {
            let c = moved.get(&c).copied().unwrap_or(c);
            if self.nodes[c as usize].flags & flags::DELETED == 0 {
                self.fit_slack(c);
            }
        }
        dirty.sort_unstable();
        dirty.dedup();
        for c in dirty {
            if self.nodes[c as usize].flags & flags::DELETED == 0 && self.nodes[c as usize].child_count > 1 {
                self.sort_children_of(c);
            }
        }
    }

    /// Total allocated bytes of the root.
    pub fn used(&self) -> u64 {
        self.nodes[self.root as usize].alloc
    }
}

pub struct Ancestors<'a> {
    tree: &'a Tree,
    cur: Option<u32>,
}

impl Iterator for Ancestors<'_> {
    type Item = u32;
    fn next(&mut self) -> Option<u32> {
        let c = self.cur?;
        self.cur = self.tree.parent(c);
        Some(c)
    }
}

/// Checks what every tree keeps true: parents numbered before children,
/// children pointing back, slices sorted, folder file counts adding up.
#[cfg(test)]
pub(crate) fn assert_consistent(t: &Tree) {
    for (i, nd) in t.nodes.iter().enumerate() {
        let id = i as u32;
        assert_eq!(nd.flags & flags::DELETED, 0, "{} deleted", t.path(id));
        assert!(id == t.root || (nd.parent as usize) < i, "{} numbered before its parent", t.path(id));
        assert!(nd.name_off as usize + nd.name_len as usize <= t.names.len());
        let kids = t.children(id);
        for w in kids.windows(2) {
            let (a, b) = (t.node(w[0]), t.node(w[1]));
            assert!((a.alloc, a.size) >= (b.alloc, b.size), "{} not sorted", t.path(id));
        }
        for &c in kids {
            assert_eq!(t.node(c).parent, id, "{} parent", t.path(c));
        }
        if nd.is_dir() {
            let (s, a, f) = kids.iter().map(|&c| counted(t.node(c))).fold((0, 0, 0), |x, y| (x.0 + y.0, x.1 + y.1, x.2 + y.2));
            assert_eq!(nd.files, f, "{} files", t.path(id));
            assert!(nd.alloc >= a && nd.size >= s, "{} totals below its children", t.path(id));
        }
    }
    for g in &t.grafts {
        assert_eq!(g.first_node, g.container + 1);
        assert!(t.node(g.container).flags & flags::CONTAINER != 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Tree {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let a = b.push(root, "a", flags::DIR, 0, 0, 0);
        let bb = b.push(root, "b", flags::DIR, 0, 0, 0);
        let f1 = b.push(a, "x.mp4", 0, 1000, 4096, 10);
        let f2 = b.push(bb, "x-link.mp4", 0, 1000, 4096, 10);
        let _f3 = b.push(bb, "big.iso", 0, 100_000, 102_400, 20);
        b.link_keys.push((f1, 77));
        b.link_keys.push((f2, 77));
        b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() })
    }

    #[test]
    fn a_builder_finds_a_path_before_it_is_finalized() {
        for windows in [true, false] {
            let mut b = TreeBuilder::new(windows);
            let root = b.push(NONE, "Local", flags::DIR, 0, 0, 0);
            b.root = root;
            let other = b.push(root, "Other", flags::DIR, 0, 0, 0);
            b.push(other, "disk", flags::DIR, 0, 0, 0);
            let docker = b.push(root, "Docker", flags::DIR, 0, 0, 0);
            let disk = b.push(docker, "disk", flags::DIR, 0, 0, 0);
            let vhdx = b.push(disk, "docker_data.vhdx", 0, 10, 4096, 0);
            assert_eq!(b.find_path(root, &["Docker", "disk", "docker_data.vhdx"]), Some(vhdx));
            assert_eq!(b.find_path(root, &["Docker", "disk"]), Some(disk));
            assert_eq!(b.find_path(docker, &["disk"]), Some(disk));
            assert_eq!(b.find_path(root, &["docker", "DISK", "docker_data.vhdx"]), windows.then_some(vhdx));
            assert_eq!(b.find_path(root, &["Other", "docker_data.vhdx"]), None);
            assert_eq!(b.find_path(root, &["disk", "docker_data.vhdx"]), None);
            assert_eq!(b.find_path(root, &[]), None);
        }
    }

    #[test]
    fn aggregates_and_links() {
        let t = sample();
        let r = t.root;
        // hard link counted once
        assert_eq!(t.node(r).alloc, 4096 + 102_400);
        assert_eq!(t.node(r).files, 3);
        let kids = t.children(r);
        assert_eq!(t.name(kids[0]), "b");
        let a = t.resolve("C:\\a").unwrap();
        let b = t.resolve("b").unwrap();
        assert_eq!(t.exclusive_alloc(a) + t.exclusive_alloc(b), 102_400);
        assert_eq!(t.exclusive_alloc(r), 4096 + 102_400);
        assert_eq!(t.kind(t.resolve("b\\big.iso").unwrap()), Kind::DiskImage);
        assert_eq!(t.path(t.resolve("b\\big.iso").unwrap()), "C:\\b\\big.iso");
    }

    #[test]
    fn both_names_of_a_link_date_their_folders() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let x = b.push(root, "x", flags::DIR, 0, 0, 1);
        let y = b.push(root, "y", flags::DIR, 0, 0, 1);
        let f1 = b.push(x, "f", 0, 1000, 4096, 50);
        let f2 = b.push(y, "f", 0, 1000, 4096, 50);
        b.link_keys.push((f1, 9));
        b.link_keys.push((f2, 9));
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        for d in ["x", "y"] {
            assert_eq!(t.node(t.resolve(d).unwrap()).mtime, 50, "{d}");
        }
        assert_eq!(t.node(t.root).alloc, 4096);
    }

    #[test]
    fn a_folder_taken_from_a_drive_is_a_tree_of_its_own() {
        let mut t = sample();
        t.add_virtual_child(t.root, "Free space", flags::FREE, 0, 1 << 30);
        let b = t.resolve("b").unwrap();
        let s = t.subtree(b, "b", TreeInfo { root_path: "C:\\b".into(), ..Default::default() });
        assert_eq!(s.name(s.root), "b");
        assert!(s.node(s.root).has(flags::FS_ROOT));
        assert_eq!(s.info.records, 3);
        // the link outside it does not count: the one inside holds the bytes
        assert_eq!(s.node(s.root).alloc, 4096 + 102_400);
        assert_eq!(s.node(s.root).files, 2);
        let iso = s.resolve("C:\\b\\big.iso").unwrap();
        assert_eq!(s.path(iso), "C:\\b\\big.iso");
        assert!(s.resolve("C:\\a").is_none());
    }

    #[test]
    fn remove_promotes_link() {
        let mut t = sample();
        let r = t.root;
        let a = t.resolve("a").unwrap();
        let b = t.resolve("b").unwrap();
        let before = t.node(b).alloc;
        let freed = t.remove_subtree(a);
        // whichever link was primary, the surviving one must now carry the bytes
        assert_eq!(t.node(r).alloc, 4096 + 102_400);
        assert_eq!(t.node(b).alloc, 4096 + 102_400);
        assert!(before <= t.node(b).alloc);
        assert_eq!(freed, 0);
        assert!(t.resolve("a").is_none());
    }

    fn linux_builder() -> TreeBuilder {
        let mut b = TreeBuilder::new(false);
        let r = b.push(NONE, "/", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        let home = b.push(r, "home", flags::DIR, 0, 4096, 0);
        b.push(home, "model.bin", 0, 5000, 8192, 5);
        b
    }

    #[test]
    fn regraft_after_virtual_child() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let d = b.push(root, "wsl", flags::DIR, 0, 0, 0);
        b.push(d, "ext4.vhdx", 0, 1 << 20, 1 << 20, 0);
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let vhdx = t.resolve("wsl\\ext4.vhdx").unwrap();
        let info = crate::codec::HelperInfo { total_bytes: 1 << 30, free_bytes: (1 << 30) - 20480, used_bytes: 20480, ..Default::default() };
        t.graft(vhdx, &crate::wsl::wrap_for_graft(linux_builder(), &info, 1 << 20, "Ubuntu"), "Ubuntu");
        t.add_virtual_child(t.root, "Free space", flags::FREE, 0, 123);
        // re-graft (rescan) must not truncate the root's relocated child slice
        t.graft(vhdx, &crate::wsl::wrap_for_graft(linux_builder(), &info, 1 << 20, "Ubuntu"), "Ubuntu");
        assert!(t.resolve("Free space").is_some());
        let model = t.resolve_from(t.grafts[0].fs_root, &["home", "model.bin"]).unwrap();
        assert_eq!(t.path(model), "\\\\wsl.localhost\\Ubuntu\\home\\model.bin");
        let before = t.used();
        let map = t.renumber();
        assert_eq!(map[0], 0);
        assert_eq!(t.used(), before);
        let model = t.resolve_from(t.grafts[0].fs_root, &["home", "model.bin"]).unwrap();
        assert_eq!(t.path(model), "\\\\wsl.localhost\\Ubuntu\\home\\model.bin");
        assert_eq!(t.graft_of(model).map(|g| g.distro.as_str()), Some("Ubuntu"));
        for (i, nd) in t.nodes.iter().enumerate() {
            assert!(nd.parent == NONE || (nd.parent as usize) < i, "parent order");
        }
    }

    #[test]
    fn deleting_inside_a_graft_keeps_windows_totals() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let d = b.push(root, "wsl", flags::DIR, 0, 0, 0);
        b.push(d, "ext4.vhdx", 0, 1 << 30, 1 << 30, 0);
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let vhdx = t.resolve("wsl\\ext4.vhdx").unwrap();
        let info = crate::codec::HelperInfo { total_bytes: 1 << 40, free_bytes: (1 << 40) - 20480, used_bytes: 20480, ..Default::default() };
        t.graft(vhdx, &crate::wsl::wrap_for_graft(linux_builder(), &info, 0, "Ubuntu"), "Ubuntu");
        let (files, used) = (t.node(t.root).files, t.used());
        let model = t.resolve_from(t.grafts[0].fs_root, &["home", "model.bin"]).unwrap();
        let freed = t.remove_subtree(model);
        assert_eq!(freed, 8192);
        assert_eq!(t.node(t.root).files, files);
        assert_eq!(t.used(), used);
        assert_eq!(t.node(vhdx).alloc, 1 << 30);
        let slack = t.children(vhdx).iter().copied().find(|&c| t.node(c).flags & flags::SLACK != 0).unwrap();
        let before = t.node(slack).alloc;
        t.credit(slack, freed);
        assert_eq!(t.node(slack).alloc, before + freed);
        assert_eq!(t.used(), used);
    }

    #[test]
    fn wsl_paths_resolve() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let d = b.push(root, "wsl", flags::DIR, 0, 0, 0);
        b.push(d, "ext4.vhdx", 0, 1 << 30, 1 << 30, 0);
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let vhdx = t.resolve("C:\\wsl\\ext4.vhdx").unwrap();
        let info = crate::codec::HelperInfo { total_bytes: 1 << 40, free_bytes: (1 << 40) - 20480, used_bytes: 20480, ..Default::default() };
        t.graft(vhdx, &crate::wsl::wrap_for_graft(linux_builder(), &info, 0, "Ubuntu"), "Ubuntu");
        let model = t.resolve_from(t.grafts[0].fs_root, &["home", "model.bin"]).unwrap();
        assert_eq!(t.resolve(&t.path(model)), Some(model));
        assert_eq!(t.resolve("\\\\wsl$\\ubuntu\\home\\model.bin"), Some(model));
        assert_eq!(t.resolve("\\\\wsl.localhost\\Debian\\home"), None);
        // a deleted file leads to the folder it was in
        let home = t.parent(model).unwrap();
        t.remove_subtree(model);
        assert_eq!(t.resolve("\\\\wsl.localhost\\Ubuntu\\home\\model.bin"), None);
        assert_eq!(t.resolve_nearest("\\\\wsl.localhost\\Ubuntu\\home\\model.bin"), home);
        assert_eq!(t.resolve_nearest("C:\\wsl\\gone\\deeper"), t.resolve("C:\\wsl").unwrap());
    }

    #[test]
    fn folder_roots_join_and_resolve_at_boundaries() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "Data", flags::DIR, 0, 0, 0);
        b.root = root;
        let web = b.push(root, "web", flags::DIR, 0, 0, 0);
        b.push(web, "a.bin", 0, 10, 4096, 0);
        let t = b.finalize(TreeInfo { root_path: "C:\\Data".into(), ..Default::default() });
        let a = t.resolve_from(t.root, &["web", "a.bin"]).unwrap();
        assert_eq!(t.path(a), "C:\\Data\\web\\a.bin");
        assert_eq!(t.resolve("C:\\Data\\web\\a.bin"), Some(a));
        assert_eq!(t.resolve("C:\\Data"), Some(t.root));
        // a sibling folder whose name starts the same is not inside this tree
        assert_eq!(t.resolve("C:\\Dataweb\\a.bin"), None);
        assert_eq!(t.resolve("C:\\Database"), None);
        assert_eq!(t.resolve("D:\\Data\\web"), None);
        assert_eq!(t.resolve("web\\a.bin"), Some(a));
        // a folder scan of a WSL share resolves like any folder
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "home", flags::DIR, 0, 0, 0);
        b.root = root;
        b.push(root, "x.txt", 0, 10, 4096, 0);
        let w = b.finalize(TreeInfo { root_path: "\\\\wsl.localhost\\Ubuntu\\home".into(), ..Default::default() });
        let x = w.resolve_from(w.root, &["x.txt"]).unwrap();
        assert_eq!(w.path(x), "\\\\wsl.localhost\\Ubuntu\\home\\x.txt");
        assert_eq!(w.resolve(&w.path(x)), Some(x));
    }

    #[test]
    fn linux_folder_scans_keep_their_place() {
        let mut b = TreeBuilder::new(false);
        let root = b.push(NONE, "backup", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let home = b.push(root, "home", flags::DIR, 0, 0, 0);
        b.push(home, "notes.txt", 0, 10, 4096, 0);
        let t = b.finalize(TreeInfo { linux: true, root_path: "/mnt/backup".into(), ..Default::default() });
        let n = t.resolve_from(t.root, &["home", "notes.txt"]).unwrap();
        assert_eq!(t.path(n), "/mnt/backup/home/notes.txt");
        assert_eq!(t.path(t.root), "/mnt/backup");
        assert_eq!(t.resolve("/mnt/backup/home/notes.txt"), Some(n));
        assert_eq!(t.resolve("/home/notes.txt"), None);
    }

    #[test]
    fn model_blobs_and_dominant_kinds() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let ollama = b.push(root, ".ollama", flags::DIR, 0, 0, 0);
        let models = b.push(ollama, "models", flags::DIR, 0, 0, 0);
        let blobs = b.push(models, "blobs", flags::DIR, 0, 0, 0);
        b.push(blobs, "sha256-0a1b2c", 0, 9 << 30, 9 << 30, 0);
        let hub = b.push(root, "hub", flags::DIR, 0, 0, 0);
        let repo = b.push(hub, "models--org--name", flags::DIR, 0, 0, 0);
        let hblobs = b.push(repo, "blobs", flags::DIR, 0, 0, 0);
        b.push(hblobs, "deadbeef", 0, 1 << 30, 1 << 30, 0);
        let other = b.push(root, "other", flags::DIR, 0, 0, 0);
        let oblobs = b.push(other, "blobs", flags::DIR, 0, 0, 0);
        b.push(oblobs, "deadbeef", 0, 1 << 20, 1 << 20, 0);
        let vids = b.push(root, "vids", flags::DIR, 0, 0, 0);
        b.push(vids, "a.mp4", 0, 3 << 30, 3 << 30, 0);
        for i in 0..5 {
            b.push(vids, &format!("n{i}.txt"), 0, 1 << 20, 1 << 20, 0);
        }
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        assert_eq!(t.kind(t.resolve(".ollama\\models\\blobs\\sha256-0a1b2c").unwrap()), Kind::Model);
        assert_eq!(t.kind(t.resolve("hub\\models--org--name\\blobs\\deadbeef").unwrap()), Kind::Model);
        assert_eq!(t.kind(t.resolve("other\\blobs\\deadbeef").unwrap()), Kind::Other);
        let dom = t.dominant_kinds();
        assert_eq!(Kind::from_u8(dom[t.resolve("vids").unwrap() as usize]), Kind::Video);
        assert_eq!(Kind::from_u8(dom[t.resolve(".ollama").unwrap() as usize]), Kind::Model);
        assert_eq!(Kind::from_u8(dom[t.root as usize]), Kind::Model);
    }

    #[test]
    fn dominant_kinds_sum_the_bytes_below() {
        const MB: u64 = 1 << 20;
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        // each subfolder holds more model than code, the folder more code
        let mix = b.push(root, "mix", flags::DIR, 0, 0, 0);
        for i in 0..3 {
            let s = b.push(mix, &format!("s{i}"), flags::DIR, 0, 0, 0);
            b.push(s, "m.gguf", 0, 100 * MB, 100 * MB, 0);
            b.push(s, "c.py", 0, 90 * MB, 90 * MB, 0);
        }
        b.push(mix, "extra.py", 0, 50 * MB, 50 * MB, 0);
        let d = b.push(root, "wsl", flags::DIR, 0, 0, 0);
        b.push(d, "ext4.vhdx", 0, 2 * MB, 2 * MB, 0);
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let dom = t.dominant_kinds();
        assert_eq!(Kind::from_u8(dom[t.resolve("mix\\s0").unwrap() as usize]), Kind::Model);
        assert_eq!(Kind::from_u8(dom[t.resolve("mix").unwrap() as usize]), Kind::Code);
        assert_eq!(Kind::from_u8(dom[t.root as usize]), Kind::Code);
        // a virtual disk: what its interior holds, and the file's bytes it does not fill
        let vhdx = t.resolve("wsl\\ext4.vhdx").unwrap();
        let mut lb = TreeBuilder::new(false);
        let r = lb.push(NONE, "/", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        lb.root = r;
        let home = lb.push(r, "home", flags::DIR, 0, 0, 0);
        lb.push(home, "w.gguf", 0, 3 * MB / 2, 3 * MB / 2, 0);
        let info = crate::codec::HelperInfo { total_bytes: 1 << 30, free_bytes: (1 << 30) - 3 * MB / 2, used_bytes: 3 * MB / 2, ..Default::default() };
        t.graft(vhdx, &crate::wsl::wrap_for_graft(lb, &info, 2 * MB, "Ubuntu"), "Ubuntu");
        let dom = t.dominant_kinds();
        assert_eq!(Kind::from_u8(dom[vhdx as usize]), Kind::Model);
        let w = t.resolve_from(t.grafts[0].fs_root, &["home", "w.gguf"]).unwrap();
        t.remove_subtree(w);
        let dom = t.dominant_kinds();
        assert_eq!(Kind::from_u8(dom[vhdx as usize]), Kind::DiskImage, "the file keeps its size until compacted");
    }

    #[test]
    fn dominant_ages_by_bytes() {
        let now = 1_000 * 1440;
        let day = |d: u32| now - d * 1440;
        for (d, b) in [(0, 0), (7, 0), (8, 1), (30, 1), (31, 2), (90, 2), (91, 3), (365, 3), (366, 4), (730, 4), (731, 5)] {
            assert_eq!(age_bucket(day(d), now), b, "{d} days");
        }
        assert_eq!(age_bucket(0, now), AGE_UNKNOWN);
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let d = b.push(root, "d", flags::DIR, 0, 0, 0);
        b.push(d, "old.iso", 0, 1 << 30, 1 << 30, day(800));
        b.push(d, "new.txt", 0, 1 << 20, 1 << 20, day(1));
        b.push(root, "empty", flags::DIR, 0, 0, day(40));
        // two subfolders mostly old, but more new bytes in all
        let e = b.push(root, "e", flags::DIR, 0, 0, 0);
        for sub in ["a", "b"] {
            let f = b.push(e, sub, flags::DIR, 0, 0, 0);
            b.push(f, "old.bin", 0, 60 << 20, 60 << 20, day(800));
            b.push(f, "new.bin", 0, 50 << 20, 50 << 20, day(2));
        }
        b.push(e, "new2.bin", 0, 30 << 20, 30 << 20, day(2));
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        t.add_virtual_child(t.root, "Unaccounted space", flags::UNACCOUNTED, 0, 4 << 30);
        let ages = t.dominant_ages(now);
        assert_eq!(ages[t.resolve("e\\a").unwrap() as usize], 5);
        assert_eq!(ages[t.resolve("e").unwrap() as usize], 0, "bytes are summed, not voted");
        // the newest file dates the folder, its bytes do not
        assert_eq!(t.node(t.resolve("d").unwrap()).mtime, day(1));
        assert_eq!(ages[t.resolve("d").unwrap() as usize], 5);
        assert_eq!(ages[t.resolve("d\\new.txt").unwrap() as usize], 0);
        assert_eq!(ages[t.resolve("empty").unwrap() as usize], 2);
        // pseudo nodes have no age and do not outvote real files
        assert_eq!(ages[t.resolve("Unaccounted space").unwrap() as usize], AGE_UNKNOWN);
        assert_eq!(ages[t.root as usize], 5);
    }

    #[test]
    fn breakdown_covers_the_subtree() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let big = b.push(root, "big", flags::DIR, 0, 4096, 0);
        let inner = b.push(big, "inner", flags::DIR, 0, 4096, 0);
        for i in 0..20 {
            b.push(inner, &format!("f{i}.bin"), 0, 1 << 20, 1 << 20, 0);
        }
        b.push(big, "x.iso", 0, 50 << 20, 50 << 20, 0);
        let small = b.push(root, "small", flags::DIR, 0, 4096, 0);
        for i in 0..5 {
            b.push(small, &format!("s{i}.txt"), 0, 1000, 4096, 0);
        }
        b.push(root, "top.mp4", 0, 7 << 20, 7 << 20, 0);
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let r = t.root;
        let check = |p: &[Piece]| {
            let sum: u64 = p.iter().map(|x| x.bytes).sum();
            assert_eq!(sum, t.node(r).alloc);
            // disjoint: no piece lies inside another non-own piece
            for a in p {
                for b in p {
                    if a != b && !b.own && a.node != b.node {
                        assert!(!t.is_ancestor(b.node, a.node), "{} inside {}", t.name(a.node), t.name(b.node));
                    }
                }
            }
        };
        let all = t.breakdown(&[r], usize::MAX, usize::MAX);
        check(&all);
        assert_eq!(all.iter().filter(|p| !p.own).count(), 20 + 1 + 5 + 1);
        // one folder: the root; then the largest one, "big", before "small"
        let one = t.breakdown(&[r], 1, usize::MAX);
        check(&one);
        assert!(one.iter().any(|p| p.node == t.resolve("big").unwrap() && !p.own));
        let two = t.breakdown(&[r], 2, usize::MAX);
        check(&two);
        assert!(two.iter().any(|p| p.node == t.resolve("big\\inner").unwrap()));
        assert!(two.iter().any(|p| p.node == t.resolve("small").unwrap() && !p.own));
        // a folder that would overflow the piece budget stays closed
        let capped = t.breakdown(&[r], usize::MAX, 10);
        check(&capped);
        assert!(capped.len() <= 10, "{}", capped.len());
        assert!(capped.iter().any(|p| p.node == t.resolve("big\\inner").unwrap() && !p.own));
    }

    /// A rescan's result: a root holding each walked builder under its path.
    fn fresh_of(scans: Vec<(&str, TreeBuilder)>) -> Tree {
        let mut b = TreeBuilder::new(true);
        let r = b.push(NONE, "", flags::DIR, 0, 0, 0);
        b.root = r;
        for (p, sub) in scans {
            b.adopt(r, sub, p);
        }
        b.finalize(TreeInfo { label: "rescan".into(), ..Default::default() })
    }

    /// A walked folder: the root has FS_ROOT and nothing of its own.
    fn walked() -> (TreeBuilder, u32) {
        let mut b = TreeBuilder::new(true);
        let r = b.push(NONE, "x", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        (b, r)
    }

    fn at(fresh: &Tree, path: &str) -> Option<u32> {
        fresh.find_child_exact(fresh.root, path)
    }

    fn slack_of(t: &Tree, disk: u32) -> u64 {
        t.children(disk).iter().map(|&c| t.node(c)).filter(|c| c.flags & flags::SLACK != 0).map(|c| c.alloc).sum()
    }

    /// The test machine before and after something changed in `Users\proj`.
    fn machine(after: bool) -> Tree {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let users = b.push(root, "Users", flags::DIR, 0, 4096, 0);
        let proj = b.push(users, "proj", flags::DIR | flags::HIDDEN, 0, 8192, 0);
        let src = b.push(proj, "src", flags::DIR, 0, 4096, 0);
        b.push(src, "a.rs", 0, 5000, 8192, 100);
        if !after {
            b.push(src, "old.rs", 0, 3000, 4096, 90);
        }
        let (sz, al, mt) = if after { (900_000, 901_120, 300) } else { (100_000, 102_400, 50) };
        b.push(proj, "big.bin", 0, sz, al, mt);
        if after {
            b.push(proj, "new.txt", 0, 10, 4096, 400);
        }
        b.push(users, "notes.txt", 0, 300_000, 303_104, 20);
        let other = b.push(root, "other", flags::DIR, 0, 4096, 0);
        b.push(other, "x.iso", 0, 500_000, 503_808, 10);
        b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() })
    }

    #[test]
    fn splice_folder_matches_a_full_scan() {
        let mut t = machine(false);
        let want = machine(true);
        let proj = t.resolve("Users\\proj").unwrap();
        let before = t.node(proj).alloc;
        let (mut w, r) = walked();
        let src = w.push(r, "src", flags::DIR, 0, 0, 0);
        w.push(src, "a.rs", 0, 5000, 8192, 100);
        w.push(r, "big.bin", 0, 900_000, 901_120, 300);
        w.push(r, "new.txt", 0, 10, 4096, 400);
        let fresh = fresh_of(vec![("C:\\Users\\proj", w)]);
        let res = t.splice(&[(&fresh, &[(proj, at(&fresh, "C:\\Users\\proj"))])]);
        let proj = t.resolve("Users\\proj").unwrap();
        assert_eq!(res, vec![Some(Spliced { before, after: want.node(want.resolve("Users\\proj").unwrap()).alloc, ..Default::default() })]);
        assert_consistent(&t);
        assert_eq!(t.nodes.len(), want.nodes.len());
        for id in 0..want.nodes.len() as u32 {
            let p = want.path(id);
            let got = t.resolve(&p).unwrap_or_else(|| panic!("{p} missing"));
            let (a, b) = (t.node(got), want.node(id));
            assert_eq!((a.alloc, a.size, a.files, a.mtime), (b.alloc, b.size, b.files, b.mtime), "{p}");
        }
        assert_eq!((t.name(proj), t.depth(proj)), ("proj", 2));
        assert_eq!(t.node(proj).flags & (flags::HIDDEN | flags::FS_ROOT), flags::HIDDEN);
        assert!(t.resolve("Users\\proj\\src\\old.rs").is_none());
    }

    #[test]
    fn splice_file_resizes_and_resorts() {
        let mut t = machine(false);
        let users = t.resolve("Users").unwrap();
        assert_eq!(t.name(t.children(users)[0]), "notes.txt");
        let (root_alloc, users_alloc) = (t.used(), t.node(users).alloc);
        let big = t.resolve("Users\\proj\\big.bin").unwrap();
        let e = crate::walk::Entry { size: 2_000_000, alloc: 2_002_944, mtime: 60, ..Default::default() };
        let fresh = fresh_of(vec![("C:\\Users\\proj\\big.bin", crate::walk::single(e, "big.bin", true))]);
        let res = t.splice(&[(&fresh, &[(big, at(&fresh, "C:\\Users\\proj\\big.bin"))])]);
        assert_eq!(res[0].map(|r| (r.before, r.after)), Some((102_400, 2_002_944)));
        assert_consistent(&t);
        let users = t.resolve("Users").unwrap();
        assert_eq!(t.name(t.children(users)[0]), "proj");
        assert_eq!(t.node(users).alloc, users_alloc + 2_002_944 - 102_400);
        assert_eq!(t.used(), root_alloc + 2_002_944 - 102_400);
        assert_eq!(t.name(t.children(t.root)[0]), "Users");
        let big = t.resolve("Users\\proj\\big.bin").unwrap();
        assert_eq!((t.node(big).size, t.node(big).mtime, t.node(t.resolve("Users\\proj").unwrap()).mtime), (2_000_000, 60, 100));
        assert_eq!(t.kind(big), Kind::Other);
    }

    #[test]
    fn splice_gone_folder() {
        let mut t = machine(false);
        let proj = t.resolve("Users\\proj").unwrap();
        let (used, files, a) = (t.used(), t.node(t.root).files, t.node(proj).alloc);
        let fresh = fresh_of(vec![]);
        let res = t.splice(&[(&fresh, &[(proj, None)])]);
        assert_eq!(res, vec![Some(Spliced { before: a, after: 0, gone: true, ..Default::default() })]);
        assert_consistent(&t);
        assert!(t.resolve("Users\\proj").is_none());
        assert_eq!(t.used(), used - a);
        assert_eq!(t.node(t.root).files, files - 3);
    }

    /// Windows tree with two WSL disks, each grafted with `linux_builder`.
    fn two_distros() -> Tree {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let d = b.push(root, "wsl", flags::DIR, 0, 0, 0);
        b.push(d, "a.vhdx", 0, 1 << 30, 1 << 30, 0);
        b.push(d, "b.vhdx", 0, 1 << 30, 1 << 30, 0);
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let info = crate::codec::HelperInfo { total_bytes: 1 << 40, free_bytes: (1 << 40) - 20480, used_bytes: 20480, ..Default::default() };
        for (f, d) in [("wsl\\a.vhdx", "A"), ("wsl\\b.vhdx", "B")] {
            let v = t.resolve(f).unwrap();
            t.graft(v, &crate::wsl::wrap_for_graft(linux_builder(), &info, 1 << 30, d), d);
        }
        t
    }

    /// A Linux folder as the helper walks it: own blocks, files.
    fn linux_walked(files: &[(&str, u64, u64)]) -> TreeBuilder {
        let mut b = TreeBuilder::new(false);
        let r = b.push(NONE, "x", flags::DIR | flags::FS_ROOT, 0, 4096, 0);
        b.root = r;
        for &(n, s, a) in files {
            b.push(r, n, 0, s, a, 5);
        }
        b
    }

    #[test]
    fn splice_inside_a_graft_moves_bytes_to_the_disk_slack() {
        let mut t = two_distros();
        let (used, files) = (t.used(), t.node(t.root).files);
        let bv = t.resolve("wsl\\b.vhdx").unwrap();
        let (slack, vhdx) = (slack_of(&t, bv), t.node(bv).alloc);
        let home = t.resolve("\\\\wsl.localhost\\B\\home").unwrap();
        let fresh = fresh_of(vec![("/home", linux_walked(&[("model.bin", 1000, 4096)]))]);
        let res = t.splice(&[(&fresh, &[(home, at(&fresh, "/home"))])]);
        assert_eq!(res[0].map(|r| (r.before, r.after)), Some((4096 + 8192, 4096 + 4096)));
        assert_consistent(&t);
        let bv = t.resolve("wsl\\b.vhdx").unwrap();
        assert_eq!((slack_of(&t, bv), t.node(bv).alloc, t.used(), t.node(t.root).files), (slack + 4096, vhdx, used, files));
        for d in ["A", "B"] {
            let m = t.resolve(&format!("\\\\wsl.localhost\\{d}\\home\\model.bin")).unwrap();
            assert_eq!(t.graft_of(m).map(|g| g.distro.as_str()), Some(d));
            assert_eq!(t.path(m), format!("\\\\wsl.localhost\\{d}\\home\\model.bin"));
            assert!(t.node(m).flags & flags::LINUX != 0);
            assert_eq!(t.node(m).alloc, if d == "A" { 8192 } else { 4096 });
        }
        let a = t.resolve("wsl\\a.vhdx").unwrap();
        assert_eq!(slack_of(&t, a), slack);
        // growing takes from the unused space
        let home = t.resolve("\\\\wsl.localhost\\B\\home").unwrap();
        let fresh = fresh_of(vec![("/home", linux_walked(&[("model.bin", 1000, 4096), ("more.bin", 90_000, 90_112)]))]);
        t.splice(&[(&fresh, &[(home, at(&fresh, "/home"))])]);
        assert_consistent(&t);
        let bv = t.resolve("wsl\\b.vhdx").unwrap();
        assert_eq!((slack_of(&t, bv), t.used()), (slack + 4096 - 90_112, used));
        assert_eq!(t.grafts.iter().find(|g| g.distro == "B").map(|g| g.files), Some(2));
    }

    /// System32 holds a file, the component store a second link to it.
    fn linked_pair() -> Tree {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let win = b.push(root, "Windows", flags::DIR, 0, 0, 0);
        let sys = b.push(win, "System32", flags::DIR, 0, 0, 0);
        let sxs = b.push(win, "WinSxS", flags::DIR, 0, 0, 0);
        let comp = b.push(sxs, "comp", flags::DIR, 0, 0, 0);
        let f1 = b.push(sys, "f.dll", 0, 50_000, 53_248, 10);
        let f2 = b.push(comp, "f.dll", 0, 50_000, 53_248, 10);
        b.push(sys, "g.dll", 0, 9000, 12_288, 10);
        b.link_keys.extend([(f1, 5), (f2, 5)]);
        b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() })
    }

    fn walked_sys(with_f: bool) -> TreeBuilder {
        let (mut w, r) = walked();
        if with_f {
            let f = w.push(r, "f.dll", 0, 50_000, 53_248, 10);
            w.link_keys.push((f, 99));
        }
        w.push(r, "g.dll", 0, 9000, 12_288, 10);
        w
    }

    fn walked_sxs() -> TreeBuilder {
        let (mut w, r) = walked();
        let c = w.push(r, "comp", flags::DIR, 0, 0, 0);
        let f = w.push(c, "f.dll", 0, 50_000, 53_248, 10);
        w.link_keys.push((f, 99));
        w
    }

    fn ring_of(t: &Tree, a: &str, b: &str) -> (u32, u32) {
        let (x, y) = (t.resolve(a).unwrap(), t.resolve(b).unwrap());
        assert_eq!((t.links.get(&x), t.links.get(&y)), (Some(&y), Some(&x)), "{a} and {b} are one file");
        let dup = |n: u32| t.node(n).flags & (flags::HARDLINK | flags::LINK_DUP);
        (dup(x), dup(y))
    }

    #[test]
    fn splice_keeps_hard_links_to_outside() {
        const SYS: &str = "Windows\\System32\\f.dll";
        const SXS: &str = "Windows\\WinSxS\\comp\\f.dll";
        let (link, dup) = (flags::HARDLINK, flags::HARDLINK | flags::LINK_DUP);
        // (a) the component store's link, rescanned: still a second name of the System32 file
        let mut t = linked_pair();
        let (used, sxs_alloc) = (t.used(), t.node(t.resolve("Windows\\WinSxS").unwrap()).alloc);
        let fresh = fresh_of(vec![("C:\\Windows\\WinSxS", walked_sxs())]);
        let res = t.splice(&[(&fresh, &[(t.resolve("Windows\\WinSxS").unwrap(), at(&fresh, "C:\\Windows\\WinSxS"))])]);
        assert_eq!(res[0].map(|r| (r.before, r.after)), Some((sxs_alloc, sxs_alloc)));
        assert_consistent(&t);
        assert_eq!(t.used(), used);
        assert_eq!(ring_of(&t, SYS, SXS), (link, dup));
        assert!(t.node(t.resolve("Windows\\WinSxS").unwrap()).flags & flags::LINKS_BELOW != 0);
        // (b) the link holding the bytes, rescanned and still there: it keeps them
        let mut t = linked_pair();
        let fresh = fresh_of(vec![("C:\\Windows\\System32", walked_sys(true))]);
        t.splice(&[(&fresh, &[(t.resolve("Windows\\System32").unwrap(), at(&fresh, "C:\\Windows\\System32"))])]);
        assert_consistent(&t);
        assert_eq!(t.used(), used);
        assert_eq!(ring_of(&t, SYS, SXS), (link, dup));
        // (c) the link holding the bytes is gone: the one outside holds them now
        let mut t = linked_pair();
        let sys_alloc = t.node(t.resolve("Windows\\System32").unwrap()).alloc;
        let fresh = fresh_of(vec![("C:\\Windows\\System32", walked_sys(false))]);
        let res = t.splice(&[(&fresh, &[(t.resolve("Windows\\System32").unwrap(), at(&fresh, "C:\\Windows\\System32"))])]);
        assert_eq!(res[0], Some(Spliced { before: sys_alloc, after: sys_alloc - 53_248, linked: 53_248, ..Default::default() }));
        assert_consistent(&t);
        assert_eq!(t.used(), used);
        let f = t.resolve(SXS).unwrap();
        assert_eq!((t.node(f).flags & (flags::HARDLINK | flags::LINK_DUP), t.links.get(&f)), (0, None));
        assert_eq!(t.node(t.resolve("Windows\\WinSxS").unwrap()).alloc, sxs_alloc + 53_248);
        // (d) both places in one rescan, and in two: the file counts once, at System32
        for together in [true, false] {
            let mut t = linked_pair();
            let fresh = fresh_of(vec![("C:\\Windows\\System32", walked_sys(true)), ("C:\\Windows\\WinSxS", walked_sxs())]);
            let pairs =
                [(t.resolve("Windows\\System32").unwrap(), at(&fresh, "C:\\Windows\\System32")), (t.resolve("Windows\\WinSxS").unwrap(), at(&fresh, "C:\\Windows\\WinSxS"))];
            let res = if together { t.splice(&[(&fresh, &pairs)]) } else { t.splice(&[(&fresh, &pairs[..1]), (&fresh, &pairs[1..])]) };
            assert!(res.iter().all(|r| r.is_some_and(|r| r.before == r.after)), "{res:?}");
            assert_consistent(&t);
            assert_eq!(t.used(), used, "together: {together}");
            assert_eq!(ring_of(&t, SYS, SXS), (link, dup));
        }
    }

    #[test]
    fn splice_keeps_what_an_unreadable_folder_held() {
        // a folder the walk cannot open keeps its old content: it did not shrink
        let mut t = machine(false);
        let (used, files) = (t.used(), t.node(t.root).files);
        let proj = t.resolve("Users\\proj").unwrap();
        let (proj_alloc, src_alloc) = (t.node(proj).alloc, t.node(t.resolve("Users\\proj\\src").unwrap()).alloc);
        let (mut w, r) = walked();
        w.push(r, "src", flags::DIR | flags::ERROR, 0, 0, 0);
        w.push(r, "big.bin", 0, 100_000, 102_400, 50);
        w.push(r, "new.txt", 0, 10, 4096, 400);
        let fresh = fresh_of(vec![("C:\\Users\\proj", w)]);
        let res = t.splice(&[(&fresh, &[(proj, at(&fresh, "C:\\Users\\proj"))])]);
        assert_eq!(res, vec![Some(Spliced { before: proj_alloc, after: proj_alloc + 4096, unread: 1, ..Default::default() })]);
        assert_consistent(&t);
        assert_eq!((t.used(), t.node(t.root).files), (used + 4096, files + 1));
        let src = t.resolve("Users\\proj\\src").unwrap();
        assert_eq!((t.node(src).alloc, t.node(src).files, t.node(src).mtime), (src_alloc, 2, 100));
        assert_eq!(t.node(src).flags & flags::ERROR, flags::ERROR);
        for p in ["Users\\proj\\src\\a.rs", "Users\\proj\\src\\old.rs"] {
            let f = t.resolve(p).unwrap_or_else(|| panic!("{p}"));
            assert_eq!((t.parent(f), t.depth(f)), (Some(src), 4));
        }
        // a hard link inside it stays one with the name outside
        let mut t = linked_pair();
        let used = t.used();
        let (mut w, r) = walked();
        let sys = w.push(r, "System32", flags::DIR, 0, 0, 0);
        let f = w.push(sys, "f.dll", 0, 50_000, 53_248, 10);
        w.link_keys.push((f, 99));
        w.push(sys, "g.dll", 0, 9000, 12_288, 10);
        let sxs = w.push(r, "WinSxS", flags::DIR, 0, 0, 0);
        w.push(sxs, "comp", flags::DIR | flags::ERROR, 0, 0, 0);
        let fresh = fresh_of(vec![("C:\\Windows", w)]);
        let res = t.splice(&[(&fresh, &[(t.resolve("Windows").unwrap(), at(&fresh, "C:\\Windows"))])]);
        assert!(res[0].is_some_and(|r| r.before == r.after && r.unread == 1), "{res:?}");
        assert_consistent(&t);
        assert_eq!(t.used(), used);
        assert_eq!(ring_of(&t, "Windows\\System32\\f.dll", "Windows\\WinSxS\\comp\\f.dll"), (flags::HARDLINK, flags::HARDLINK | flags::LINK_DUP));
        assert!(t.node(t.resolve("Windows\\WinSxS\\comp").unwrap()).flags & flags::LINKS_BELOW != 0);
    }

    #[test]
    fn a_second_name_that_is_gone_frees_nothing() {
        let mut t = linked_pair();
        let used = t.used();
        let dup = t.resolve("Windows\\WinSxS\\comp\\f.dll").unwrap();
        assert!(t.node(dup).flags & flags::LINK_DUP != 0);
        let fresh = fresh_of(vec![]);
        let res = t.splice(&[(&fresh, &[(dup, None)])]);
        assert_eq!(res, vec![Some(Spliced { before: 53_248, gone: true, linked: 53_248, ..Default::default() })]);
        assert_consistent(&t);
        assert_eq!(t.used(), used);
        let f = t.resolve("Windows\\System32\\f.dll").unwrap();
        assert_eq!((t.links.get(&f), t.node(f).flags & flags::LINK_DUP, t.node(f).alloc), (None, 0, 53_248));
    }

    #[test]
    fn splice_keeps_folders_own_allocation() {
        let mut t = machine(false);
        let used = t.used();
        let proj = t.resolve("Users\\proj").unwrap();
        let (mut w, r) = walked();
        let src = w.push(r, "src", flags::DIR, 0, 0, 0);
        w.push(src, "a.rs", 0, 5000, 8192, 100);
        w.push(src, "old.rs", 0, 3000, 4096, 90);
        w.push(r, "big.bin", 0, 100_000, 102_400, 50);
        let fresh = fresh_of(vec![("C:\\Users\\proj", w)]);
        let res = t.splice(&[(&fresh, &[(proj, at(&fresh, "C:\\Users\\proj"))])]);
        let r = res[0].unwrap();
        assert_eq!((r.before, r.unread), (r.after, 0));
        assert_eq!(t.used(), used);
        assert_eq!(t.node(t.resolve("Users\\proj\\src").unwrap()).alloc, 4096 + 8192 + 4096);
    }

    #[test]
    fn splice_keeps_alloc_of_untouched_files() {
        let tree = |fl: u32, alloc: u64| {
            let mut b = TreeBuilder::new(true);
            let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
            b.root = root;
            let d = b.push(root, "Games", flags::DIR, 0, 0, 0);
            b.push(d, "game.pak", fl, 1_000_000, alloc, 70);
            b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() })
        };
        // the MFT counts the compressed stream (30 %), the folder listing something else
        let wof = flags::WOF | flags::COMPRESSED | flags::REPARSE;
        let fresh_with = |fl: u32| {
            let (mut w, r) = walked();
            w.push(r, "game.pak", fl, 1_000_000, 1_003_520, 70);
            fresh_of(vec![("C:\\Games", w)])
        };
        let mut t = tree(wof, 303_104);
        let fresh = fresh_with(wof);
        let res = t.splice(&[(&fresh, &[(t.resolve("Games").unwrap(), at(&fresh, "C:\\Games"))])]);
        assert_eq!(res[0].map(|r| (r.before, r.after)), Some((303_104, 303_104)));
        // newly compressed: the fresh figure counts
        let mut t = tree(0, 1_003_520);
        let mut e = crate::walk::Entry { flags: wof, size: 1_000_000, alloc: 303_104, mtime: 70, ..Default::default() };
        let fresh = fresh_of(vec![("C:\\Games\\game.pak", crate::walk::single(e, "x", true))]);
        let res = t.splice(&[(&fresh, &[(t.resolve("Games\\game.pak").unwrap(), at(&fresh, "C:\\Games\\game.pak"))])]);
        assert_eq!(res[0].map(|r| (r.before, r.after)), Some((1_003_520, 303_104)));
        assert_eq!(t.used(), 303_104);
        assert!(t.node(t.resolve("Games\\game.pak").unwrap()).flags & flags::WOF != 0);
        // same size, time and storage, but sparse: the fresh figure counts
        e.flags = flags::SPARSE;
        let mut t = tree(flags::SPARSE, 1_003_520);
        let fresh = fresh_of(vec![("C:\\Games\\game.pak", crate::walk::single(e, "x", true))]);
        t.splice(&[(&fresh, &[(t.resolve("Games\\game.pak").unwrap(), at(&fresh, "C:\\Games\\game.pak"))])]);
        assert_eq!(t.used(), 303_104);
    }

    /// `C:\wsl\ext4.vhdx` with Ubuntu grafted, and a sibling file.
    fn one_distro() -> Tree {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let d = b.push(root, "wsl", flags::DIR, 0, 4096, 0);
        b.push(d, "ext4.vhdx", 0, 1 << 30, 1 << 30, 7);
        b.push(d, "notes.txt", 0, 100, 4096, 7);
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let v = t.resolve("wsl\\ext4.vhdx").unwrap();
        let info = crate::codec::HelperInfo { total_bytes: 1 << 40, free_bytes: (1 << 40) - 20480, used_bytes: 20480, ..Default::default() };
        t.graft(v, &crate::wsl::wrap_for_graft(linux_builder(), &info, 1 << 30, "Ubuntu"), "Ubuntu");
        t
    }

    #[test]
    fn splice_keeps_a_wsl_disk_inside_a_rescanned_folder() {
        let mut t = one_distro();
        let used = t.used();
        let slack = slack_of(&t, t.resolve("wsl\\ext4.vhdx").unwrap());
        let (mut w, r) = walked();
        w.push(r, "ext4.vhdx", 0, (1 << 30) + (1 << 20), (1 << 30) + (1 << 20), 8);
        w.push(r, "notes.txt", 0, 100, 4096, 7);
        let fresh = fresh_of(vec![("C:\\wsl", w)]);
        let res = t.splice(&[(&fresh, &[(t.resolve("wsl").unwrap(), at(&fresh, "C:\\wsl"))])]);
        assert_eq!(res[0].map(|r| r.after - r.before), Some(1 << 20));
        assert_consistent(&t);
        assert_eq!(t.used(), used + (1 << 20));
        let v = t.resolve("wsl\\ext4.vhdx").unwrap();
        assert_eq!(t.grafts.len(), 1);
        assert_eq!(t.grafts[0].container, v);
        assert!(t.node(v).flags & flags::CONTAINER != 0);
        assert_eq!(slack_of(&t, v), slack + (1 << 20));
        let m = t.resolve("\\\\wsl.localhost\\Ubuntu\\home\\model.bin").unwrap();
        assert_eq!(t.graft_of(m).map(|g| g.distro.as_str()), Some("Ubuntu"));
        assert!(t.is_ancestor(v, m));
        // a place inside the disk and the disk itself, in one rescan: both
        let home = t.resolve("\\\\wsl.localhost\\Ubuntu\\home").unwrap();
        let e = crate::walk::Entry { size: 1 << 29, alloc: 1 << 29, mtime: 9, ..Default::default() };
        let fresh = fresh_of(vec![("C:\\wsl\\ext4.vhdx", crate::walk::single(e, "x", true)), ("/home", linux_walked(&[]))]);
        let res = t.splice(&[(&fresh, &[(v, at(&fresh, "C:\\wsl\\ext4.vhdx")), (home, at(&fresh, "/home"))])]);
        assert!(res.iter().all(|r| r.is_some()), "{res:?}");
        assert_consistent(&t);
        assert!(t.resolve("\\\\wsl.localhost\\Ubuntu\\home\\model.bin").is_none());
        let v = t.resolve("wsl\\ext4.vhdx").unwrap();
        let interior: u64 = t.children(v).iter().map(|&c| t.node(c)).filter(|c| c.flags & flags::SLACK == 0).map(|c| c.alloc).sum();
        assert_eq!(slack_of(&t, v), (1 << 29) - interior);
    }

    #[test]
    fn restat_of_a_compacted_disk_shrinks_its_slack() {
        let mut t = one_distro();
        let used = t.used();
        let v = t.resolve("wsl\\ext4.vhdx").unwrap();
        let (slack, live) = (slack_of(&t, v), t.nodes.iter().filter(|n| n.flags & flags::DELETED == 0).count());
        let e = crate::walk::Entry { size: 700 << 20, alloc: 700 << 20, mtime: 9, ..Default::default() };
        let fresh = fresh_of(vec![("C:\\wsl\\ext4.vhdx", crate::walk::single(e, "x", true))]);
        let res = t.splice(&[(&fresh, &[(v, at(&fresh, "C:\\wsl\\ext4.vhdx"))])]);
        let shrink = (1 << 30) - (700 << 20);
        assert_eq!(res[0], Some(Spliced { before: 1 << 30, after: 700 << 20, ..Default::default() }));
        assert_consistent(&t);
        let v = t.resolve("wsl\\ext4.vhdx").unwrap();
        assert_eq!((slack_of(&t, v), t.used(), t.nodes.len()), (slack - shrink, used - shrink, live));
        assert_eq!(t.node(v).mtime, 9);
        let m = t.resolve("\\\\wsl.localhost\\Ubuntu\\home\\model.bin").unwrap();
        assert_eq!((t.node(m).alloc, t.graft_of(m).map(|g| g.container)), (8192, Some(v)));
    }

    #[test]
    fn not_rescannable() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        b.push(root, "$MFT", flags::SYSTEM | flags::HIDDEN, 1 << 20, 1 << 20, 0);
        let ext = b.push(root, "$Extend", flags::DIR, 0, 0, 0);
        b.push(ext, "$UsnJrnl", 0, 1 << 20, 1 << 20, 0);
        let bin = b.push(root, "$Recycle.Bin", flags::DIR, 0, 0, 0);
        b.push(bin, "$R0.zip", 0, 1 << 20, 1 << 20, 0);
        let orph = b.push(root, "$Orphaned files", flags::DIR | flags::VIRTUAL | flags::ORPHANS, 0, 0, 0);
        b.push(orph, "lost.bin", 0, 1 << 20, 1 << 20, 0);
        let bad = b.push(root, "bad\u{FFFD}name", flags::DIR, 0, 0, 0);
        b.push(bad, "inside.txt", 0, 10, 4096, 0);
        let d = b.push(root, "wsl", flags::DIR, 0, 0, 0);
        b.push(d, "ext4.vhdx", 0, 1 << 30, 1 << 30, 0);
        b.push(d, "mnt", flags::DIR | flags::MOUNT, 0, 0, 0);
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let v = t.resolve("wsl\\ext4.vhdx").unwrap();
        let mut lb = linux_builder();
        let r = lb.root;
        lb.push(r, "back\\slash", 0, 10, 4096, 0);
        let info = crate::codec::HelperInfo { total_bytes: 1 << 40, free_bytes: (1 << 40) - 20480, used_bytes: 20480, ..Default::default() };
        t.graft(v, &crate::wsl::wrap_for_graft(lb, &info, 1 << 30, "Ubuntu"), "Ubuntu");
        let slack = t.children(v).iter().copied().find(|&c| t.node(c).flags & flags::SLACK != 0).unwrap();
        let fs_root = t.grafts[0].fs_root;
        let back = t.resolve_from(fs_root, &["back\\slash"]).unwrap();
        for (n, ok) in [
            (t.root, false),
            (fs_root, false),
            (slack, false),
            (back, false),
            (t.resolve("$MFT").unwrap(), false),
            (t.resolve("$Extend").unwrap(), false),
            (t.resolve("$Extend\\$UsnJrnl").unwrap(), false),
            (t.resolve("$Orphaned files\\lost.bin").unwrap(), false),
            (t.resolve("bad\u{FFFD}name\\inside.txt").unwrap(), false),
            (t.resolve("wsl\\mnt").unwrap(), false),
            (t.resolve("$Recycle.Bin\\$R0.zip").unwrap(), true),
            (v, true),
            (t.resolve("\\\\wsl.localhost\\Ubuntu\\home\\model.bin").unwrap(), true),
            (t.resolve("wsl").unwrap(), true),
        ] {
            assert_eq!(t.rescannable(n), ok, "{}", t.path(n));
        }
        // and a splice leaves such places alone
        let fresh = fresh_of(vec![]);
        let (used, mft) = (t.used(), t.resolve("$MFT").unwrap());
        assert_eq!(t.splice(&[(&fresh, &[(mft, None), (t.root, None)])]), vec![None, None]);
        assert_eq!(t.used(), used);
    }

    #[test]
    fn nested_and_unreadable_places_are_left_out() {
        let mut t = machine(false);
        let used = t.used();
        let users = t.resolve("Users").unwrap();
        let proj = t.resolve("Users\\proj").unwrap();
        let (mut w, r) = walked();
        w.push(r, "notes.txt", 0, 300_000, 303_104, 20);
        let mut gone = TreeBuilder::new(true);
        gone.root = gone.push(NONE, "x", flags::DIR | flags::FS_ROOT | flags::ERROR, 0, 0, 0);
        let fresh = fresh_of(vec![("C:\\Users", w), ("C:\\other", gone)]);
        let res = t.splice(&[(&fresh, &[(proj, None), (users, at(&fresh, "C:\\Users")), (t.resolve("other").unwrap(), at(&fresh, "C:\\other"))])]);
        assert_eq!(res[0], None);
        assert_eq!(res[2], None);
        assert_consistent(&t);
        assert!(t.resolve("Users\\proj").is_none());
        assert!(t.resolve("other\\x.iso").is_some());
        assert_eq!(t.used(), used - 126_976);
    }
}
