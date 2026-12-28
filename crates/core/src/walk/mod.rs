//! Parallel directory walker shared by the Windows fallback scanner and the
//! Linux (WSL) helper. Each directory is read by one task; entries get node
//! ids reserved in bulk, subdirectories are spawned as new tasks.

use crate::diag::{Cause, Unread, EXAMPLES};
use crate::paged::PagedVec;
use crate::tree::{flags, Node, TreeBuilder, NONE};
use parking_lot::Mutex;
use rayon::prelude::*;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

#[cfg(unix)]
pub mod linux;
#[cfg(windows)]
pub mod windows;

#[derive(Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub dirs: AtomicU64,
    pub bytes: AtomicU64,
    pub errors: AtomicU64,
    pub cancel: AtomicBool,
    /// Scanner-specific: total units of work when known (bytes of MFT etc.).
    pub total: AtomicU64,
    pub done: AtomicU64,
    /// The folders `errors` counts, by error; their paths start at the walk's root (see `take_unread`).
    unread: Mutex<Vec<Unread>>,
}

impl Progress {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// The folders that could not be opened since the last call, most frequent
    /// error first, with their paths below `root`, the place walked.
    pub fn take_unread(&self, root: &str) -> Vec<Unread> {
        let mut out = std::mem::take(&mut *self.unread.lock());
        for p in out.iter_mut().flat_map(|u| u.examples.iter_mut()).filter(|p| !p.is_empty()) {
            p.insert_str(0, root.trim_end_matches(['\\', '/']));
        }
        // the root itself
        for p in out.iter_mut().flat_map(|u| u.examples.iter_mut()).filter(|p| p.is_empty()) {
            p.push_str(root);
        }
        out.sort_by_key(|u| (std::cmp::Reverse(u.count), u.cause.code));
        out
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Entry {
    pub name_off: u32,
    pub name_len: u16,
    pub flags: u32,
    pub size: u64,
    pub alloc: u64,
    pub mtime: u32,
    /// Non-zero identity for files that may be hard links.
    pub key: u64,
    pub descend: bool,
    /// What the backend finds a folder by when its name is not enough (an inode number).
    pub id: u64,
}

pub trait Backend: Sync {
    type Dir: Send;
    /// Reads one directory. Names are appended to `names` as UTF-8.
    /// Fails if the directory could not be opened.
    fn read_dir(&self, dir: &Self::Dir, entries: &mut Vec<Entry>, names: &mut Vec<u8>) -> std::io::Result<()>;
    /// The folder `e` (named `name`) that `read_dir` listed in `parent`.
    fn child(&self, parent: &Self::Dir, name: &[u8], e: &Entry) -> Self::Dir;
}

struct Shared {
    nodes: PagedVec<Node>,
    arena_of: PagedVec<u8>,
    next: AtomicU32,
    arenas: Vec<Mutex<Vec<u8>>>,
    keys: Vec<Mutex<Vec<(u32, u64)>>>,
    /// Folders that could not be opened, by error, with a few of their nodes.
    unread: Mutex<Vec<(Unread, Vec<u32>)>>,
}

impl Shared {
    fn failed(&self, id: u32, e: &std::io::Error) {
        let mut all = self.unread.lock();
        let at = all.iter().position(|(u, _)| u.same(e.raw_os_error(), || e.to_string())).unwrap_or_else(|| {
            all.push((Unread { cause: Cause::from(e), ..Default::default() }, Vec::new()));
            all.len() - 1
        });
        let (u, nodes) = &mut all[at];
        u.count += 1;
        if nodes.len() < EXAMPLES {
            nodes.push(id);
        }
    }
}

/// The path of node `id` from the root of a finished walk, with a separator
/// before each name; empty for the root.
fn below_root(nodes: &[Node], names: &[u8], mut id: u32, sep: char) -> String {
    let mut parts = Vec::new();
    while nodes[id as usize].parent != NONE {
        let n = &nodes[id as usize];
        parts.push(String::from_utf8_lossy(&names[n.name_off as usize..n.name_off as usize + n.name_len as usize]));
        id = n.parent;
    }
    parts.iter().rev().fold(String::new(), |p, n| p + sep.encode_utf8(&mut [0; 4]) + n)
}

thread_local! {
    static SCRATCH: RefCell<(Vec<Entry>, Vec<u8>)> = RefCell::new((Vec::with_capacity(256), Vec::with_capacity(8192)));
}

/// One entry read on its own (a file scanned again by itself) as a one-node
/// builder, ready to `adopt` or finalize.
pub fn single(e: Entry, name: &str, windows: bool) -> TreeBuilder {
    let mut b = TreeBuilder::new(windows);
    let id = b.push(NONE, name, e.flags, e.size, e.alloc, e.mtime);
    b.root = id;
    if e.key != 0 {
        b.link_keys.push((id, e.key));
    }
    b
}

/// What follows `folder` in `path`, when `path` lies inside it. Windows
/// paths (`\\`) compare without case, Linux ones (`/`) exactly.
pub fn below<'a>(path: &'a str, folder: &str, windows: bool) -> Option<&'a str> {
    let rest = path.get(folder.len()..)?;
    let head = &path[..folder.len()];
    let same = if windows { head.eq_ignore_ascii_case(folder) } else { head == folder };
    (same && rest.starts_with(if windows { '\\' } else { '/' })).then_some(rest)
}

/// Puts on the files among `disks` (paths) that walk `b` of `folder` holds
/// the figures `stat` reads from each file itself: a running VM's disk is
/// listed with those it had when it was opened. Returns how many it changed.
pub fn restat_inside(b: &mut TreeBuilder, folder: &str, disks: &[String], stat: impl Fn(&str) -> Option<Entry>) -> usize {
    let sep = if b.windows { '\\' } else { '/' };
    let mut n = 0;
    for d in disks {
        let Some(rel) = below(d, folder, b.windows) else {
            continue;
        };
        let rel: Vec<&str> = rel.split(sep).filter(|s| !s.is_empty()).collect();
        let Some(id) = b.find_path(b.root, &rel).filter(|&id| b.nodes[id as usize].flags & flags::DIR == 0) else {
            continue;
        };
        if let Some(own) = stat(d).filter(|e| e.flags & flags::DIR == 0) {
            let nd = &mut b.nodes[id as usize];
            (nd.size, nd.alloc, nd.mtime) = (own.size, own.alloc, own.mtime);
            n += 1;
        }
    }
    n
}

pub fn default_threads() -> usize {
    let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    (n * 2).clamp(4, 64)
}

/// Walks the tree below `root` and returns raw nodes ready to finalize.
pub fn walk<B: Backend>(backend: &B, root: B::Dir, root_name: &str, windows: bool, progress: &Progress, threads: usize) -> TreeBuilder {
    let threads = threads.clamp(1, 250);
    let sh = Shared {
        nodes: PagedVec::new(),
        arena_of: PagedVec::new(),
        next: AtomicU32::new(1),
        arenas: (0..=threads).map(|_| Mutex::new(Vec::new())).collect(),
        keys: (0..=threads).map(|_| Mutex::new(Vec::new())).collect(),
        unread: Mutex::new(Vec::new()),
    };
    {
        let mut a = sh.arenas[threads].lock();
        a.extend_from_slice(root_name.as_bytes());
    }
    sh.nodes.write(0, Node { parent: NONE, name_off: 0, name_len: root_name.len() as u16, flags: flags::DIR | flags::FS_ROOT | flags::IN_USE, ..Default::default() });
    sh.arena_of.write(0, threads as u8);

    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).thread_name(|i| format!("walk-{i}")).build().expect("thread pool");
    pool.scope(|s| visit(s, &sh, backend, root, 0, progress, threads));

    let total = sh.next.load(Ordering::Acquire) as usize;
    let mut nodes = sh.nodes.to_vec(total);
    let arena_of = sh.arena_of.to_vec(total);
    let mut bases = Vec::with_capacity(sh.arenas.len());
    let mut names = Vec::new();
    for a in &sh.arenas {
        let a = a.lock();
        bases.push(names.len() as u32);
        names.extend_from_slice(&a);
    }
    nodes.par_iter_mut().zip(arena_of.par_iter()).for_each(|(n, &a)| {
        n.name_off += bases[a as usize];
    });
    let mut unread = progress.unread.lock();
    for (mut u, ids) in sh.unread.into_inner() {
        u.examples = ids.into_iter().map(|id| below_root(&nodes, &names, id, if windows { '\\' } else { '/' })).collect();
        unread.push(u);
    }
    drop(unread);
    let mut link_keys = Vec::new();
    for k in &sh.keys {
        link_keys.extend_from_slice(&k.lock());
    }
    TreeBuilder { nodes, names, link_keys, root: 0, windows }
}

fn visit<'s, B: Backend>(s: &rayon::Scope<'s>, sh: &'s Shared, be: &'s B, dir: B::Dir, id: u32, prog: &'s Progress, threads: usize) {
    if prog.cancelled() {
        return;
    }
    let t = rayon::current_thread_index().unwrap_or(threads).min(threads);
    let mut subdirs: Vec<(u32, B::Dir)> = Vec::new();
    SCRATCH.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (entries, names) = &mut *guard;
        entries.clear();
        names.clear();
        if let Err(e) = be.read_dir(&dir, entries, names) {
            sh.failed(id, &e);
            unsafe { (*sh.nodes.slot(id)).flags |= flags::ERROR };
            prog.errors.fetch_add(1, Ordering::Relaxed);
            return;
        }
        prog.dirs.fetch_add(1, Ordering::Relaxed);
        let k = entries.len() as u32;
        if k == 0 {
            return;
        }
        let base = sh.next.fetch_add(k, Ordering::AcqRel);
        let mut arena = sh.arenas[t].lock();
        let mut files = 0u64;
        let mut bytes = 0u64;
        for (i, e) in entries.iter().enumerate() {
            let nid = base + i as u32;
            let nm = &names[e.name_off as usize..e.name_off as usize + e.name_len as usize];
            let off = arena.len() as u32;
            arena.extend_from_slice(nm);
            sh.nodes.write(
                nid,
                Node {
                    size: e.size,
                    alloc: e.alloc,
                    parent: id,
                    first_child: 0,
                    child_count: 0,
                    name_off: off,
                    files: 0,
                    mtime: e.mtime,
                    flags: e.flags | flags::IN_USE,
                    name_len: e.name_len,
                    ext: 0,
                },
            );
            sh.arena_of.write(nid, t as u8);
            if e.key != 0 {
                sh.keys[t].lock().push((nid, e.key));
            }
            if e.flags & flags::DIR == 0 {
                files += 1;
                bytes += e.alloc;
            }
            if e.descend {
                subdirs.push((nid, be.child(&dir, nm, e)));
            }
        }
        drop(arena);
        prog.files.fetch_add(files, Ordering::Relaxed);
        prog.bytes.fetch_add(bytes, Ordering::Relaxed);
    });
    for (nid, cdir) in subdirs {
        s.spawn(move |s| visit(s, sh, be, cdir, nid, prog, threads));
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn disks_inside_a_folder_take_the_figures_of_the_file() {
        assert_eq!(below("C:\\Users\\sam\\AppData\\x.vhdx", "C:\\users\\SAM", true), Some("\\AppData\\x.vhdx"));
        assert_eq!(below("C:\\Users\\samuel\\x.vhdx", "C:\\Users\\sam", true), None);
        assert_eq!(below("C:\\\u{e9}\\x", "C:\\a", true), None);
        assert_eq!(below("/home/Sam/x.img", "/home/sam", false), None);
        assert_eq!(below("/home/sam/vm/x.img", "/home/sam", false), Some("/vm/x.img"));
        // a walk with figures from when the disks were opened
        let walked = |windows: bool| {
            let mut b = TreeBuilder::new(windows);
            let r = b.push(NONE, "x", flags::DIR | flags::FS_ROOT, 0, 0, 0);
            b.root = r;
            let d = b.push(r, "Disk", flags::DIR, 0, 0, 0);
            let f = b.push(d, "data.vhdx", 0, 1000, 4096, 5);
            let g = b.push(r, "other.vhdx", 0, 1000, 4096, 5);
            (b, f, g)
        };
        let stat = |p: &str| (!p.contains("missing")).then(|| Entry { size: 7000, alloc: 8192, mtime: 9, ..Default::default() });
        let (mut b, f, g) = walked(true);
        let disks = ["C:\\Box\\disk\\DATA.vhdx", "C:\\Box\\missing.vhdx", "C:\\Box\\Disk", "D:\\other.vhdx", "C:\\Box\\other.vhdx\\x"].map(String::from);
        assert_eq!(restat_inside(&mut b, "C:\\box", &disks, stat), 1);
        assert_eq!((b.nodes[f as usize].size, b.nodes[f as usize].alloc, b.nodes[f as usize].mtime), (7000, 8192, 9));
        assert_eq!(b.nodes[g as usize].size, 1000);
        // Linux paths match by case
        let (mut b, f, g) = walked(false);
        let disks = ["/srv/box/Disk/data.vhdx", "/srv/box/disk/data.vhdx", "/srv/box/other.vhdx"].map(String::from);
        assert_eq!(restat_inside(&mut b, "/srv/box", &disks, stat), 2);
        assert_eq!((b.nodes[f as usize].alloc, b.nodes[g as usize].alloc), (8192, 8192));
        // a folder of that name is no disk, nor is a file that is a folder now
        let (mut b, ..) = walked(true);
        let dir = |_: &str| Some(Entry { flags: flags::DIR, ..Default::default() });
        assert_eq!(restat_inside(&mut b, "C:\\Box", &["C:\\Box\\Disk".to_string(), "C:\\Box\\other.vhdx".to_string()], dir), 0);
    }
}

#[cfg(test)]
mod unread_tests {
    use super::*;

    /// Folders by number: 0 holds "a", "b" and "c"; "b" holds five more.
    struct Locked;

    impl Backend for Locked {
        type Dir = u64;
        fn read_dir(&self, dir: &u64, entries: &mut Vec<Entry>, names: &mut Vec<u8>) -> std::io::Result<()> {
            let kids: Vec<(String, u64)> = match dir {
                0 => vec![("a".into(), 1), ("b".into(), 2), ("c".into(), 3)],
                2 => (0..5).map(|i| (format!("d{i}"), 10 + i)).collect(),
                1 => return Err(std::io::Error::from_raw_os_error(32)),
                3 => return Err(std::io::Error::other("damaged")),
                _ => return Err(std::io::Error::from_raw_os_error(5)),
            };
            for (n, id) in kids {
                entries.push(Entry { name_off: names.len() as u32, name_len: n.len() as u16, flags: flags::DIR, descend: true, id, ..Default::default() });
                names.extend_from_slice(n.as_bytes());
            }
            Ok(())
        }
        fn child(&self, _: &u64, _: &[u8], e: &Entry) -> u64 {
            e.id
        }
    }

    #[test]
    fn folders_that_cannot_be_opened_are_listed_by_error() {
        let prog = Progress::default();
        walk(&Locked, 0, "X:", true, &prog, 4);
        assert_eq!(prog.errors.load(Ordering::Relaxed), 7);
        let u = prog.take_unread("X:\\");
        assert_eq!(u.iter().map(|u| (u.cause.code, u.count)).collect::<Vec<_>>(), [(Some(5), 5), (None, 1), (Some(32), 1)]);
        assert!(u[0].examples.len() == EXAMPLES && u[0].examples.iter().all(|p| p.starts_with("X:\\b\\d")), "{u:?}");
        assert_eq!((u[1].cause.message.as_str(), &u[1].examples[..]), ("damaged", &["X:\\c".to_string()][..]));
        assert_eq!(u[2].examples, ["X:\\a"]);
        assert!(prog.take_unread("X:\\").is_empty());
        // the place walked itself
        walk(&Locked, 1, "b", false, &prog, 1);
        assert_eq!(prog.take_unread("/srv/b")[0].examples, ["/srv/b"]);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::linux::{dir_path, stat_entry, LinuxFs};
    use super::*;
    use crate::tree::TreeInfo;

    #[test]
    fn a_file_read_on_its_own_matches_its_listing() {
        let base = std::env::temp_dir().join(format!("strata-entry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("dir/sub")).unwrap();
        std::fs::write(base.join("dir/sub/a.bin"), vec![7u8; 10_000]).unwrap();
        std::fs::write(base.join("dir/.hidden"), b"x").unwrap();
        std::fs::write(base.join("alone.bin"), vec![1u8; 70_000]).unwrap();
        let s = |p: &str| base.join(p).to_string_lossy().into_owned();
        let be = LinuxFs { root_dev: 0, one_fs: false };
        let (mut entries, mut names) = (Vec::new(), Vec::new());
        be.read_dir(&dir_path(&s("dir/sub")), &mut entries, &mut names).unwrap();
        let listed = entries[0];
        let own = stat_entry(&s("dir/sub/a.bin")).unwrap();
        assert_eq!((own.size, own.alloc, own.flags, own.mtime, own.key), (listed.size, listed.alloc, listed.flags, listed.mtime, listed.key));
        assert_eq!(own.size, 10_000);
        assert!(stat_entry(&s("dir/.hidden")).unwrap().flags & flags::HIDDEN != 0);
        assert!(stat_entry(&s("dir/missing")).is_none());
        // a rescan's shape: one child of the root per place, named by its path
        let mut b = TreeBuilder::new(false);
        let root = b.push(NONE, "", flags::DIR, 0, 0, 0);
        b.root = root;
        let walked = walk(&LinuxFs::for_path(&s("dir")).unwrap(), dir_path(&s("dir")), "dir", false, &Progress::default(), 2);
        b.adopt(root, walked, &s("dir"));
        let alone = stat_entry(&s("alone.bin")).unwrap();
        b.adopt(root, single(alone, "alone.bin", false), &s("alone.bin"));
        let t = b.finalize(TreeInfo::default());
        let d = t.find_child_exact(t.root, &s("dir")).unwrap();
        let f = t.find_child_exact(t.root, &s("alone.bin")).unwrap();
        assert_eq!((t.node(d).files, t.node(f).size, t.node(f).alloc), (2, 70_000, alone.alloc));
        assert!(t.node(d).flags & flags::FS_ROOT != 0);
        assert_eq!(t.node(t.root).alloc, t.node(d).alloc + alone.alloc);
        assert_eq!(t.node(t.resolve_from(d, &["sub", "a.bin"]).unwrap()).size, 10_000);
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(all(test, windows))]
mod win_tests {
    use super::windows::{stat_entry, wide_path, WinFs};
    use super::*;

    #[test]
    fn a_file_read_on_its_own_matches_its_listing() {
        let base = std::env::temp_dir().join(format!("strata-entry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("sub")).unwrap();
        std::fs::write(base.join("sub").join("a.bin"), vec![7u8; 10_000]).unwrap();
        let dir = base.join("sub").to_string_lossy().into_owned();
        let be = WinFs::new(true);
        let (mut entries, mut names) = (Vec::new(), Vec::new());
        be.read_dir(&wide_path(&dir), &mut entries, &mut names).unwrap();
        let listed = entries[0];
        let own = stat_entry(&wide_path(&format!("{dir}\\a.bin")), true).unwrap();
        assert_eq!((own.size, own.alloc, own.flags, own.mtime, own.key), (listed.size, listed.alloc, listed.flags, listed.mtime, listed.key));
        assert!(stat_entry(&wide_path(&format!("{dir}\\missing")), true).is_none());
        let _ = std::fs::remove_dir_all(&base);
    }
}
