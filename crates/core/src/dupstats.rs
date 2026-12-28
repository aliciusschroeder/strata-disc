//! What the duplicate search looked at and what it left out, and why: counted
//! while it runs (`Stats`), exported with the reports (`Figures`), and worked
//! out for one folder afterwards (`Stats::within`). Counts and sizes only.
//!
//! Sizes are logical, as the search compares and reads them: an online-only
//! file takes nothing on the disk.

use crate::dupes::{skipped, DupIndex};
use crate::tree::{flags, Node, Tree};
use rustc_hash::FxHashSet;
use serde::ser::SerializeSeq;
use serde::{Serialize, Serializer};

/// A number of files, folders or groups and their logical bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Tally {
    pub count: u64,
    pub logical: u64,
}

impl Tally {
    #[inline]
    pub fn add(&mut self, count: u64, logical: u64) {
        self.count += count;
        self.logical = self.logical.saturating_add(logical);
    }

    fn sub(&mut self, count: u64, logical: u64) {
        self.count = self.count.saturating_sub(count);
        self.logical = self.logical.saturating_sub(logical);
    }
}

/// Why a file or a folder was not compared. One reason each: the first that applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// In a folder that belongs to the system or to installers.
    SystemFolder,
    Symlink,
    /// A WSL disk that was looked inside: the files in it count on their own.
    VirtualDisk,
    /// A further name of a hard-linked file: its bytes count at the first name.
    HardLink,
    /// Reading it would download or recall it.
    OnlineOnly,
    Sparse,
    SystemFile,
    /// A folder holding something that cannot be compared: links, online-only
    /// or sparse files, folders that could not be read.
    NotComparable,
    /// A folder inside a package folder, a git store or a model store.
    ToolStore,
    TooSmall,
    /// A folder with a single file: that file is compared instead.
    SingleFile,
    /// No other file of this size, or no other folder with the same names and sizes.
    NoMatch,
    /// Its group did not fit in the limit on files.
    FileLimit,
    Unreadable,
}

impl Reason {
    const ALL: [Reason; 14] = [
        Reason::SystemFolder,
        Reason::Symlink,
        Reason::VirtualDisk,
        Reason::HardLink,
        Reason::OnlineOnly,
        Reason::Sparse,
        Reason::SystemFile,
        Reason::NotComparable,
        Reason::ToolStore,
        Reason::TooSmall,
        Reason::SingleFile,
        Reason::NoMatch,
        Reason::FileLimit,
        Reason::Unreadable,
    ];
}

/// What was left out per reason; written as a list of the reasons that occurred.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeftOut([Tally; Reason::ALL.len()]);

impl LeftOut {
    #[inline]
    pub fn add(&mut self, r: Reason, count: u64, logical: u64) {
        self.0[r as usize].add(count, logical);
    }

    pub fn get(&self, r: Reason) -> Tally {
        self.0[r as usize]
    }

    pub fn total(&self) -> Tally {
        let mut sum = Tally::default();
        self.0.iter().for_each(|t| sum.add(t.count, t.logical));
        sum
    }
}

impl Serialize for LeftOut {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Row {
            reason: Reason,
            #[serde(flatten)]
            tally: Tally,
        }
        let mut seq = s.serialize_seq(None)?;
        for reason in Reason::ALL {
            let tally = self.get(reason);
            if tally.count > 0 {
                seq.serialize_element(&Row { reason, tally })?;
            }
        }
        seq.end()
    }
}

/// Choosing the files or the folders to compare: `considered` is what was
/// `compared` plus everything in `left_out`.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Stage {
    /// Smallest size compared (folders: allocated).
    pub min_size: u64,
    /// Most files taken (folders: files inside them).
    pub max_files: u64,
    /// Folders count with the files directly in them; a system folder counts
    /// once, with everything below it.
    pub considered: Tally,
    pub compared: Tally,
    /// Files: those of `compared` that only are as part of a folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compared_in_folders: Option<Tally>,
    pub left_out: LeftOut,
    /// Groups of the same size (folders: the same names and sizes) compared,
    /// and those dropped by `max_files`.
    pub groups: u64,
    pub groups_over_limit: u64,
}

/// Files hashed on Windows or in one distro.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Reads {
    /// "Windows" or the distro.
    pub place: String,
    /// Known from an earlier search.
    pub cached: Tally,
    pub read: Tally,
    pub unreadable: Tally,
}

/// Reading matches in full to confirm them.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Budget {
    pub limit: u64,
    /// Bytes of the files picked for a full read, also when their hash was known already.
    pub used: u64,
    /// Groups left "likely" copies because the rest of the budget was too
    /// small, and the bytes that confirming them would have read.
    pub unverified_groups: Tally,
}

/// Duplicate sets found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Found {
    pub sets: u64,
    /// Allocated bytes of the copies beyond one.
    pub bytes: u64,
}

/// The figures of one search, over the whole tree.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Figures {
    pub files: Stage,
    pub folders: Stage,
    /// Sampled files: every file compared, and the unreadable ones left out.
    pub samples: Vec<Reads>,
    /// Files read in full to confirm a match.
    pub full_reads: Vec<Reads>,
    pub read_budget: Budget,
    pub confirmed: Found,
    pub likely: Found,
}

/// The files of one folder in the search over the whole tree.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Within {
    pub considered: Tally,
    pub compared: Tally,
    pub left_out: LeftOut,
    /// Compared by a sample, but not readable in full to confirm the match.
    pub full_read_failed: Tally,
}

/// The figures of a search and what it takes to tell for any file of the same
/// tree how the search treated it.
#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub figures: Figures,
    /// How long the search took, up to its end or to where it was stopped.
    pub ms: u64,
    pub stopped: bool,
    /// Sizes of the file groups compared, and of those over the limit (one group per size).
    sizes: FxHashSet<u64>,
    sizes_over_limit: FxHashSet<u64>,
    /// The folders compared.
    folders: FxHashSet<u32>,
    /// Files whose sample or whose full read failed.
    unsampled: FxHashSet<u32>,
    unread: FxHashSet<u32>,
}

/// Whether a node is a file on the disk: no folder, no pseudo node (free space, metadata).
#[inline]
pub(crate) fn is_file(nd: &Node) -> bool {
    nd.flags & (flags::DIR | flags::VIRTUAL) == 0
}

/// The logical bytes a file adds, so that all files add up to the tree's total.
#[inline]
pub(crate) fn weight(nd: &Node) -> u64 {
    if nd.flags & (flags::LINK_DUP | flags::CONTAINER) != 0 {
        0
    } else {
        nd.size
    }
}

/// A folder that is not looked into (or a file in its place) with everything below it.
pub(crate) fn whole(nd: &Node) -> (u64, u64) {
    (nd.files as u64, nd.size)
}

/// Why a file is not compared on its own, whatever other files there are.
#[inline]
pub(crate) fn file_reason(nd: &Node, min: u64) -> Option<Reason> {
    const ODD: u32 = flags::SYMLINK | flags::CONTAINER | flags::LINK_DUP | flags::CLOUD | flags::OFFLINE | flags::SPARSE | flags::SYSTEM;
    let f = nd.flags;
    if f & ODD != 0 {
        return Some(if f & flags::SYMLINK != 0 {
            Reason::Symlink
        } else if f & flags::CONTAINER != 0 {
            Reason::VirtualDisk
        } else if f & flags::LINK_DUP != 0 {
            Reason::HardLink
        } else if f & (flags::CLOUD | flags::OFFLINE) != 0 {
            // reading an online-only or offline file would recall it
            Reason::OnlineOnly
        } else if f & flags::SPARSE != 0 {
            Reason::Sparse
        } else {
            Reason::SystemFile
        });
    }
    (nd.size < min).then_some(Reason::TooSmall)
}

fn place(t: &Tree, n: u32) -> &str {
    t.graft_of(n).map_or("Windows", |g| g.distro.as_str())
}

fn reads_of<'a>(v: &'a mut Vec<Reads>, place: &str) -> &'a mut Reads {
    let i = v.iter().position(|r| r.place == place).unwrap_or_else(|| {
        v.push(Reads { place: place.into(), ..Default::default() });
        v.len() - 1
    });
    &mut v[i]
}

/// How the hash of a file was come by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hashed {
    Cached,
    Read,
    Unreadable,
}

impl Stats {
    /// A group of files with the same size, compared or dropped by the limit.
    pub(crate) fn file_group(&mut self, t: &Tree, g: &[u32], fits: bool) {
        let size = t.node(g[0]).size;
        let (n, bytes) = (g.len() as u64, size.saturating_mul(g.len() as u64));
        let s = &mut self.figures.files;
        if fits {
            s.groups += 1;
            s.compared.add(n, bytes);
            self.sizes.insert(size);
        } else {
            s.groups_over_limit += 1;
            s.left_out.add(Reason::FileLimit, n, bytes);
            self.sizes_over_limit.insert(size);
        }
    }

    /// A folder of a group, compared or dropped by the limit (`bytes`: of the files directly in it).
    pub(crate) fn folder_member(&mut self, n: u32, bytes: u64, fits: bool) {
        let s = &mut self.figures.folders;
        if fits {
            s.compared.add(1, bytes);
            self.folders.insert(n);
        } else {
            s.left_out.add(Reason::FileLimit, 1, bytes);
        }
    }

    /// Why a file outside the system folders is not compared on its own.
    fn reason(&self, nd: &Node) -> Option<Reason> {
        file_reason(nd, self.figures.files.min_size).or_else(|| {
            if self.sizes.contains(&nd.size) {
                None
            } else if self.sizes_over_limit.contains(&nd.size) {
                Some(Reason::FileLimit)
            } else {
                Some(Reason::NoMatch)
            }
        })
    }

    /// The samples are taken: files of folder candidates (`extra`, those in no
    /// size group) were compared after all, those without a sample were not.
    pub fn sampled(&mut self, t: &Tree, groups: &[Vec<u32>], extra: &[u32], has: impl Fn(u32) -> bool) {
        let mut in_folders = Tally::default();
        for &n in groups.iter().flatten().filter(|&&n| !has(n)) {
            let w = weight(t.node(n));
            self.figures.files.compared.sub(1, w);
            self.figures.files.left_out.add(Reason::Unreadable, 1, w);
            self.unsampled.insert(n);
        }
        for &n in extra {
            let nd = t.node(n);
            let Some(r) = self.reason(nd) else { continue };
            let w = weight(nd);
            let s = &mut self.figures.files;
            s.left_out.0[r as usize].sub(1, w);
            if has(n) {
                s.compared.add(1, w);
                in_folders.add(1, w);
            } else {
                s.left_out.add(Reason::Unreadable, 1, w);
                self.unsampled.insert(n);
            }
        }
        self.figures.files.compared_in_folders = Some(in_folders);
    }

    /// A file's sample or full hash was asked for.
    pub fn hashed(&mut self, t: &Tree, n: u32, full: bool, how: Hashed) {
        // a file that failed its full read may be asked for again with its folder
        if full && how == Hashed::Unreadable && !self.unread.insert(n) {
            return;
        }
        let v = if full { &mut self.figures.full_reads } else { &mut self.figures.samples };
        let r = reads_of(v, place(t, n));
        let tally = match how {
            Hashed::Cached => &mut r.cached,
            Hashed::Read => &mut r.read,
            Hashed::Unreadable => &mut r.unreadable,
        };
        tally.add(1, t.node(n).size);
    }

    /// The search ended with these sets.
    pub fn found(&mut self, idx: &DupIndex) {
        for s in &idx.sets {
            let of = |i: usize| s.per.get(i).copied().unwrap_or(s.each);
            let all: u64 = (0..s.outside).map(of).sum();
            // a copy inside a duplicate folder is the one that stays
            let kept = if s.outside < s.copies.len() { 0 } else { (0..s.outside).map(of).max().unwrap_or(0) };
            let f = if s.verified { &mut self.figures.confirmed } else { &mut self.figures.likely };
            f.sets += 1;
            f.bytes += all - kept;
        }
    }

    /// How the search over the whole tree treated the files below `scope`;
    /// `t` is the tree that was searched.
    pub fn within(&self, t: &Tree, scope: u32) -> Within {
        let mut out = Within::default();
        let skip = skipped(t);
        if t.ancestors(scope).any(|a| skip.contains(&a)) {
            let (n, bytes) = whole(t.node(scope));
            out.considered.add(n, bytes);
            out.left_out.add(Reason::SystemFolder, n, bytes);
            return out;
        }
        // (node, inside a folder that was compared)
        let mut stack = vec![(scope, t.ancestors(scope).any(|a| self.folders.contains(&a)))];
        while let Some((c, inside)) = stack.pop() {
            let nd = t.node(c);
            if nd.flags & flags::DELETED != 0 {
                continue;
            }
            if skip.contains(&c) {
                let (n, bytes) = whole(nd);
                out.considered.add(n, bytes);
                out.left_out.add(Reason::SystemFolder, n, bytes);
                continue;
            }
            if is_file(nd) {
                let w = weight(nd);
                out.considered.add(1, w);
                let why = if self.unsampled.contains(&c) {
                    Some(Reason::Unreadable)
                } else if inside {
                    None
                } else {
                    self.reason(nd)
                };
                match why {
                    Some(r) => out.left_out.add(r, 1, w),
                    None => out.compared.add(1, w),
                }
                if self.unread.contains(&c) {
                    out.full_read_failed.add(1, w);
                }
            }
            let inside = inside || self.folders.contains(&c);
            stack.extend(t.children(c).iter().map(|&k| (k, inside)));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dupes::tests::{f, win, with_wsl, F, MB};
    use crate::dupes::{by_name_and_size, confirm_folders, folder_files, folder_groups_counted, folders_by_name, index, size_groups_counted};

    /// Files and folders grouped as the search does, every sample there but those of `bad`.
    fn search(t: &Tree, max_files: usize, max_in_folders: usize, bad: &[&str]) -> Stats {
        let mut s = Stats::default();
        let groups = size_groups_counted(t, 32 * MB, max_files, &mut s);
        let folders = folder_groups_counted(t, 32 * MB, max_in_folders, &mut s);
        let extra = folder_files(t, &groups, &folders);
        let bad: Vec<u32> = bad.iter().map(|p| t.resolve(p).unwrap()).collect();
        s.sampled(t, &groups, &extra, |n| !bad.contains(&n));
        s
    }

    /// Considered is compared plus left out, and every file of the tree is considered once.
    fn adds_up(t: &Tree, s: &Stats) {
        for stage in [&s.figures.files, &s.figures.folders] {
            let mut sum = stage.left_out.total();
            sum.add(stage.compared.count, stage.compared.logical);
            assert_eq!(stage.considered, sum, "{stage:?}");
        }
        // (a drive's own count leaves out the files inside its WSL disks)
        let files = t.node(t.root).files as u64 + t.grafts.iter().map(|g| g.files).sum::<u64>();
        assert_eq!(s.figures.files.considered.count, files);
        // the folders of the root add up to the whole when each is reported on
        let mut all = Tally::default();
        let mut compared = Tally::default();
        for &c in t.children(t.root) {
            let w = s.within(t, c);
            let mut sum = w.left_out.total();
            sum.add(w.compared.count, w.compared.logical);
            assert_eq!(w.considered, sum, "{w:?}");
            all.add(w.considered.count, w.considered.logical);
            compared.add(w.compared.count, w.compared.logical);
        }
        assert_eq!((all, compared), (s.figures.files.considered, s.figures.files.compared));
    }

    fn left(s: &LeftOut) -> Vec<(Reason, u64, u64)> {
        Reason::ALL.iter().map(|&r| (r, s.get(r).count, s.get(r).logical / MB)).filter(|x| x.1 > 0).collect()
    }

    fn mixed() -> Vec<F<'static>> {
        vec![
            f("Windows\\a.dll", 50 * MB),
            f("Windows\\System32\\b.dll", 50 * MB),
            f("ProgramData\\c.bin", 40 * MB),
            // two folders alike: x on its own, y only with its folder
            f("A\\x", 64 * MB),
            f("A\\y", MB),
            f("B\\x", 64 * MB),
            f("B\\y", MB),
            ("Cloud\\p.mp4", 64 * MB, flags::CLOUD, 0),
            ("Cloud\\q.mp4", 2 * MB, flags::OFFLINE, 0),
            ("Odd\\sparse.img", 64 * MB, flags::SPARSE, 0),
            ("Odd\\pagefile.sys", 64 * MB, flags::SYSTEM, 0),
            ("Odd\\link", 0, flags::SYMLINK, 0),
            ("Links\\one", 35 * MB, flags::HARDLINK, 0),
            ("Links\\two", 35 * MB, flags::HARDLINK, 0),
            f("Small\\n1.txt", MB),
            f("Small\\n2.txt", MB),
            f("Single\\lone.iso", 90 * MB),
            f("node_modules\\pkg\\m1", 37 * MB),
            f("node_modules\\pkg\\m2", MB),
        ]
    }

    #[test]
    fn what_was_considered_is_what_was_compared_and_left_out() {
        let t = win(&mixed());
        let s = search(&t, 6000, 100_000, &[]);
        adds_up(&t, &s);
        let g = &s.figures;
        assert_eq!(g.files.considered.logical, t.node(t.root).size);
        use Reason::*;
        assert_eq!(
            left(&g.files.left_out),
            [(SystemFolder, 3, 140), (Symlink, 1, 0), (HardLink, 1, 0), (OnlineOnly, 2, 66), (Sparse, 1, 64), (SystemFile, 1, 64), (TooSmall, 3, 3), (NoMatch, 3, 162)]
        );
        // x twice on its own, y twice with its folder
        assert_eq!((g.files.compared.count, g.files.groups, g.files.compared_in_folders), (4, 1, Some(Tally { count: 2, logical: 2 * MB })));
        assert_eq!((g.folders.compared, g.folders.groups), (Tally { count: 2, logical: 130 * MB }, 1));
        assert_eq!(left(&g.folders.left_out), [(SystemFolder, 2, 140), (NotComparable, 3, 229), (ToolStore, 1, 38), (TooSmall, 1, 2), (SingleFile, 1, 90), (NoMatch, 1, 0)]);
    }

    #[test]
    fn wsl_files_count_where_they_are() {
        let t = with_wsl(&mixed(), &[f("usr/lib/big.so", 64 * MB), f("home/sam/x", 64 * MB), f("home/sam/note", MB)]);
        let mut s = search(&t, 6000, 100_000, &[]);
        adds_up(&t, &s);
        let l = &s.figures.files.left_out;
        assert_eq!((l.get(Reason::VirtualDisk).count, l.get(Reason::SystemFolder).count), (1, 4));
        // x is on both sides
        let (linux, windows) = (t.resolve_from(t.grafts[0].fs_root, &["home", "sam", "x"]).unwrap(), t.resolve("A\\x").unwrap());
        for (n, how) in [(linux, Hashed::Unreadable), (windows, Hashed::Read), (t.resolve("B\\x").unwrap(), Hashed::Cached)] {
            s.hashed(&t, n, false, how);
        }
        let one = Tally { count: 1, logical: 64 * MB };
        let want = [Reads { place: "Ubuntu".into(), unreadable: one, ..Default::default() }, Reads { place: "Windows".into(), read: one, cached: one, ..Default::default() }];
        assert_eq!(s.figures.samples, want);
    }

    #[test]
    fn groups_over_the_file_limit_are_counted() {
        let mut files = mixed();
        files.extend([f("L\\big1", 200 * MB), f("L\\big2", 200 * MB), f("L\\big3", 200 * MB)]);
        let t = win(&files);
        // the three big files fit, the pair x does not; nor do the two folders with four files
        let s = search(&t, 4, 3, &[]);
        adds_up(&t, &s);
        let g = &s.figures;
        assert_eq!((g.files.groups, g.files.groups_over_limit, g.files.left_out.get(Reason::FileLimit)), (1, 1, Tally { count: 2, logical: 128 * MB }));
        assert_eq!((g.folders.groups, g.folders.groups_over_limit, g.folders.left_out.get(Reason::FileLimit).count), (0, 1, 2));
        assert_eq!(left(&s.within(&t, t.resolve("A").unwrap()).left_out), [(Reason::TooSmall, 1, 1), (Reason::FileLimit, 1, 64)]);
        // over the limit on its own, but compared with its folder
        let s = search(&t, 4, 4, &[]);
        adds_up(&t, &s);
        assert_eq!((s.figures.files.groups_over_limit, s.figures.files.left_out.get(Reason::FileLimit).count), (1, 0));
        assert_eq!(s.figures.files.compared_in_folders.map(|c| c.count), Some(4));
    }

    #[test]
    fn unreadable_files_are_left_out() {
        let t = win(&mixed());
        let mut s = search(&t, 6000, 100_000, &["A\\x", "B\\y"]);
        adds_up(&t, &s);
        assert_eq!(s.figures.files.left_out.get(Reason::Unreadable), Tally { count: 2, logical: 65 * MB });
        let n = |p: &str| t.resolve(p).unwrap();
        assert_eq!(left(&s.within(&t, n("A")).left_out), [(Reason::Unreadable, 1, 64)]);
        // a full read that failed twice (for the file and for its folder) is one file
        s.hashed(&t, n("B\\x"), true, Hashed::Unreadable);
        s.hashed(&t, n("B\\x"), true, Hashed::Unreadable);
        assert_eq!(s.figures.full_reads[0].unreadable.count, 1);
        assert_eq!((s.within(&t, n("B")).full_read_failed.count, s.within(&t, n("A")).full_read_failed.count), (1, 0));
    }

    #[test]
    fn a_folder_names_why_its_files_were_left_out() {
        let t = win(&mixed());
        let s = search(&t, 6000, 100_000, &[]);
        let of = |p: &str| left(&s.within(&t, t.resolve(p).unwrap()).left_out);
        assert_eq!(of("Small"), [(Reason::TooSmall, 2, 2)]);
        assert_eq!(of("Cloud"), [(Reason::OnlineOnly, 2, 66)]);
        assert_eq!(of("Windows\\System32"), [(Reason::SystemFolder, 1, 50)]);
        assert_eq!(of("Single"), [(Reason::NoMatch, 1, 90)]);
        assert_eq!(of("Single\\lone.iso"), [(Reason::NoMatch, 1, 90)], "a report on one file");
        assert_eq!((of("A"), s.within(&t, t.resolve("A").unwrap()).compared.count), (vec![], 2));
        let js = serde_json::to_value(s.within(&t, t.resolve("Cloud").unwrap())).unwrap();
        assert_eq!(js["left_out"], serde_json::json!([{"reason": "online_only", "count": 2, "logical": 66 * MB}]));
    }

    #[test]
    fn sets_count_the_bytes_beyond_one_copy() {
        let t = win(&[f("A\\x", 64 * MB), f("A\\y", MB), f("B\\x", 64 * MB), f("B\\y", MB), f("C\\x", 64 * MB), f("D\\v", 40 * MB), f("E\\v", 40 * MB)]);
        let mut s = Stats::default();
        let groups = size_groups_counted(&t, 32 * MB, 6000, &mut s);
        let folders = folder_groups_counted(&t, 32 * MB, 100_000, &mut s);
        // A and B, then x in C (its copies in A and B stay with them), then v
        let idx = index(&t, &by_name_and_size(&t, &groups), &confirm_folders(&t, &folders, |_| Some((1, true))));
        s.found(&idx);
        assert_eq!(s.figures.confirmed, Found { sets: 1, bytes: 65 * MB });
        assert_eq!(s.figures.likely, Found { sets: 2, bytes: 104 * MB });
    }

    #[test]
    fn the_demo_adds_up() {
        let (t, _) = crate::demo::build(42);
        let mut s = search(&t, 6000, 100_000, &[]);
        adds_up(&t, &s);
        let mut again = Stats::default();
        let groups = size_groups_counted(&t, 32 * MB, 6000, &mut again);
        let folders = folder_groups_counted(&t, 32 * MB, 100_000, &mut again);
        s.found(&index(&t, &by_name_and_size(&t, &groups), &folders_by_name(&t, &folders)));
        assert!(s.figures.likely.sets > 0 && s.figures.likely.bytes > 0);
    }
}
