//! Keeping what the user looks at when a volume's tree is replaced: a rescan
//! numbers every node anew, and the inside of a WSL disk only comes back when
//! it is grafted again, a moment later.

use crate::state::{ScopeHold, View};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use std::hash::{Hash, Hasher};
use strata_core::insights::Analysis;
use strata_core::tree::{flags, Tree, NONE};

/// Expanded folders kept across a tree change, shallowest first.
pub const KEEP_EXPANDED: usize = 20_000;

/// Key of per-item sidebar state (see `view_side::sel_key`): volume, insight, node, label.
pub type SelKey = (usize, u64, u32, u64);

/// Finds nodes of one tree in another by path, walking each shared ancestor once.
pub struct Remap<'a> {
    old: &'a Tree,
    new: &'a Tree,
    same_ids: bool,
    memo: FxHashMap<u32, u32>,
    /// Children by name of the big folders of the new tree looked into.
    index: FxHashMap<u32, FxHashMap<&'a [u8], u32>>,
}

impl<'a> Remap<'a> {
    /// `same_ids`: the new tree is the old one changed in place, so an id
    /// that still names the same entry is taken as it is.
    pub fn new(old: &'a Tree, new: &'a Tree, same_ids: bool) -> Self {
        Remap { old, new, same_ids, memo: FxHashMap::default(), index: FxHashMap::default() }
    }

    /// The node at `id`'s path in the new tree.
    pub fn get(&mut self, id: u32) -> Option<u32> {
        let (old, new) = (self.old, self.new);
        if id as usize >= old.nodes.len() {
            return None;
        }
        if self.same_ids && (id as usize) < new.nodes.len() && old.node(id).parent == new.node(id).parent && old.name_bytes(id) == new.name_bytes(id) {
            return (new.node(id).flags & flags::DELETED == 0).then_some(id);
        }
        // up to the nearest ancestor placed already, then down by name
        let mut chain = Vec::new();
        let mut cur = id;
        let mut at = loop {
            if cur == old.root {
                break new.root;
            }
            if let Some(&m) = self.memo.get(&cur) {
                break m;
            }
            chain.push(cur);
            match old.parent(cur) {
                Some(p) => cur = p,
                None => break NONE,
            }
        };
        for &c in chain.iter().rev() {
            if at != NONE {
                at = self.child(at, old.name_bytes(c)).unwrap_or(NONE);
            }
            self.memo.insert(c, at);
        }
        (at != NONE).then_some(at)
    }

    /// The child of `dir` in the new tree named `name`, the same case first
    /// (Linux names are case-sensitive).
    fn child(&mut self, dir: u32, name: &[u8]) -> Option<u32> {
        let t = self.new;
        let kids = t.children(dir);
        let live = |c: &&u32| t.node(**c).flags & flags::DELETED == 0;
        // big folders get an index: thousands of expanded folders can sit in one
        let exact = if kids.len() > 32 {
            let idx = self.index.entry(dir).or_insert_with(|| {
                let mut m = FxHashMap::default();
                for &k in kids.iter().filter(live) {
                    m.entry(t.name_bytes(k)).or_insert(k);
                }
                m
            });
            idx.get(name).copied()
        } else {
            kids.iter().filter(live).find(|&&c| t.name_bytes(c) == name).copied()
        };
        exact.or_else(|| kids.iter().filter(live).find(|&&c| t.name_bytes(c).eq_ignore_ascii_case(name)).copied())
    }

    /// The deepest node on the way to `id` the new tree still has.
    pub fn nearest(&mut self, id: u32) -> u32 {
        let mut cur = id;
        while (cur as usize) < self.old.nodes.len() {
            if let Some(n) = self.get(cur) {
                return n;
            }
            match self.old.parent(cur) {
                Some(p) => cur = p,
                None => break,
            }
        }
        self.new.root
    }

    /// Like `nearest`, but something the treemap can show inside.
    fn folder(&mut self, id: u32) -> u32 {
        let (n, t) = (self.nearest(id), self.new);
        if t.is_dir(n) || t.node(n).child_count > 0 {
            n
        } else {
            t.parent(n).unwrap_or(t.root)
        }
    }
}

/// What a tree change could not place, by path. It is tried again after each
/// later change of the volume's tree (a WSL interior grafted again) until it
/// resolves or nothing more is coming; a part the user changed in between is
/// dropped, never overridden.
#[derive(Default)]
pub struct Restore {
    location: Option<String>,
    selected: Option<String>,
    anchor: Option<String>,
    multi: Vec<String>,
    expanded: Vec<String>,
    /// Back and forward entries: (index in the stack, path).
    back: Vec<(usize, String)>,
    fwd: Vec<(usize, String)>,
    /// Scope of the sidebar hold.
    hold: Option<String>,
    /// First row of the tree table and how far it was scrolled past.
    top: Option<(String, f32)>,
    /// The view as the restore left it.
    shown: Shown,
}

#[derive(Default)]
struct Shown {
    location: u32,
    selected: Option<u32>,
    anchor: Option<u32>,
    multi: FxHashSet<u32>,
    back: Vec<u32>,
    fwd: Vec<u32>,
    hold: Option<ScopeHold>,
    top: Option<u32>,
}

impl Restore {
    pub fn is_empty(&self) -> bool {
        self.location.is_none()
            && self.selected.is_none()
            && self.anchor.is_none()
            && self.multi.is_empty()
            && self.expanded.is_empty()
            && self.back.is_empty()
            && self.fwd.is_empty()
            && self.hold.is_none()
            && self.top.is_none()
    }

    /// Folders collapsed by the user stay collapsed when their insides come back.
    pub fn forget_expanded(&mut self) {
        self.expanded.clear();
    }

    /// Drops the parts the user changed since the restore last set the view.
    fn keep_unchanged(&mut self, v: &View) {
        let s = &self.shown;
        if v.location != s.location {
            self.location = None;
        }
        if v.selected != s.selected || v.anchor != s.anchor || v.multi != s.multi {
            self.selected = None;
            self.anchor = None;
            self.multi.clear();
        }
        if v.back != s.back {
            self.back.clear();
        }
        if v.fwd != s.fwd {
            self.fwd.clear();
        }
        if v.hold != s.hold || v.selected != s.selected || v.location != s.location {
            self.hold = None;
        }
        if v.top.map(|t| t.0) != s.top {
            self.top = None;
        }
    }

    /// Adds what `newer` could not place where this one has nothing (the older wish wins).
    fn merge(&mut self, newer: Restore) {
        self.location = self.location.take().or(newer.location);
        if self.selected.is_none() && self.anchor.is_none() && self.multi.is_empty() {
            (self.selected, self.anchor, self.multi) = (newer.selected, newer.anchor, newer.multi);
        }
        let have: FxHashSet<String> = self.expanded.iter().cloned().collect();
        self.expanded.extend(newer.expanded.into_iter().filter(|p| !have.contains(p)));
        for (mine, theirs) in [(&mut self.back, newer.back), (&mut self.fwd, newer.fwd)] {
            for e in theirs {
                if !mine.iter().any(|m| m.0 == e.0) {
                    mine.push(e);
                }
            }
        }
        self.hold = self.hold.take().or(newer.hold);
        self.top = self.top.take().or(newer.top);
    }

    /// Puts back what tree `t` (generation `gen`) has now.
    fn apply(&mut self, t: &Tree, v: &mut View, gen: u64) {
        let find = |p: &str| t.resolve(p);
        let target = v.selected.unwrap_or(v.location);
        if let Some(n) = self.location.as_deref().and_then(find).filter(|&n| t.is_dir(n) || t.node(n).child_count > 0) {
            v.location = n;
            self.location = None;
        }
        if let Some(n) = self.selected.as_deref().and_then(find) {
            v.selected = Some(n);
            self.selected = None;
        }
        if let Some(n) = self.anchor.as_deref().and_then(find) {
            v.anchor = Some(n);
            self.anchor = None;
        }
        // a hold kept for the stand-in follows the selection back
        if let Some(h) = v.hold.as_mut().filter(|h| h.target == target) {
            h.target = v.selected.unwrap_or(v.location);
        }
        self.multi.retain(|p| find(p).map(|n| v.multi.insert(n)).is_none());
        self.expanded.retain(|p| find(p).map(|n| v.expanded.insert(n)).is_none());
        for (list, stack) in [(&mut self.back, &mut v.back), (&mut self.fwd, &mut v.fwd)] {
            list.retain(|(i, p)| match find(p) {
                Some(n) => {
                    if let Some(x) = stack.get_mut(*i) {
                        *x = n;
                    }
                    false
                }
                None => true,
            });
        }
        if let Some(n) = self.hold.as_deref().and_then(find) {
            v.hold = Some(ScopeHold { gen, target: v.selected.unwrap_or(v.location), scope: n });
            self.hold = None;
        }
        if let Some((n, f)) = self.top.as_ref().and_then(|(p, f)| find(p).map(|n| (n, *f))) {
            v.top = Some((n, f));
            v.keep_top = v.top;
            self.top = None;
        }
        self.shown = Shown {
            location: v.location,
            selected: v.selected,
            anchor: v.anchor,
            multi: v.multi.clone(),
            back: v.back.clone(),
            fwd: v.fwd.clone(),
            hold: v.hold,
            top: v.top.map(|t| t.0),
        };
    }
}

/// Moves the view from `old` (generation `gen`) onto `new` (installed as
/// `gen + 1`), together with what an earlier change still had to put back,
/// and keeps whatever is still missing in `v.restore`. `same_ids`: see
/// `Remap`. With `fallback` (a rescan) a selection that is gone moves to its
/// nearest ancestor; after a cleanup it stays empty, so Del never moves on to
/// the parent, and nothing is waited for.
pub fn carry(old: &Tree, new: &Tree, v: &mut View, gen: u64, same_ids: bool, fallback: bool) {
    let pending = v.restore.take().map(|mut r| {
        r.keep_unchanged(v);
        r
    });
    let fresh = carry_view(old, new, v, gen, same_ids, fallback);
    let mut r = match pending {
        Some(mut r) => {
            r.merge(fresh);
            *r
        }
        None => fresh,
    };
    r.apply(new, v, gen + 1);
    v.restore = (!r.is_empty()).then(|| Box::new(r));
}

/// Moves the view onto a new tree and returns what it could not place (see `carry`).
fn carry_view(old: &Tree, new: &Tree, v: &mut View, gen: u64, same_ids: bool, fallback: bool) -> Restore {
    let mut r = Remap::new(old, new, same_ids);
    let mut rest = Restore::default();
    let path = |n: u32| ((n as usize) < old.nodes.len()).then(|| old.path(n));
    let target = v.selected.unwrap_or(v.location);
    let loc = v.location;
    v.location = match r.get(loc) {
        // a WSL disk shown from inside is a plain file until its interior is grafted again
        Some(n) if new.is_dir(n) || new.node(n).child_count > 0 || old.node(loc).child_count == 0 => n,
        _ => {
            rest.location = path(loc);
            r.folder(loc)
        }
    };
    if let Some(s) = v.selected {
        v.selected = r.get(s);
        if v.selected.is_none() && fallback {
            rest.selected = path(s);
            v.selected = Some(r.nearest(s));
        }
    }
    if let Some(a) = v.anchor {
        v.anchor = r.get(a);
        if v.anchor.is_none() {
            rest.anchor = path(a);
        }
    }
    for n in std::mem::take(&mut v.multi) {
        match r.get(n) {
            Some(m) => {
                v.multi.insert(m);
            }
            None => rest.multi.extend(path(n)),
        }
    }
    // the shallowest first: they decide what shows at all
    let mut exp: Vec<(usize, u32)> = v.expanded.iter().filter(|&&n| (n as usize) < old.nodes.len()).map(|&n| (old.depth(n), n)).collect();
    exp.sort_unstable();
    v.expanded.clear();
    v.expanded.insert(new.root);
    for &(_, n) in exp.iter().take(KEEP_EXPANDED) {
        match r.get(n) {
            Some(m) => {
                v.expanded.insert(m);
            }
            None => rest.expanded.extend(path(n)),
        }
    }
    // open folded rows stay open where their folder still is
    v.folds_open = std::mem::take(&mut v.folds_open).into_iter().filter_map(|n| r.get(n)).collect();
    // entries that are gone go to the folder around them, so the stacks keep their places
    for (stack, list) in [(&mut v.back, &mut rest.back), (&mut v.fwd, &mut rest.fwd)] {
        for (i, n) in stack.iter_mut().enumerate() {
            if let Some(m) = r.get(*n) {
                *n = m;
            } else {
                list.extend(path(*n).map(|p| (i, p)));
                *n = r.folder(*n);
            }
        }
    }
    if let Some(h) = v.hold.take().filter(|h| h.gen == gen && h.target == target) {
        match r.get(h.scope) {
            Some(s) => v.hold = Some(ScopeHold { gen: gen + 1, target: v.selected.unwrap_or(v.location), scope: s }),
            None => rest.hold = path(h.scope),
        }
    }
    if let Some((n, frac)) = v.top {
        v.top = Some(match r.get(n) {
            Some(m) => (m, frac),
            None => {
                rest.top = path(n).map(|p| (p, frac));
                // the rows below move up into the place of the ones that are gone
                let at = if v.rows_key.0 == gen { v.row_of(n) } else { None };
                let next = at.and_then(|i| v.rows[i + 1..].iter().filter(|x| !x.fold).take(500).find_map(|x| r.get(x.n)));
                (next.unwrap_or_else(|| r.nearest(n)), 0.0)
            }
        });
        v.keep_top = v.top;
    }
    v.scroll_to = v.scroll_to.and_then(|n| r.get(n));
    // the rows hold ids of the old tree until they are built again
    v.rows.clear();
    if fallback {
        rest
    } else {
        Restore::default()
    }
}

const PARKED: usize = 1 << (usize::BITS - 1);

fn parked(k: SelKey, path: u64) -> SelKey {
    (k.0 | PARKED, k.1, 0, k.3 ^ path.rotate_left(17))
}

fn path_hash(t: &Tree, n: u32) -> u64 {
    let mut h = FxHasher::default();
    t.path(n).hash(&mut h);
    h.finish()
}

/// Moves per-item sidebar state of volume `vi` (ticks, chosen clean modes)
/// onto a new analysis. Entries keyed by node ids of `from` (the tree the
/// previous analysis was shown on) are parked by path; parked entries whose
/// item `to` lists get their node id back; with `settle` (no more grafts
/// coming) whatever is still parked is dropped.
pub fn carry_keys<V>(map: &mut FxHashMap<SelKey, V>, vi: usize, from: Option<&Tree>, to: Option<(&Tree, &Analysis)>, settle: bool) {
    if let Some(t) = from {
        let keys: Vec<SelKey> = map.keys().filter(|k| k.0 == vi && (k.2 as usize) < t.nodes.len()).copied().collect();
        for k in keys {
            if let Some(x) = map.remove(&k) {
                map.insert(parked(k, path_hash(t, k.2)), x);
            }
        }
    }
    if let Some((t, a)) = to.filter(|_| map.keys().any(|k| k.0 == vi | PARKED)) {
        for ins in &a.insights {
            for i in 0..ins.items.len() {
                let k = crate::view_side::sel_key(vi, ins, i);
                if let Some(x) = map.remove(&parked(k, path_hash(t, k.2))) {
                    map.insert(k, x);
                }
            }
        }
    }
    if settle {
        map.retain(|k, _| k.0 != vi | PARKED);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view_side::sel_key;
    use strata_core::insights::{self, Env, WslCards};
    use strata_core::tree::{TreeBuilder, TreeInfo};

    const MB: u64 = 1 << 20;
    const T: u32 = 20_000_000;

    fn dir(b: &mut TreeBuilder, p: u32, n: &str) -> u32 {
        b.push(p, n, flags::DIR, 0, 0, T)
    }

    /// C: with a Rust project and a WSL disk; `pad` puts a big folder first
    /// so every other node gets another id, `src` is a folder a rescan can lose.
    fn win(pad: bool, src: bool) -> Tree {
        let mut b = TreeBuilder::new(true);
        let r = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        if pad {
            let p = dir(&mut b, r, "Aaa");
            b.push(p, "big.bin", 0, 500 * MB, 500 * MB, T);
        }
        let users = dir(&mut b, r, "Users");
        let sam = dir(&mut b, users, "sam");
        let code = dir(&mut b, sam, "code");
        let api = dir(&mut b, code, "api");
        b.push(api, "Cargo.toml", 0, 1000, 4096, T);
        let tg = dir(&mut b, api, "target");
        b.push(tg, "app.rlib", 0, 900 * MB, 900 * MB, T);
        if src {
            let s = dir(&mut b, api, "src");
            b.push(s, "main.rs", 0, 1000, 4096, T);
        }
        let w = dir(&mut b, r, "wsl");
        b.push(w, "ext4.vhdx", 0, 2048 * MB, 2048 * MB, T);
        b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() })
    }

    /// The distro's inside, as a WSL scan returns it.
    fn linux() -> Tree {
        let mut b = TreeBuilder::new(false);
        let r = b.push(NONE, "/", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        let home = dir(&mut b, r, "home");
        let me = dir(&mut b, home, "me");
        let api = dir(&mut b, me, "api");
        b.push(api, "Cargo.toml", 0, 1000, 4096, T);
        let tg = dir(&mut b, api, "target");
        b.push(tg, "app.rlib", 0, 700 * MB, 700 * MB, T);
        let info = strata_core::codec::HelperInfo { total_bytes: 1 << 40, free_bytes: (1 << 40) - (1 << 30), used_bytes: 1 << 30, ..Default::default() };
        strata_core::wsl::wrap_for_graft(b, &info, 2048 * MB, "Ubuntu")
    }

    fn grafted(mut t: Tree, inner: &Tree) -> Tree {
        let v = t.resolve("wsl\\ext4.vhdx").unwrap();
        t.graft(v, inner, "Ubuntu");
        t
    }

    /// `path` selected, shown in its folder, with the way there expanded.
    fn view_at(t: &Tree, path: &str) -> View {
        let n = t.resolve(path).unwrap();
        let mut v = View { location: t.parent(n).unwrap(), selected: Some(n), anchor: Some(n), ..Default::default() };
        v.expanded.insert(t.root);
        v.expanded.extend(t.ancestors(n));
        v
    }

    const API: &str = "Users\\sam\\code\\api";
    const LAPI: &str = "\\\\wsl.localhost\\Ubuntu\\home\\me\\api";

    #[test]
    fn a_selection_that_is_gone_moves_to_its_folder_after_a_rescan() {
        let old = win(false, true);
        let new = win(true, false);
        assert_ne!(old.resolve(API), new.resolve(API), "the rescan numbers everything anew");
        let mut v = view_at(&old, "Users\\sam\\code\\api\\src\\main.rs");
        v.top = Some((old.resolve(API).unwrap(), 5.0));
        carry(&old, &new, &mut v, 1, false, true);
        let api = new.resolve(API).unwrap();
        assert_eq!(v.selected, Some(api));
        assert_eq!(v.location, api);
        assert_eq!(v.anchor, None);
        let want: FxHashSet<u32> = std::iter::once(api).chain(new.ancestors(api)).collect();
        assert_eq!(v.expanded, want);
        assert_eq!(v.keep_top, Some((api, 5.0)));
        // nothing on the way: "src" will not come back with a graft, but the volume decides when to stop waiting
        assert!(v.restore.is_some());
        // after a cleanup the selection stays empty, so Del never moves on to the parent
        let mut v = view_at(&old, "Users\\sam\\code\\api\\src\\main.rs");
        carry(&old, &new, &mut v, 1, false, false);
        assert_eq!(v.selected, None);
        assert_eq!(v.location, api);
        assert!(v.restore.is_none());
    }

    #[test]
    fn the_view_inside_wsl_comes_back_with_the_graft() {
        let inner = linux();
        let old = grafted(win(false, true), &inner);
        let sel = old.resolve(&format!("{LAPI}\\target")).unwrap();
        let mut v = view_at(&old, &format!("{LAPI}\\target"));
        let lhome = old.resolve("\\\\wsl.localhost\\Ubuntu\\home").unwrap();
        v.back = vec![old.root, lhome];
        v.hold = Some(ScopeHold { gen: 1, target: sel, scope: old.parent(sel).unwrap() });
        v.top = Some((lhome, 3.0));
        // F5: the Windows tree comes first, the distro is looked inside again later
        let fresh = win(true, true);
        carry(&old, &fresh, &mut v, 1, false, true);
        let vhdx = fresh.resolve("wsl\\ext4.vhdx").unwrap();
        assert_eq!(v.selected, Some(vhdx));
        assert_eq!(v.location, fresh.resolve("wsl").unwrap(), "a folder, not the disk file");
        assert_eq!(v.back, vec![fresh.root, fresh.resolve("wsl").unwrap()]);
        assert_eq!(v.hold, None);
        assert!(v.restore.is_some());
        let mut v2 = View { restore: None, ..view_at(&old, &format!("{LAPI}\\target")) };
        carry(&old, &fresh, &mut v2, 1, false, true);
        let mut v4 = view_at(&old, &format!("{LAPI}\\target"));
        v4.hold = Some(ScopeHold { gen: 1, target: sel, scope: old.root });
        carry(&old, &fresh, &mut v4, 1, false, true);
        assert_eq!(v4.hold, Some(ScopeHold { gen: 2, target: vhdx, scope: fresh.root }));
        // zoomed into the disk: its folder until the disk has an inside again
        let mut v3 = View { location: old.resolve("wsl\\ext4.vhdx").unwrap(), ..Default::default() };
        carry(&old, &fresh, &mut v3, 1, false, true);
        assert_eq!(v3.location, fresh.resolve("wsl").unwrap());
        // meanwhile the user picks something else on one copy of the view
        v2.selected = fresh.resolve("Users");
        v2.anchor = v2.selected;
        let full = grafted(fresh.clone(), &inner);
        let at = |p: &str| full.resolve(p).unwrap();
        carry(&fresh, &full, &mut v, 2, true, true);
        carry(&fresh, &full, &mut v2, 2, true, true);
        let sel = at(&format!("{LAPI}\\target"));
        assert_eq!(v.selected, Some(sel));
        assert_eq!(v.anchor, Some(sel));
        assert_eq!(v.location, at(LAPI));
        assert!(v.expanded.contains(&at(LAPI)) && v.expanded.contains(&at("\\\\wsl.localhost\\Ubuntu\\home")));
        assert_eq!(v.back, vec![full.root, at("\\\\wsl.localhost\\Ubuntu\\home")]);
        assert_eq!(v.hold, Some(ScopeHold { gen: 3, target: sel, scope: at(LAPI) }));
        assert_eq!(v.keep_top, Some((at("\\\\wsl.localhost\\Ubuntu\\home"), 3.0)));
        assert!(v.restore.is_none());
        carry(&fresh, &full, &mut v3, 2, true, true);
        assert_eq!(v3.location, at("wsl\\ext4.vhdx"));
        // "Whole drive" held for a selection inside the disk lasts through both
        carry(&fresh, &full, &mut v4, 2, true, true);
        assert_eq!(v4.hold, Some(ScopeHold { gen: 3, target: at(&format!("{LAPI}\\target")), scope: full.root }));
        // what the user changed in between stays; the rest comes back
        assert_eq!(v2.selected, full.resolve("Users"));
        assert_eq!(v2.location, at(LAPI));
    }

    #[test]
    fn the_cap_on_expanded_folders_keeps_the_shallowest() {
        let build = |pad: bool| {
            let mut b = TreeBuilder::new(true);
            let r = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
            b.root = r;
            if pad {
                dir(&mut b, r, "0pad");
            }
            for i in 0..3 {
                let top = dir(&mut b, r, &format!("T{i}"));
                for j in 0..10 {
                    let u = dir(&mut b, top, &format!("U{j}"));
                    if i == 0 && j == 0 {
                        for k in 0..KEEP_EXPANDED + 500 {
                            let d = dir(&mut b, u, &format!("D{k}"));
                            b.push(d, "f", 0, 10, 4096, T);
                        }
                    }
                }
            }
            b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() })
        };
        let (old, new) = (build(false), build(true));
        let mut v = View { location: old.root, ..Default::default() };
        v.expanded = (0..old.nodes.len() as u32).filter(|&n| old.is_dir(n)).collect();
        assert!(v.expanded.len() > KEEP_EXPANDED);
        carry(&old, &new, &mut v, 1, false, true);
        assert!(v.expanded.len() <= KEEP_EXPANDED + 1);
        for n in (0..new.nodes.len() as u32).filter(|&n| new.is_dir(n) && new.depth(n) <= 2 && new.name(n) != "0pad") {
            assert!(v.expanded.contains(&n), "{}", new.path(n));
        }
    }

    #[test]
    fn ticks_follow_their_items_by_path() {
        let env = Env { now: 30_000_000, min_bytes: 1, user: Some("me".into()), large_file: 1 << 30, ..Default::default() };
        let inner = linux();
        let old = grafted(win(false, true), &inner);
        let a_old = insights::analyze(&old, &env);
        // everything unticked (the defaults are ticked)
        let mut ticks: FxHashMap<SelKey, bool> = FxHashMap::default();
        // and another clean mode picked for each (same keys, another value type)
        let mut modes: FxHashMap<SelKey, usize> = FxHashMap::default();
        for ins in &a_old.insights {
            for i in 0..ins.items.len() {
                ticks.insert(sel_key(0, ins, i), false);
                modes.insert(sel_key(0, ins, i), 1);
            }
        }
        let had: FxHashSet<String> = a_old.insights.iter().flat_map(|i| i.items.iter()).map(|it| old.path(it.node)).collect();
        // every item that was there before is still unticked
        let unticked = |m: &FxHashMap<SelKey, bool>, t: &Tree, a: &Analysis| {
            let mut n = 0;
            for ins in &a.insights {
                for (i, it) in ins.items.iter().enumerate().filter(|(_, it)| had.contains(&t.path(it.node))) {
                    assert_eq!(m.get(&sel_key(0, ins, i)), Some(&false), "{} {}", ins.id, it.label);
                    n += 1;
                }
            }
            n
        };
        let wsl_items = |t: &Tree, a: &Analysis| a.insights.iter().flat_map(|i| i.items.iter()).filter(|it| t.graft_of(it.node).is_some()).count();
        assert!(wsl_items(&old, &a_old) > 0);
        let all = unticked(&ticks, &old, &a_old);
        // F5: the Windows tree, numbered anew, the distro not back yet
        let fresh = win(true, true);
        let a_fresh = insights::analyze(&fresh, &env);
        let node_of = |a: &Analysis| a.insights.iter().find(|i| i.id == "rust-target").unwrap().items[0].node;
        assert_ne!(node_of(&a_old), node_of(&a_fresh));
        carry_keys(&mut ticks, 0, Some(&old), Some((&fresh, &a_fresh)), false);
        carry_keys(&mut modes, 0, Some(&old), Some((&fresh, &a_fresh)), false);
        assert!(unticked(&ticks, &fresh, &a_fresh) > 0);
        // then the inside of the distro: its items get their ticks back
        let full = grafted(fresh.clone(), &inner);
        let a_full = insights::analyze(&full, &env);
        assert!(wsl_items(&full, &a_full) > 0);
        carry_keys(&mut ticks, 0, None, Some((&full, &a_full)), true);
        carry_keys(&mut modes, 0, None, Some((&full, &a_full)), true);
        assert_eq!(unticked(&ticks, &full, &a_full), all);
        assert_eq!(modes.len(), all);
        assert!(a_full.insights.iter().all(|ins| (0..ins.items.len()).all(|i| !had.contains(&full.path(ins.items[i].node)) || modes.get(&sel_key(0, ins, i)) == Some(&1))));
        assert!(ticks.keys().all(|k| k.0 == 0), "nothing left parked");
        // WSL items in their own cards or merged with Windows: the same ticks
        let merged = insights::analyze(&full, &Env { wsl_cards: WslCards::Merged, ..env.clone() });
        assert!(merged.insights.iter().all(|i| !i.id.contains("@wsl:") || i.category == insights::Category::Wsl));
        assert_eq!(unticked(&ticks, &full, &merged), all);
    }

    #[test]
    fn carrying_a_big_view_is_quick() {
        let (t, _) = strata_core::demo::build(42);
        let (dirs, _, _) = crate::view_center::expand_within(&t, t.root, 5_000, 100_000);
        let mut v = View { location: t.root, ..Default::default() };
        v.expanded = dirs.into_iter().chain(std::iter::once(t.root)).collect();
        let e = v.expanded.len();
        // ids are not trusted: everything goes by path
        let t0 = std::time::Instant::now();
        carry(&t, &t, &mut v, 1, false, true);
        let ms_e = t0.elapsed().as_millis();
        v.multi = (0..t.nodes.len() as u32).step_by(25).filter(|&n| t.node(n).flags & flags::DELETED == 0).take(50_000).collect();
        let m = v.multi.len();
        let t0 = std::time::Instant::now();
        carry(&t, &t, &mut v, 2, false, true);
        let ms = t0.elapsed().as_millis();
        println!("{} nodes: {e} expanded carried in {ms_e} ms; with {m} picked too in {ms} ms", t.nodes.len());
        assert_eq!((v.expanded.len(), v.multi.len()), (e, m));
        assert!(ms < 3000, "{ms} ms");
    }
}
