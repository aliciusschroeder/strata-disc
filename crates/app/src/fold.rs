//! Folding in the tree table: folders smaller than a size and the files of a
//! folder holding many go into one row per folder, "N items" with their
//! total, which opens like a folder.

use crate::state::{Settings, Sort};
use rustc_hash::FxHashSet;
use std::cmp::Ordering;
use strata_core::tree::{flags, Tree};

/// What the tree table folds; zero turns a part off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Fold {
    /// Folders smaller than this many bytes on disk.
    pub min_dir: u64,
    /// The files of a folder holding more than this many.
    pub max_files: u32,
}

impl Fold {
    pub fn of(s: &Settings) -> Fold {
        Fold {
            min_dir: if s.tree_fold_dirs { (s.tree_fold_dir_mb.max(0.0) * (1u64 << 20) as f64) as u64 } else { 0 },
            max_files: if s.tree_fold_files { s.tree_fold_files_over } else { 0 },
        }
    }

    pub fn off(&self) -> bool {
        self.min_dir == 0 && self.max_files == 0
    }
}

/// A folded row: what it holds, as its columns show it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sum {
    pub dirs: u32,
    pub files: u32,
    pub alloc: u64,
    /// Files in them, those inside the folders included.
    pub file_count: u64,
    /// The newest modification in them.
    pub mtime: u32,
}

impl Sum {
    pub fn items(&self) -> u32 {
        self.dirs + self.files
    }
}

/// Free space, the unaccounted rows, WSL disks and file system roots always
/// show: they are the reason to look, not the noise.
fn foldable(t: &Tree, c: u32) -> bool {
    t.node(c).flags & (flags::VIRTUAL | flags::FREE | flags::CONTAINER | flags::FS_ROOT | flags::DELETED) == 0
}

fn is_file(t: &Tree, c: u32) -> bool {
    let nd = t.node(c);
    !nd.is_dir() && nd.child_count == 0
}

/// Which of `kids` (the children of one folder) go into its folded row. A
/// row of one would hide it for nothing, so then none do.
pub fn folded(t: &Tree, kids: &[u32], f: Fold) -> Vec<bool> {
    let mut out = vec![false; kids.len()];
    if f.off() {
        return out;
    }
    let files = if f.max_files > 0 { kids.iter().filter(|&&c| foldable(t, c) && is_file(t, c)).count() } else { 0 };
    let fold_files = f.max_files > 0 && files > f.max_files as usize;
    let mut n = 0;
    for (o, &c) in out.iter_mut().zip(kids) {
        if !foldable(t, c) {
            continue;
        }
        let nd = t.node(c);
        *o = if nd.is_dir() { f.min_dir > 0 && nd.alloc < f.min_dir } else { fold_files && is_file(t, c) };
        n += *o as usize;
    }
    if n < 2 {
        out.iter_mut().for_each(|o| *o = false);
    }
    out
}

/// Whether `n` sits in its folder's folded row.
pub fn is_folded(t: &Tree, n: u32, f: Fold) -> bool {
    if f.off() {
        return false;
    }
    let Some(p) = t.parent(n) else { return false };
    let kids = live_kids(t, p);
    let Some(i) = kids.iter().position(|&c| c == n) else { return false };
    folded(t, &kids, f)[i]
}

pub fn live_kids(t: &Tree, n: u32) -> Vec<u32> {
    t.children(n).iter().copied().filter(|&c| t.node(c).flags & flags::DELETED == 0).collect()
}

pub fn sum(t: &Tree, members: &[u32]) -> Sum {
    let mut s = Sum::default();
    for &c in members {
        let nd = t.node(c);
        if nd.is_dir() {
            s.dirs += 1;
        } else {
            s.files += 1;
        }
        s.alloc += nd.alloc;
        s.file_count += nd.files as u64;
        s.mtime = s.mtime.max(nd.mtime);
    }
    s
}

/// A row of the tree table: a node, or (`fold`) the folded row of folder `n`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub n: u32,
    pub depth: u16,
    pub fold: bool,
}

impl Row {
    pub fn node(n: u32, depth: u16) -> Row {
        Row { n, depth, fold: false }
    }
}

/// The rows past which the table stops.
const MAX_ROWS: usize = 2_000_000;

/// The rows of the tree table: the open folders' children in `sort` order,
/// each folder's folded ones in one row placed by the same order (last by
/// name), listed under it when it is in `open`. Also returns the sums of
/// the folded rows, by folder.
pub fn build_rows(t: &Tree, expanded: &FxHashSet<u32>, open: &FxHashSet<u32>, sort: Sort, asc: bool, f: Fold) -> (Vec<Row>, rustc_hash::FxHashMap<u32, Sum>) {
    enum Item {
        Node(u32),
        Fold(Sum),
    }
    let key = |it: &Item| -> (u64, u32, u32) {
        match it {
            Item::Node(c) => {
                let nd = t.node(*c);
                (nd.alloc, nd.files, nd.mtime)
            }
            Item::Fold(s) => (s.alloc, s.file_count.min(u32::MAX as u64) as u32, s.mtime),
        }
    };
    let order = |items: &mut Vec<Item>| {
        match sort {
            // the tree keeps children largest first
            Sort::Size => items.sort_by(|a, b| key(b).0.cmp(&key(a).0)),
            Sort::Name => items.sort_by(|a, b| match (a, b) {
                (Item::Node(a), Item::Node(b)) => cmp_ci(t.name_bytes(*a), t.name_bytes(*b)),
                (Item::Fold(_), _) => Ordering::Greater,
                (_, Item::Fold(_)) => Ordering::Less,
            }),
            Sort::Files => items.sort_by(|a, b| key(b).1.cmp(&key(a).1)),
            Sort::Modified => items.sort_by(|a, b| key(b).2.cmp(&key(a).2)),
        }
        // each column starts in its natural order: A→Z, largest, most files, newest
        if asc {
            items.reverse();
        }
    };
    let mut rows = Vec::new();
    let mut sums = rustc_hash::FxHashMap::default();
    let mut stack: Vec<Row> = vec![Row::node(t.root, 0)];
    while let Some(r) = stack.pop() {
        rows.push(r);
        if rows.len() > MAX_ROWS {
            break;
        }
        let open_here = if r.fold { open.contains(&r.n) } else { expanded.contains(&r.n) };
        if !open_here {
            continue;
        }
        let kids = live_kids(t, r.n);
        let fold = folded(t, &kids, f);
        let mut items: Vec<Item>;
        if r.fold {
            items = kids.iter().zip(&fold).filter(|x| *x.1).map(|x| Item::Node(*x.0)).collect();
        } else {
            items = kids.iter().zip(&fold).filter(|x| !*x.1).map(|x| Item::Node(*x.0)).collect();
            let members: Vec<u32> = kids.iter().zip(&fold).filter(|x| *x.1).map(|x| *x.0).collect();
            if !members.is_empty() {
                let s = sum(t, &members);
                sums.insert(r.n, s);
                items.push(Item::Fold(s));
            }
        }
        order(&mut items);
        for it in items.iter().rev() {
            stack.push(match it {
                Item::Node(c) => Row::node(*c, r.depth + 1),
                Item::Fold(_) => Row { n: r.n, depth: r.depth + 1, fold: true },
            });
        }
    }
    (rows, sums)
}

/// Case-insensitive byte order without allocating.
fn cmp_ci(a: &[u8], b: &[u8]) -> Ordering {
    for (x, y) in a.iter().zip(b.iter()) {
        let o = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
        if o != Ordering::Equal {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

/// Which nodes sit in their folder's folded row, worked out once per folder.
pub struct Memo<'a> {
    t: &'a Tree,
    f: Fold,
    by_dir: rustc_hash::FxHashMap<u32, FxHashSet<u32>>,
}

impl<'a> Memo<'a> {
    pub fn new(t: &'a Tree, f: Fold) -> Self {
        Memo { t, f, by_dir: Default::default() }
    }

    pub fn is_folded(&mut self, n: u32) -> bool {
        let (t, f) = (self.t, self.f);
        if f.off() {
            return false;
        }
        let Some(p) = t.parent(n) else { return false };
        self.by_dir
            .entry(p)
            .or_insert_with(|| {
                let kids = live_kids(t, p);
                let fold = folded(t, &kids, f);
                kids.into_iter().zip(fold).filter(|x| x.1).map(|x| x.0).collect()
            })
            .contains(&n)
    }
}

/// The row showing `n` with the folders in `expanded` and the folded rows of
/// the folders in `open` open: `n`, its highest collapsed ancestor, or the
/// folder whose closed folded row holds it (or one of its ancestors).
pub fn shown_row(t: &Tree, expanded: &FxHashSet<u32>, open: &FxHashSet<u32>, memo: &mut Memo, n: u32) -> u32 {
    let mut path: Vec<u32> = t.ancestors(n).collect();
    path.reverse();
    path.push(n);
    for i in 0..path.len() {
        let x = path[i];
        if i > 0 && !open.contains(&path[i - 1]) && memo.is_folded(x) {
            return path[i - 1];
        }
        if x != n && !expanded.contains(&x) {
            return x;
        }
    }
    n
}

/// Opens the folded rows on the way to `n` (as revealing it expands the
/// folders around it). Returns whether one opened.
pub fn open_to(t: &Tree, open: &mut FxHashSet<u32>, f: Fold, n: u32) -> bool {
    if f.off() {
        return false;
    }
    let mut grew = false;
    let mut x = n;
    while let Some(p) = t.parent(x) {
        if !open.contains(&p) && is_folded(t, x, f) {
            open.insert(p);
            grew = true;
        }
        x = p;
    }
    grew
}

#[cfg(test)]
mod tests {
    use super::*;
    use strata_core::tree::{TreeBuilder, TreeInfo, NONE};

    const MB: u64 = 1 << 20;

    fn set(v: &[u32]) -> FxHashSet<u32> {
        v.iter().copied().collect()
    }

    /// C:\ with big (5 MB), small1 (10 KB), small2 (20 KB), many (30 files
    /// of 1 KB and one of 3 MB), and a 2 MB file.
    fn tree() -> Tree {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let big = b.push(root, "big", flags::DIR, 0, 0, 0);
        b.push(big, "x", 0, 5 * MB, 5 * MB, 10);
        let s1 = b.push(root, "small1", flags::DIR, 0, 0, 0);
        b.push(s1, "a", 0, 10 << 10, 10 << 10, 50);
        let s2 = b.push(root, "small2", flags::DIR, 0, 0, 0);
        b.push(s2, "a", 0, 20 << 10, 20 << 10, 70);
        let many = b.push(root, "many", flags::DIR, 0, 0, 0);
        for i in 0..30 {
            b.push(many, &format!("f{i:02}"), 0, 1 << 10, 1 << 10, i);
        }
        b.push(many, "huge", 0, 3 * MB, 3 * MB, 5);
        b.push(root, "top.bin", 0, 2 * MB, 2 * MB, 0);
        b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() })
    }

    fn id(t: &Tree, p: &str) -> u32 {
        t.resolve(&format!("C:\\{p}")).unwrap()
    }

    fn names(t: &Tree, rows: &[Row]) -> Vec<String> {
        rows.iter().map(|r| if r.fold { format!("[{}]", t.name(r.n)) } else { t.name(r.n).to_string() }).collect()
    }

    #[test]
    fn small_folders_and_crowded_files_fold_into_one_row() {
        let t = tree();
        let f = Fold { min_dir: MB, max_files: 0 };
        let exp: FxHashSet<u32> = set(&[t.root]);
        let (rows, sums) = build_rows(&t, &exp, &FxHashSet::default(), Sort::Size, false, f);
        assert_eq!(names(&t, &rows), ["C:", "big", "many", "top.bin", "[C:]"]);
        let s = sums[&t.root];
        assert_eq!((s.dirs, s.files, s.alloc, s.file_count, s.mtime), (2, 0, 30 << 10, 2, 70));
        // opened, its folders list under it, and open like any other
        let exp: FxHashSet<u32> = set(&[t.root, id(&t, "small2")]);
        let (rows, _) = build_rows(&t, &exp, &set(&[t.root]), Sort::Size, false, f);
        assert_eq!(names(&t, &rows), ["C:", "big", "many", "top.bin", "[C:]", "small2", "a", "small1"]);
        assert_eq!(rows[5].depth, 2);
        assert_eq!(rows[6].depth, 3);

        // 31 files over 20: all of them fold, sorted by their total among the others
        let f = Fold { min_dir: 0, max_files: 20 };
        let exp: FxHashSet<u32> = set(&[t.root, id(&t, "many")]);
        let (rows, sums) = build_rows(&t, &exp, &FxHashSet::default(), Sort::Size, false, f);
        assert_eq!(names(&t, &rows), ["C:", "big", "many", "[many]", "top.bin", "small2", "small1"]);
        assert_eq!(sums[&id(&t, "many")].files, 31);
        // by name the folded row comes last, and first in reverse
        let (rows, _) = build_rows(&t, &exp, &FxHashSet::default(), Sort::Name, false, f);
        assert_eq!(names(&t, &rows), ["C:", "big", "many", "[many]", "small1", "small2", "top.bin"]);
        let (rows, _) = build_rows(&t, &exp, &FxHashSet::default(), Sort::Name, true, f);
        assert_eq!(names(&t, &rows)[..4], ["C:", "top.bin", "small2", "small1"]);
        assert_eq!(names(&t, &rows)[4..6], ["many", "[many]"]);
        // at the limit nothing folds
        let (rows, _) = build_rows(&t, &exp, &FxHashSet::default(), Sort::Size, false, Fold { min_dir: 0, max_files: 31 });
        assert_eq!(rows.len(), 6 + 31);
        assert!(rows.iter().all(|r| !r.fold));
    }

    #[test]
    fn one_item_alone_does_not_fold() {
        let t = tree();
        let f = Fold { min_dir: 15 << 10, max_files: 0 };
        let kids = live_kids(&t, t.root);
        assert!(folded(&t, &kids, f).iter().all(|x| !x));
        assert!(!is_folded(&t, id(&t, "small1"), f));
        assert!(is_folded(&t, id(&t, "small1"), Fold { min_dir: MB, max_files: 0 }));
        assert!(!is_folded(&t, id(&t, "small1"), Fold::default()));
    }

    #[test]
    fn revealing_opens_the_folded_rows_on_the_way() {
        let t = tree();
        let f = Fold { min_dir: MB, max_files: 20 };
        let exp: FxHashSet<u32> = set(&[t.root, id(&t, "small1"), id(&t, "many")]);
        let n = id(&t, "small1\\a");
        let mut open = FxHashSet::default();
        assert_eq!(shown_row(&t, &exp, &open, &mut Memo::new(&t, f), n), t.root);
        assert_eq!(shown_row(&t, &exp, &open, &mut Memo::new(&t, f), id(&t, "many\\f03")), id(&t, "many"));
        assert_eq!(shown_row(&t, &exp, &open, &mut Memo::new(&t, f), id(&t, "big\\x")), id(&t, "big"));
        assert!(open_to(&t, &mut open, f, n));
        assert_eq!(open, set(&[t.root]));
        assert!(!open_to(&t, &mut open, f, n));
        assert_eq!(shown_row(&t, &exp, &open, &mut Memo::new(&t, f), n), n);
        assert_eq!(shown_row(&t, &set(&[t.root]), &open, &mut Memo::new(&t, f), n), id(&t, "small1"));
    }
}
