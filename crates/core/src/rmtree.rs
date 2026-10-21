//! Deletes folder trees bottom-up on the current rayon pool: every folder is
//! a task, its files go as soon as it is listed, and a folder goes once all in
//! it is gone. Nothing waits on the stack, so depth costs no stack. The trees
//! begin in turn, the next as the ones under way near their end. The file
//! system comes from the caller (Windows handles in the app, a fake in tests).

use parking_lot::{Mutex, RwLock};
use rayon::Scope;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

/// What became of one path given to a permanent delete or to the Recycle Bin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Deleted {
    /// Not started: the stop came first.
    NotStarted,
    Done,
    Failed(String),
    /// The path no longer leads to what was scanned (moved, or a folder on the
    /// way replaced by a link): nothing (more) was deleted there.
    Moved(String),
    /// A folder stopped part-way (some of what was in it is gone), with the
    /// error of a part that could not be deleted, if any.
    Stopped(Option<String>),
    /// Not there when it was to begin (moved or deleted since the scan):
    /// nothing was deleted.
    Gone,
    /// Left alone by the caller's last look as it was to begin, for this
    /// reason: nothing was deleted.
    Kept(String),
}

/// Error of a path that leads somewhere else than at the scan.
pub const MOVED: &str = "it was moved, or a folder on the way was replaced by a link, since the scan; nothing was deleted there";

/// An entry of a folder listing.
pub struct Item<N> {
    pub name: N,
    /// A real folder to empty first; a link to one is not.
    pub folder: bool,
}

/// What a subfolder turned out to be when opened.
pub enum Open<D> {
    Folder(D),
    /// Not a folder to empty any more (a link or a file now): deleted as itself.
    Entry,
    /// Gone meanwhile.
    Gone,
}

/// How a target starts.
pub enum Start<D> {
    Folder(D),
    /// A file or link (deleted or not), or not opened (left alone, gone).
    Done(Deleted),
}

pub trait Fs: Sync {
    /// An open folder, kept open until it is removed.
    type Dir: Send + Sync;
    /// A name inside a folder, exactly as listed.
    type Name: Send + Sync;
    /// The entries of `dir`, without "." and "..".
    fn list(&self, dir: &Self::Dir) -> io::Result<Vec<Item<Self::Name>>>;
    /// Opens `name` inside `dir` as itself, never through a link.
    fn open(&self, dir: &Self::Dir, name: &Self::Name) -> io::Result<Open<Self::Dir>>;
    /// Deletes a file or link in `dir`; Ok when it is gone already.
    fn delete(&self, dir: &Self::Dir, name: &Self::Name) -> io::Result<()>;
    /// Deletes the emptied folder through `dir` and closes it.
    fn remove(&self, dir: Self::Dir) -> io::Result<()>;
    /// Whether target `i` is still where it was opened; asked before each
    /// batch of its own files and before each of its subfolders.
    fn still_at(&self, _i: usize, _root: &Self::Dir) -> bool {
        true
    }
    /// Asked once target `i` went without an error, its handles closed: why
    /// it is still at its path, if it is. A file system may take a delete
    /// and then not carry it out (wine, on what Linux will not unlink).
    fn remains(&self, _i: usize) -> Option<io::Error> {
        None
    }
    /// A name as shown in messages.
    fn show(&self, name: &Self::Name) -> String;
}

/// Whether a Windows entry with these attributes and reparse tag (None: not
/// known) is a real folder to empty. A reparse point that stands for another
/// place (a name surrogate: symbolic link, junction, WSL link) or of no known
/// kind is not: it goes as itself, never what it leads to. One that is the
/// folder itself (cloud placeholder, dedup, projected) is, even where a scan
/// does not look inside (`ntfs::descends`: a cloud folder not fetched yet,
/// other filters' folders): deleting a folder deletes what is in it, so the
/// provider fetches the listing and its placeholders go, in the cloud too,
/// as in Explorer.
pub fn real_folder(attrs: u32, tag: Option<u32>) -> bool {
    const DIRECTORY: u32 = 0x10;
    const REPARSE_POINT: u32 = 0x400;
    const NAME_SURROGATE: u32 = 0x2000_0000;
    attrs & DIRECTORY != 0 && (attrs & REPARSE_POINT == 0 || tag.is_some_and(|t| t != 0 && t & NAME_SURROGATE == 0))
}

/// Files of one folder deleted by one task; a bigger folder is split so
/// several threads share it.
const FILE_BATCH: usize = 256;

/// Files, as scanned, left in the targets under way below which the next
/// one begins: small targets go together, a big one alone until it nears its
/// end, so a stop leaves few of them part-deleted.
pub const WINDOW: u64 = 2_000;

/// Deletes targets on the current rayon pool (wrap in `pool.install`), in
/// order: each begins once less than `WINDOW` of the files the ones under
/// way held at the scan (`work[i]` for target i) are left in them.
/// `start(i)` opens target i (inside a pool task). `on_file(i)` follows every
/// file or link deleted inside a folder target; `on_done(i, r)` comes once per
/// target, as soon as it is finished; one that went is looked at once more
/// (`Fs::remains`). A stop is seen before every file and folder; what is
/// underway then still finishes, and no target begins after it.
pub fn delete_trees<F: Fs>(
    fs: &F,
    work: &[u64],
    start: &(dyn Fn(usize) -> Start<F::Dir> + Sync),
    stop: &AtomicBool,
    on_file: &(dyn Fn(usize) + Sync),
    on_done: &(dyn Fn(usize, &Deleted) + Sync),
) -> Vec<Deleted> {
    let targets = work.iter().map(|_| Target::default()).collect();
    let run = Run { fs, work, start, stop, on_file, on_done, targets, next: AtomicUsize::new(0), feeding: Mutex::new(()), under_way: AtomicU64::new(0) };
    rayon::scope(|s| run.feed(s));
    // never begun: the stop came first
    for (i, t) in run.targets.iter().enumerate() {
        if t.result.lock().is_none() {
            on_done(i, &Deleted::NotStarted);
        }
    }
    run.targets.into_iter().map(|t| t.result.into_inner().unwrap_or(Deleted::NotStarted)).collect()
}

#[derive(Default)]
struct Target {
    result: Mutex<Option<Deleted>>,
    /// Its files as scanned not yet dealt with, while it is under way.
    files_left: AtomicU64,
    moved: AtomicBool,
    stopped: AtomicBool,
    errors: AtomicUsize,
    first: Mutex<Option<String>>,
}

impl Target {
    fn message(&self) -> Option<String> {
        let first = self.first.lock().clone()?;
        Some(match self.errors.load(Ordering::Relaxed) {
            0 | 1 => first,
            n => format!("{first} (and {} more)", n - 1),
        })
    }
}

struct Folder<F: Fs> {
    target: usize,
    /// Shared while it is listed and things in it are opened; taken once to remove it.
    dir: RwLock<Option<F::Dir>>,
    /// None for the target itself (a place is built only on error).
    name: Option<F::Name>,
    up: Option<Arc<Folder<F>>>,
    /// Tasks still at work inside it, its own listing included.
    left: AtomicUsize,
    /// Something inside stays: it stays too, and so does every folder above.
    keep: AtomicBool,
}

impl<F: Fs> Folder<F> {
    fn new(target: usize, dir: F::Dir, name: Option<F::Name>, up: Option<Arc<Folder<F>>>) -> Arc<Self> {
        Arc::new(Folder { target, dir: RwLock::new(Some(dir)), name, up, left: AtomicUsize::new(1), keep: AtomicBool::new(false) })
    }
}

impl<F: Fs> Drop for Folder<F> {
    // the folders above go one at a time: a task that lets go of a deep folder
    // after the others finished must not drop the whole chain recursively
    fn drop(&mut self) {
        let mut up = self.up.take();
        while let Some(mut f) = up.and_then(Arc::into_inner) {
            up = f.up.take();
        }
    }
}

const IN_USE: &str = "a folder in use is open";

struct Run<'a, F: Fs> {
    fs: &'a F,
    work: &'a [u64],
    start: &'a (dyn Fn(usize) -> Start<F::Dir> + Sync),
    stop: &'a AtomicBool,
    on_file: &'a (dyn Fn(usize) + Sync),
    on_done: &'a (dyn Fn(usize, &Deleted) + Sync),
    targets: Vec<Target>,
    /// The next target to begin; moved on only while `feeding` is held.
    next: AtomicUsize,
    feeding: Mutex<()>,
    /// Files as scanned left in the targets under way.
    under_way: AtomicU64,
}

// No lock guard may live on into `finish`: it takes the folder's lock to
// remove it, so every call that needs the handle binds its result first.
impl<F: Fs> Run<'_, F> {
    /// Begins the next targets in order while little is left of those under
    /// way (always one when none is); none after a stop.
    fn feed<'s>(&'s self, s: &Scope<'s>) {
        let _g = self.feeding.lock();
        while !self.stop.load(Ordering::Relaxed) && self.under_way.load(Ordering::Relaxed) < WINDOW {
            let i = self.next.load(Ordering::Relaxed);
            if i >= self.work.len() {
                return;
            }
            self.next.store(i + 1, Ordering::Relaxed);
            let w = self.work[i].max(1);
            self.targets[i].files_left.store(w, Ordering::Relaxed);
            self.under_way.fetch_add(w, Ordering::Relaxed);
            s.spawn(move |s| self.begin(s, i));
        }
    }

    /// A file of target `t` was dealt with: once little is left under way,
    /// the next target begins.
    fn worked<'s>(&'s self, s: &Scope<'s>, t: usize) {
        // more files than at the scan count for nothing
        if self.targets[t].files_left.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |l| l.checked_sub(1)).is_ok()
            && self.under_way.fetch_sub(1, Ordering::Relaxed) <= WINDOW
            && self.next.load(Ordering::Relaxed) < self.work.len()
        {
            self.feed(s);
        }
    }

    fn begin<'s>(&'s self, s: &Scope<'s>, i: usize) {
        if self.stop.load(Ordering::Relaxed) {
            return self.end(s, i, Deleted::NotStarted);
        }
        match (self.start)(i) {
            Start::Done(r) => self.end(s, i, r),
            Start::Folder(d) => self.empty(s, Folder::new(i, d, None, None)),
        }
    }

    /// Lists `f`, hands its subfolders and big batches of files to other
    /// tasks, deletes the rest of its files and lets go of it.
    fn empty<'s>(&'s self, s: &Scope<'s>, f: Arc<Folder<F>>) {
        let listed = {
            let g = f.dir.read();
            self.fs.list(g.as_ref().expect(IN_USE))
        };
        let items = match listed {
            Ok(items) => items,
            Err(e) => {
                self.fail(&f, None, e);
                return self.finish(s, f);
            }
        };
        let mut files = Vec::new();
        for it in items {
            if self.halted(&f) {
                break;
            }
            if it.folder {
                // spawned before the files go, so idle threads take them at once
                f.left.fetch_add(1, Ordering::Relaxed);
                let up = f.clone();
                s.spawn(move |s| self.sub(s, up, it.name));
            } else {
                files.push(it.name);
            }
        }
        while files.len() > FILE_BATCH {
            let batch = files.split_off(files.len() - FILE_BATCH);
            f.left.fetch_add(1, Ordering::Relaxed);
            let up = f.clone();
            s.spawn(move |s| {
                self.del_files(s, &up, batch);
                self.finish(s, up)
            });
        }
        self.del_files(s, &f, files);
        self.finish(s, f)
    }

    /// Opens the subfolder `name` of `up` and empties it, or deletes it as
    /// itself when it is no longer a folder.
    fn sub<'s>(&'s self, s: &Scope<'s>, up: Arc<Folder<F>>, name: F::Name) {
        let opened = {
            let g = up.dir.read();
            let d = g.as_ref().expect(IN_USE);
            if self.halted(&up) || (up.up.is_none() && self.moved_away(&up, d)) {
                None
            } else {
                Some(self.fs.open(d, &name))
            }
        };
        match opened {
            None | Some(Ok(Open::Gone)) => {}
            Some(Err(e)) if gone(&e) => {}
            Some(Ok(Open::Folder(d))) => return self.empty(s, Folder::new(up.target, d, Some(name), Some(up))),
            Some(Ok(Open::Entry)) => {
                let r = {
                    let g = up.dir.read();
                    self.fs.delete(g.as_ref().expect(IN_USE), &name)
                };
                self.deleted(s, &up, &name, r);
            }
            Some(Err(e)) => self.fail(&up, Some(&name), e),
        }
        self.finish(s, up)
    }

    fn del_files<'s>(&'s self, s: &Scope<'s>, f: &Folder<F>, names: Vec<F::Name>) {
        if names.is_empty() {
            return;
        }
        let g = f.dir.read();
        let d = g.as_ref().expect(IN_USE);
        // the target's own files: asked once per batch, as asking costs more than a delete
        if f.up.is_none() && self.moved_away(f, d) {
            return;
        }
        for n in names {
            if self.halted(f) {
                return;
            }
            self.deleted(s, f, &n, self.fs.delete(d, &n));
        }
    }

    fn deleted<'s>(&'s self, s: &Scope<'s>, f: &Folder<F>, name: &F::Name, r: io::Result<()>) {
        match r {
            Err(e) if !gone(&e) => self.fail(f, Some(name), e),
            _ => (self.on_file)(f.target),
        }
        self.worked(s, f.target);
    }

    /// Whether nothing more may be started in `f` (stopped, or its target moved).
    fn halted(&self, f: &Folder<F>) -> bool {
        let t = &self.targets[f.target];
        if !t.moved.load(Ordering::Relaxed) {
            if !self.stop.load(Ordering::Relaxed) {
                return false;
            }
            t.stopped.store(true, Ordering::Relaxed);
        }
        f.keep.store(true, Ordering::Relaxed);
        true
    }

    /// Whether the target `f` no longer leads to its path.
    fn moved_away(&self, f: &Folder<F>, d: &F::Dir) -> bool {
        if self.fs.still_at(f.target, d) {
            return false;
        }
        self.targets[f.target].moved.store(true, Ordering::Relaxed);
        f.keep.store(true, Ordering::Relaxed);
        true
    }

    /// Records that `name` in `f` (or `f` itself) stays; the first error is
    /// kept with its place below the target.
    fn fail(&self, f: &Folder<F>, name: Option<&F::Name>, e: io::Error) {
        f.keep.store(true, Ordering::Relaxed);
        let t = &self.targets[f.target];
        if t.errors.fetch_add(1, Ordering::Relaxed) == 0 {
            *t.first.lock() = Some(match self.place(f, name) {
                Some(p) => format!("{p}: {e}"),
                None => e.to_string(),
            });
        }
    }

    /// `name` in `f` as a path below the target, like `a\b\c.js`.
    fn place(&self, f: &Folder<F>, name: Option<&F::Name>) -> Option<String> {
        let mut parts: Vec<String> = name.map(|n| self.fs.show(n)).into_iter().collect();
        let mut at = Some(f);
        while let Some(x) = at {
            parts.extend(x.name.as_ref().map(|n| self.fs.show(n)));
            at = x.up.as_deref();
        }
        if parts.is_empty() {
            return None;
        }
        parts.reverse();
        Some(parts.join(std::path::MAIN_SEPARATOR_STR))
    }

    /// One task in `f` is done. The last one removes it (unless something in
    /// it stays) and goes on with the folder above; a loop, so depth costs no stack.
    fn finish<'s>(&'s self, s: &Scope<'s>, mut f: Arc<Folder<F>>) {
        loop {
            if f.left.fetch_sub(1, Ordering::AcqRel) != 1 {
                return;
            }
            let dir = f.dir.try_write().expect("a finished folder is not in use").take();
            let Some(up) = f.up.clone() else {
                let r = self.verdict(&f, dir);
                return self.end(s, f.target, r);
            };
            let gone_now = match dir {
                Some(d) if !f.keep.load(Ordering::Relaxed) => match self.fs.remove(d) {
                    Err(e) if !gone(&e) => {
                        self.fail(&f, None, e);
                        false
                    }
                    _ => true,
                },
                // closed before the folder above hears of it
                kept => {
                    drop(kept);
                    false
                }
            };
            if !gone_now {
                up.keep.store(true, Ordering::Relaxed);
            }
            f = up;
        }
    }

    /// What became of a folder target once all in it is finished; its handle
    /// is closed before this returns.
    fn verdict(&self, f: &Folder<F>, dir: Option<F::Dir>) -> Deleted {
        let t = &self.targets[f.target];
        if t.moved.load(Ordering::Relaxed) {
            return Deleted::Moved(MOVED.into());
        }
        if t.stopped.load(Ordering::Relaxed) {
            return Deleted::Stopped(t.message());
        }
        if t.errors.load(Ordering::Relaxed) > 0 || f.keep.load(Ordering::Relaxed) {
            return Deleted::Failed(t.message().unwrap_or_else(|| "something inside could not be deleted".into()));
        }
        match dir.map(|d| self.fs.remove(d)) {
            Some(Err(e)) if !gone(&e) => Deleted::Failed(e.to_string()),
            _ => Deleted::Done,
        }
    }

    fn end<'s>(&'s self, s: &Scope<'s>, i: usize, mut r: Deleted) {
        // one look by path: what is still there was not deleted, whatever the file system said
        if r == Deleted::Done {
            if let Some(e) = self.fs.remains(i) {
                r = Deleted::Failed(e.to_string());
            }
        }
        (self.on_done)(i, &r);
        *self.targets[i].result.lock() = Some(r);
        self.under_way.fetch_sub(self.targets[i].files_left.swap(0, Ordering::Relaxed), Ordering::Relaxed);
        self.feed(s);
    }
}

/// Gone meanwhile: nothing left to do.
fn gone(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustc_hash::FxHashMap;
    use std::path::MAIN_SEPARATOR_STR as SEP;
    use std::time::Duration;

    #[derive(Default)]
    struct Node {
        up: u32,
        name: String,
        folder: bool,
        link: bool,
        kids: Vec<u32>,
        locked: bool,
        /// Deleting it says yes, yet it stays (wine, on what Linux will not unlink).
        stuck: bool,
        /// Listed as a folder, but a link once opened (swapped since the listing).
        turned: bool,
        /// Listed, but gone once opened.
        vanishes: bool,
        open_fails: bool,
        list_fails: bool,
    }

    #[derive(Default)]
    struct State {
        nodes: FxHashMap<u32, Node>,
        by_name: FxHashMap<(u32, String), u32>,
        next: u32,
        /// Every folder ever listed.
        listed: Vec<u32>,
    }

    impl State {
        fn find(&self, up: u32, name: &str) -> Option<u32> {
            self.by_name.get(&(up, name.to_string())).copied()
        }

        fn unlink(&mut self, id: u32) {
            let n = self.nodes.remove(&id).expect("node");
            self.by_name.remove(&(n.up, n.name));
            if let Some(p) = self.nodes.get_mut(&n.up) {
                p.kids.retain(|&k| k != id);
            }
            for k in n.kids {
                self.unlink(k);
            }
        }
    }

    /// A file system in memory: ids are handles, and removing a folder that
    /// still has something in it fails (and is counted), as on Windows.
    #[derive(Default)]
    struct Fake {
        st: Mutex<State>,
        /// The targets no longer lead to their paths.
        moved: AtomicBool,
        bad_removes: AtomicUsize,
        misuse: AtomicUsize,
        pause: Option<Duration>,
        busy: AtomicUsize,
        peak: AtomicUsize,
        /// The targets, for `remains`.
        roots: Vec<u32>,
    }

    impl Fake {
        fn new() -> Self {
            let f = Fake::default();
            f.st.lock().nodes.insert(0, Node { folder: true, ..Default::default() });
            f.st.lock().next = 1;
            f
        }

        fn add(&self, up: u32, name: &str, folder: bool, link: bool) -> u32 {
            let mut st = self.st.lock();
            let id = st.next;
            st.next += 1;
            st.nodes.insert(id, Node { up, name: name.into(), folder, link, ..Default::default() });
            st.by_name.insert((up, name.into()), id);
            st.nodes.get_mut(&up).expect("parent").kids.push(id);
            id
        }

        fn dir(&self, up: u32, name: &str) -> u32 {
            self.add(up, name, true, false)
        }

        fn file(&self, up: u32, name: &str) -> u32 {
            self.add(up, name, false, false)
        }

        fn link(&self, up: u32, name: &str) -> u32 {
            self.add(up, name, true, true)
        }

        fn set(&self, id: u32, f: impl FnOnce(&mut Node)) {
            f(self.st.lock().nodes.get_mut(&id).expect("node"))
        }

        fn alive(&self, id: u32) -> bool {
            self.st.lock().nodes.contains_key(&id)
        }

        fn count(&self) -> usize {
            self.st.lock().nodes.len()
        }

        fn listed(&self, id: u32) -> bool {
            self.st.lock().listed.contains(&id)
        }
    }

    fn denied(what: &str) -> io::Error {
        io::Error::new(io::ErrorKind::PermissionDenied, what)
    }

    impl Fs for Fake {
        type Dir = u32;
        type Name = String;

        fn list(&self, dir: &u32) -> io::Result<Vec<Item<String>>> {
            let mut st = self.st.lock();
            let n = st.nodes.get_mut(dir).expect("a listed folder exists");
            if n.list_fails {
                return Err(denied("cannot list"));
            }
            let kids = n.kids.clone();
            st.listed.push(*dir);
            Ok(kids
                .iter()
                .map(|k| {
                    let k = &st.nodes[k];
                    Item { name: k.name.clone(), folder: k.folder && (!k.link || k.turned) }
                })
                .collect())
        }

        fn open(&self, dir: &u32, name: &String) -> io::Result<Open<u32>> {
            let mut st = self.st.lock();
            let Some(id) = st.find(*dir, name) else { return Ok(Open::Gone) };
            let n = &st.nodes[&id];
            if n.open_fails {
                return Err(denied("cannot open"));
            }
            if n.vanishes {
                st.unlink(id);
                return Ok(Open::Gone);
            }
            Ok(if n.folder && !n.link { Open::Folder(id) } else { Open::Entry })
        }

        fn delete(&self, dir: &u32, name: &String) -> io::Result<()> {
            let now = self.busy.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            if let Some(p) = self.pause {
                std::thread::sleep(p);
            }
            self.busy.fetch_sub(1, Ordering::SeqCst);
            let mut st = self.st.lock();
            let Some(id) = st.find(*dir, name) else { return Ok(()) };
            let n = &st.nodes[&id];
            if n.locked {
                return Err(denied("locked"));
            }
            if n.folder && !n.link {
                self.misuse.fetch_add(1, Ordering::SeqCst);
                return Err(io::Error::other("a folder is not a file"));
            }
            if n.stuck {
                return Ok(());
            }
            st.unlink(id);
            Ok(())
        }

        fn remove(&self, dir: u32) -> io::Result<()> {
            let mut st = self.st.lock();
            let kids = &st.nodes[&dir].kids;
            // what stuck inside keeps it, and the "yes" comes all the same
            if !kids.is_empty() && kids.iter().all(|k| st.nodes[k].stuck) {
                st.nodes.get_mut(&dir).expect("folder").stuck = true;
                return Ok(());
            }
            if !kids.is_empty() {
                self.bad_removes.fetch_add(1, Ordering::SeqCst);
                return Err(io::Error::new(io::ErrorKind::DirectoryNotEmpty, "not empty"));
            }
            st.unlink(dir);
            Ok(())
        }

        fn still_at(&self, _i: usize, _root: &u32) -> bool {
            !self.moved.load(Ordering::SeqCst)
        }

        fn remains(&self, i: usize) -> Option<io::Error> {
            let r = self.roots.get(i)?;
            self.st.lock().nodes.contains_key(r).then(|| io::Error::other("still there"))
        }

        fn show(&self, name: &String) -> String {
            name.clone()
        }
    }

    /// Calls and results of one `delete_trees` run.
    struct Ran {
        res: Vec<Deleted>,
        starts: usize,
        files: usize,
        done: Vec<usize>,
    }

    fn run_on(threads: usize, fs: &Fake, roots: &[u32], stop: &AtomicBool, on_file: &(dyn Fn(usize) + Sync)) -> Ran {
        let starts = AtomicUsize::new(0);
        let files = AtomicUsize::new(0);
        let done: Vec<AtomicUsize> = roots.iter().map(|_| AtomicUsize::new(0)).collect();
        let start = |i: usize| {
            starts.fetch_add(1, Ordering::SeqCst);
            Start::Folder(roots[i])
        };
        let file = |i: usize| {
            files.fetch_add(1, Ordering::SeqCst);
            on_file(i)
        };
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
        let res = pool.install(|| {
            delete_trees(fs, &vec![0; roots.len()], &start, stop, &file, &|i, _| {
                done[i].fetch_add(1, Ordering::SeqCst);
            })
        });
        assert_eq!(fs.bad_removes.load(Ordering::SeqCst), 0, "a folder was removed before it was empty");
        assert_eq!(fs.misuse.load(Ordering::SeqCst), 0, "a folder was deleted as a file");
        Ran { res, starts: starts.into_inner(), files: files.into_inner(), done: done.into_iter().map(|d| d.into_inner()).collect() }
    }

    fn run(fs: &Fake, roots: &[u32]) -> Ran {
        run_on(4, fs, roots, &AtomicBool::new(false), &|_| {})
    }

    fn xorshift(s: &mut u64) -> u64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s
    }

    /// A random tree below `up`: returns the files made.
    fn grow(fs: &Fake, up: u32, depth: u32, seed: &mut u64) -> usize {
        let mut files = 0;
        for k in 0..xorshift(seed) % 9 {
            fs.file(up, &format!("f{k}.js"));
            files += 1;
        }
        if depth < 8 {
            for k in 0..xorshift(seed) % 4 + u64::from(depth < 3) {
                let d = fs.dir(up, &format!("d{k}"));
                files += grow(fs, d, depth + 1, seed);
            }
        }
        files
    }

    #[test]
    fn trees_go_bottom_up_and_whole() {
        let fs = Fake::new();
        let outside = fs.dir(0, "outside");
        let kept = [fs.file(outside, "precious.txt"), fs.file(outside, "other.txt")];
        let mut seed = 0x9E37_79B9_7F4A_7C15;
        let roots = [fs.dir(0, "t0"), fs.dir(0, "t1"), fs.dir(0, "t2")];
        let mut files = 0;
        for &r in &roots {
            files += grow(&fs, r, 0, &mut seed);
        }
        let big = fs.dir(roots[0], "big");
        for k in 0..1000 {
            fs.file(big, &format!("{k}.d.ts"));
        }
        let link = fs.link(roots[1], "to-outside");
        let folders = fs.count() - 1 - 3 - files - 1000 - 1;
        assert!(files > 2000 && folders > 300, "{files} files in {folders} folders");

        let ran = run(&fs, &roots);
        assert_eq!(ran.res, vec![Deleted::Done; 3]);
        assert_eq!(ran.done, vec![1; 3]);
        assert_eq!(ran.files, files + 1000 + 1);
        assert!(roots.iter().all(|&r| !fs.alive(r)) && !fs.alive(link));
        assert!(fs.alive(outside) && kept.iter().all(|&k| fs.alive(k)));
        assert_eq!(fs.count(), 4);
    }

    #[test]
    fn what_stays_keeps_its_folders() {
        let fs = Fake::new();
        let t = fs.dir(0, "t");
        let a = fs.dir(t, "a");
        let b = fs.dir(a, "b");
        let x = fs.file(b, "x");
        fs.set(x, |n| n.locked = true);
        let gone = [fs.file(t, "v"), fs.file(a, "w"), fs.file(b, "y"), fs.dir(a, "c"), fs.dir(t, "e")];
        let deep = fs.file(gone[3], "z");

        let ran = run(&fs, &[t]);
        assert_eq!(ran.res, vec![Deleted::Failed(format!("a{SEP}b{SEP}x: locked"))]);
        assert!([t, a, b, x].iter().all(|&k| fs.alive(k)));
        assert!(gone.iter().chain([&deep]).all(|&k| !fs.alive(k)));
        assert_eq!(ran.files, 4);
    }

    #[test]
    fn a_delete_that_did_not_happen_is_no_success() {
        let mut fs = Fake::new();
        let t = fs.dir(0, "t");
        let a = fs.dir(t, "a");
        let x = fs.file(a, "locked.js");
        fs.set(x, |n| n.stuck = true);
        let gone = [fs.file(a, "fine.js"), fs.file(t, "v"), fs.dir(t, "e")];
        let f = fs.file(0, "stuck.txt");
        fs.set(f, |n| n.stuck = true);
        let u = fs.dir(0, "u");
        fs.file(u, "w");
        fs.roots = vec![t, f, u];
        let told = Mutex::new(Vec::new());
        let start = |i: usize| match i {
            // a file target goes before the engine sees it, as on Windows
            1 => Start::Done(fs.delete(&0, &"stuck.txt".to_string()).map_or_else(|e| Deleted::Failed(e.to_string()), |_| Deleted::Done)),
            _ => Start::Folder(fs.roots[i]),
        };
        let res = delete_trees(&fs, &[0; 3], &start, &AtomicBool::new(false), &|_| {}, &|i, r| told.lock().push((i, r.clone())));
        let still = Deleted::Failed("still there".into());
        assert_eq!(res, vec![still.clone(), still.clone(), Deleted::Done]);
        let mut told = told.into_inner();
        told.sort_by_key(|x| x.0);
        assert_eq!(told, vec![(0, still.clone()), (1, still), (2, Deleted::Done)]);
        assert!([t, a, x, f].iter().all(|&k| fs.alive(k)) && gone.iter().chain([&u]).all(|&k| !fs.alive(k)));
    }

    #[test]
    fn errors_add_up_in_one_message() {
        let fs = Fake::new();
        let t = fs.dir(0, "t");
        for (i, up) in [t, fs.dir(t, "a"), fs.dir(t, "b")].into_iter().enumerate() {
            fs.file(up, "fine.txt");
            let l = fs.file(up, &format!("locked{i}"));
            fs.set(l, |n| n.locked = true);
        }
        let ran = run(&fs, &[t]);
        let [Deleted::Failed(e)] = &ran.res[..] else { panic!("{:?}", ran.res) };
        assert!(e.ends_with(": locked (and 2 more)"), "{e}");
        assert_eq!(ran.files, 3);
    }

    #[test]
    fn a_stop_midway_leaves_the_rest_whole() {
        let fs = Fake::new();
        let t = fs.dir(0, "t");
        let mut seed = 7;
        let files = grow(&fs, t, 0, &mut seed);
        assert!(files > 300, "{files}");
        let stop = AtomicBool::new(false);
        let seen = AtomicUsize::new(0);
        let ran = run_on(4, &fs, &[t], &stop, &|_| {
            if seen.fetch_add(1, Ordering::SeqCst) + 1 == 100 {
                stop.store(true, Ordering::SeqCst);
            }
        });
        assert_eq!(ran.res, vec![Deleted::Stopped(None)]);
        // what was underway still went, but no more
        assert!((100..120).contains(&ran.files), "{}", ran.files);
        assert!(fs.alive(t));
    }

    #[test]
    fn a_stop_before_the_start_starts_nothing() {
        let fs = Fake::new();
        let roots = [fs.dir(0, "t0"), fs.dir(0, "t1")];
        let mut seed = 3;
        let files: usize = roots.iter().map(|&r| grow(&fs, r, 0, &mut seed)).sum();
        let before = fs.count();
        let ran = run_on(4, &fs, &roots, &AtomicBool::new(true), &|_| {});
        assert_eq!(ran.res, vec![Deleted::NotStarted; 2]);
        assert_eq!((ran.starts, ran.files, ran.done), (0, 0, vec![1, 1]));
        assert_eq!(fs.count(), before);
        assert!(files > 0);
    }

    #[test]
    fn a_target_that_moves_stops() {
        let fs = Fake::new();
        let t = fs.dir(0, "t");
        for k in 0..3 {
            fs.file(t, &format!("f{k}"));
        }
        let subs: Vec<u32> = (0..10).map(|k| fs.dir(t, &format!("d{k}"))).collect();
        for &d in &subs {
            for k in 0..20 {
                fs.file(d, &format!("f{k}"));
            }
        }
        // one thread: the subfolders wait until the target's own files went
        let ran = run_on(1, &fs, &[t], &AtomicBool::new(false), &|_| fs.moved.store(true, Ordering::SeqCst));
        assert_eq!(ran.res, vec![Deleted::Moved(MOVED.into())]);
        assert_eq!(ran.files, 3);
        let st = fs.st.lock();
        assert!(subs.iter().all(|d| st.nodes[d].kids.len() == 20));
    }

    #[test]
    fn depth_needs_no_stack() {
        let fs = Fake::new();
        let t = fs.dir(0, "t");
        let mut at = t;
        for _ in 0..100_000 {
            at = fs.dir(at, "n");
        }
        fs.file(at, "deepest.txt");
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).stack_size(256 << 10).build().unwrap();
        let res = pool.install(|| delete_trees(&fs, &[0], &|_| Start::Folder(t), &AtomicBool::new(false), &|_| {}, &|_, _| {}));
        assert_eq!(res, vec![Deleted::Done]);
        assert_eq!(fs.count(), 1);
    }

    #[test]
    fn a_deep_chain_drops_without_recursing() {
        // the last holder of a deep folder can be a task that finished after the rest
        std::thread::Builder::new()
            .stack_size(256 << 10)
            .spawn(|| {
                let mut f = Folder::<Fake>::new(0, 0, None, None);
                for i in 0..100_000 {
                    f = Folder::new(0, i, Some("n".into()), Some(f));
                }
                drop(f);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn a_big_folder_uses_several_threads() {
        let fs = Fake { pause: Some(Duration::from_micros(100)), ..Fake::new() };
        let t = fs.dir(0, "t");
        for k in 0..4000 {
            fs.file(t, &format!("{k}"));
        }
        let ran = run(&fs, &[t]);
        assert_eq!((&ran.res[..], ran.files), (&[Deleted::Done][..], 4000));
        assert!(fs.peak.load(Ordering::SeqCst) >= 2, "{}", fs.peak.load(Ordering::SeqCst));
    }

    #[test]
    fn a_folder_turned_link_goes_as_itself() {
        let fs = Fake::new();
        let outside = fs.dir(0, "outside");
        let precious = fs.file(outside, "precious.txt");
        let t = fs.dir(0, "t");
        let sub = fs.dir(t, "sub");
        let turned = fs.link(sub, "was-a-folder");
        fs.set(turned, |n| n.turned = true);
        let ran = run(&fs, &[t]);
        assert_eq!((&ran.res[..], ran.files), (&[Deleted::Done][..], 1));
        assert!(!fs.listed(turned) && !fs.listed(outside));
        assert!(!fs.alive(t) && fs.alive(precious));
    }

    #[test]
    fn starts_that_finish_at_once() {
        let fs = Fake::new();
        let t = fs.dir(0, "t");
        fs.file(t, "a");
        let done: Vec<AtomicUsize> = (0..5).map(|_| AtomicUsize::new(0)).collect();
        // left alone or not found as they were to begin: told as such
        let start = |i: usize| match i {
            0 => Start::Done(Deleted::Failed("x".into())),
            1 => Start::Folder(t),
            2 => Start::Done(Deleted::Gone),
            3 => Start::Done(Deleted::Kept("changed".into())),
            _ => Start::Done(Deleted::Done),
        };
        let res = delete_trees(&fs, &[0; 5], &start, &AtomicBool::new(false), &|_| {}, &|i, _| {
            done[i].fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(res, vec![Deleted::Failed("x".into()), Deleted::Done, Deleted::Gone, Deleted::Kept("changed".into()), Deleted::Done]);
        assert!(done.iter().all(|d| d.load(Ordering::SeqCst) == 1));
    }

    #[test]
    fn last_task_of_a_folder_finishes_it_from_any_path() {
        for threads in [1, 4] {
            let fs = Fake::new();
            let mk = |name: &str, f: fn(&mut Node)| {
                let t = fs.dir(0, name);
                let s = fs.dir(t, "s");
                fs.set(s, f);
                (t, s)
            };
            let cases = [
                mk("vanishes", |n| n.vanishes = true),
                mk("turned", |n| (n.link, n.turned) = (true, true)),
                mk("open fails", |n| n.open_fails = true),
                mk("list fails", |n| n.list_fails = true),
                mk("root list fails", |_| {}),
            ];
            fs.set(cases[4].0, |n| n.list_fails = true);
            let roots: Vec<u32> = cases.iter().map(|c| c.0).collect();
            let ran = run_on(threads, &fs, &roots, &AtomicBool::new(false), &|_| {});
            let failed = |e: &str| Deleted::Failed(e.into());
            assert_eq!(ran.res, vec![Deleted::Done, Deleted::Done, failed("s: cannot open"), failed("s: cannot list"), failed("cannot list")]);
            assert_eq!(ran.files, 1);
            assert!(cases[..2].iter().all(|&(t, s)| !fs.alive(t) && !fs.alive(s)));
            assert!(cases[2..].iter().all(|&(t, s)| fs.alive(t) && fs.alive(s)));
        }
    }

    /// `n` folders of 100 files each in a new target below the root.
    fn big(fs: &Fake, name: &str, n: usize) -> u32 {
        let t = fs.dir(0, name);
        for d in 0..n {
            let d = fs.dir(t, &format!("d{d}"));
            for k in 0..100 {
                fs.file(d, &format!("f{k}.js"));
            }
        }
        t
    }

    #[test]
    fn big_targets_go_in_turn() {
        let fs = Fake::new();
        let mut roots: Vec<u32> = (0..3).map(|k| big(&fs, &format!("big{k}"), 30)).collect();
        let small = fs.dir(0, "small");
        fs.file(small, "f");
        roots.push(small);
        let files: Vec<AtomicUsize> = roots.iter().map(|_| AtomicUsize::new(0)).collect();
        // at each begin: the files gone from each target so far
        let seen = Mutex::new(vec![Vec::new(); roots.len()]);
        let start = |i: usize| {
            seen.lock()[i] = files.iter().map(|f| f.load(Ordering::SeqCst)).collect();
            Start::Folder(roots[i])
        };
        let on_file = |i: usize| {
            files[i].fetch_add(1, Ordering::SeqCst);
        };
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        let res = pool.install(|| delete_trees(&fs, &[3000, 3000, 3000, 1], &start, &AtomicBool::new(false), &on_file, &|_, _| {}));
        assert_eq!(res, vec![Deleted::Done; 4]);
        assert_eq!(fs.count(), 1);
        let seen = seen.into_inner();
        // each begins once less than WINDOW files are left in those under way
        assert!(seen[1][0] > 1000, "{:?}", seen[1]);
        assert!(seen[2][0] + seen[2][1] > 4000, "{:?}", seen[2]);
        assert!(seen[3][0] + seen[3][1] + seen[3][2] > 7000, "{:?}", seen[3]);
    }

    #[test]
    fn small_targets_begin_together() {
        let fs = Fake::new();
        let roots: Vec<u32> = (0..10)
            .map(|k| {
                let t = fs.dir(0, &format!("t{k}"));
                for f in 0..10 {
                    fs.file(t, &format!("f{f}"));
                }
                t
            })
            .collect();
        let starts = AtomicUsize::new(0);
        // each waits in its start for two more: only targets begun together get past
        let start = |i: usize| {
            starts.fetch_add(1, Ordering::SeqCst);
            let t0 = std::time::Instant::now();
            while starts.load(Ordering::SeqCst) < 3 && t0.elapsed() < Duration::from_secs(5) {
                std::thread::yield_now();
            }
            Start::Folder(roots[i])
        };
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        let t0 = std::time::Instant::now();
        let res = pool.install(|| delete_trees(&fs, &[10; 10], &start, &AtomicBool::new(false), &|_| {}, &|_, _| {}));
        assert!(t0.elapsed() < Duration::from_secs(4), "one at a time");
        assert_eq!(res, vec![Deleted::Done; 10]);
        assert_eq!(fs.count(), 1);
    }

    #[test]
    fn a_stop_leaves_the_targets_not_begun_whole() {
        let fs = Fake::new();
        let roots: Vec<u32> = (0..3).map(|k| big(&fs, &format!("t{k}"), 30)).collect();
        let before = fs.count();
        let stop = AtomicBool::new(false);
        let seen = AtomicUsize::new(0);
        let starts = AtomicUsize::new(0);
        let done = Mutex::new(Vec::new());
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        let res = pool.install(|| {
            delete_trees(
                &fs,
                &[3000; 3],
                &|i| {
                    starts.fetch_add(1, Ordering::SeqCst);
                    Start::Folder(roots[i])
                },
                &stop,
                &|_| {
                    if seen.fetch_add(1, Ordering::SeqCst) + 1 == 100 {
                        stop.store(true, Ordering::SeqCst);
                    }
                },
                &|i, r| done.lock().push((i, r.clone())),
            )
        });
        assert_eq!(res, vec![Deleted::Stopped(None), Deleted::NotStarted, Deleted::NotStarted]);
        assert_eq!(starts.into_inner(), 1);
        let mut done = done.into_inner();
        done.sort_by_key(|d| d.0);
        assert_eq!(done, vec![(0, Deleted::Stopped(None)), (1, Deleted::NotStarted), (2, Deleted::NotStarted)]);
        // only the first one lost something
        let gone = seen.into_inner();
        assert!((100..120).contains(&gone), "{gone}");
        assert!(fs.count() < before - 99 && roots.iter().all(|&r| fs.alive(r)));
        let st = fs.st.lock();
        assert!(roots[1..].iter().all(|r| st.nodes[r].kids.len() == 30 && st.nodes[r].kids.iter().all(|d| st.nodes[d].kids.len() == 100)));
    }

    #[test]
    fn what_is_a_folder_to_empty() {
        const DIR: u32 = 0x10;
        const REPARSE: u32 = 0x400;
        // plain folders, read-only or hidden ones too; files never
        assert!(real_folder(DIR, None) && real_folder(DIR | 0x1 | 0x2, Some(0)));
        assert!(!real_folder(0x20, None) && !real_folder(0x20 | REPARSE, Some(0x8000_0013)));
        // the folder itself: cloud placeholders (any of their tags), dedup, projected file system
        for tag in [0x9000_001A, 0x9000_101A, 0x9000_F01A, 0x8000_0013, 0x9000_001C] {
            assert!(real_folder(DIR | REPARSE, Some(tag)), "{tag:#x}");
        }
        // somewhere else: junctions, symbolic links, WSL links, container links; or not known
        for tag in [0xA000_0003, 0xA000_000C, 0xA000_001D, 0xA000_0027, 0] {
            assert!(!real_folder(DIR | REPARSE, Some(tag)), "{tag:#x}");
        }
        assert!(!real_folder(DIR | REPARSE, None));
    }
}
