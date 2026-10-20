//! Parallel directory walker shared by the Windows fallback scanner and the
//! Linux (WSL) helper. Each directory is read by one task; entries get node
//! ids reserved in bulk, subdirectories are spawned as new tasks.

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
}

impl Progress {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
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
}

pub trait Backend: Sync {
    type Dir: Send;
    /// Reads one directory. Names are appended to `names` as UTF-8.
    /// Returns false if the directory could not be opened.
    fn read_dir(&self, dir: &Self::Dir, entries: &mut Vec<Entry>, names: &mut Vec<u8>) -> bool;
    fn child(&self, parent: &Self::Dir, name: &[u8]) -> Self::Dir;
}

struct Shared {
    nodes: PagedVec<Node>,
    arena_of: PagedVec<u8>,
    next: AtomicU32,
    arenas: Vec<Mutex<Vec<u8>>>,
    keys: Vec<Mutex<Vec<(u32, u64)>>>,
}

thread_local! {
    static SCRATCH: RefCell<(Vec<Entry>, Vec<u8>)> = RefCell::new((Vec::with_capacity(256), Vec::with_capacity(8192)));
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
        if !be.read_dir(&dir, entries, names) {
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
                subdirs.push((nid, be.child(&dir, nm)));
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
