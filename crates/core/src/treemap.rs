//! Treemap geometry and colour classes, free of any UI. Folders are drawn as
//! boxes ("containers") down to a number of levels, small items collapse into
//! one "+N more" tile, and every tile gets a class under the Type, Age and
//! Cleanup colourings. The app rasterises the result on a worker thread.

use crate::insights::Safety;
use crate::kind::Kind;
use crate::tree::{flags, Tree, AGE_UNKNOWN, NONE};
use rustc_hash::{FxHashMap, FxHashSet};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TmRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl TmRect {
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        TmRect { x0, y0, x1, y1 }
    }
    pub fn w(&self) -> f32 {
        self.x1 - self.x0
    }
    pub fn h(&self) -> f32 {
        self.y1 - self.y0
    }
    pub fn area(&self) -> f32 {
        self.w().max(0.0) * self.h().max(0.0)
    }
    pub fn min_side(&self) -> f32 {
        self.w().min(self.h())
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }
    pub fn shrink(&self, d: f32) -> TmRect {
        TmRect { x0: self.x0 + d, y0: self.y0 + d, x1: self.x1 - d, y1: self.y1 - d }
    }
    /// Edges on whole pixels (halves round up), so neighbours that were at
    /// least a pixel apart stay apart.
    pub fn snap(&self) -> TmRect {
        let s = |v: f32| (v + 0.5).floor();
        TmRect { x0: s(self.x0), y0: s(self.y0), x1: s(self.x1), y1: s(self.y1) }
    }
}

fn worst(row_sum: f64, row_min: f64, row_max: f64, side: f64) -> f64 {
    let s2 = row_sum * row_sum;
    let w2 = side * side;
    (w2 * row_max / s2).max(s2 / (w2 * row_min))
}

/// Squarified layout of `sizes` (areas, largest first) in `r`. Appends one
/// rect per size to `out` (empty ones when the space ran out) and, per row,
/// its first index and the part of `r` still free before the row was placed.
pub fn squarify(sizes: &[f64], r: TmRect, out: &mut Vec<TmRect>, rows: &mut Vec<(usize, TmRect)>) {
    let base = out.len();
    let mut x0 = r.x0 as f64;
    let mut y0 = r.y0 as f64;
    let x1 = r.x1 as f64;
    let y1 = r.y1 as f64;
    let mut i = 0usize;
    while i < sizes.len() {
        let w = x1 - x0;
        let h = y1 - y0;
        if w <= 0.0 || h <= 0.0 {
            break;
        }
        rows.push((i, TmRect::new(x0 as f32, y0 as f32, x1 as f32, y1 as f32)));
        let side = w.min(h);
        // grow the row while the worst aspect ratio improves
        let mut sum = sizes[i];
        let mut mn = sizes[i];
        let mut mx = sizes[i];
        let mut j = i + 1;
        let mut cur_worst = worst(sum, mn, mx, side);
        while j < sizes.len() {
            let a = sizes[j];
            let ns = sum + a;
            let nmn = mn.min(a);
            let nmx = mx.max(a);
            let nw = worst(ns, nmn, nmx, side);
            if nw > cur_worst {
                break;
            }
            sum = ns;
            mn = nmn;
            mx = nmx;
            cur_worst = nw;
            j += 1;
        }
        let last_row = j >= sizes.len();
        if w >= h {
            // vertical strip on the left
            let strip = if last_row { w } else { sum / h };
            let mut yy = y0;
            for (k, &a) in sizes[i..j].iter().enumerate() {
                let hh = if k + 1 == j - i { y1 - yy } else { a / strip };
                out.push(TmRect::new(x0 as f32, yy as f32, (x0 + strip) as f32, (yy + hh) as f32));
                yy += hh;
            }
            x0 += strip;
        } else {
            let strip = if last_row { h } else { sum / w };
            let mut xx = x0;
            for (k, &a) in sizes[i..j].iter().enumerate() {
                let ww = if k + 1 == j - i { x1 - xx } else { a / strip };
                out.push(TmRect::new(xx as f32, y0 as f32, (xx + ww) as f32, (y0 + strip) as f32));
                xx += ww;
            }
            y0 += strip;
        }
        i = j;
    }
    let empty = TmRect::new(x0 as f32, y0 as f32, x0 as f32, y0 as f32);
    out.resize(base + sizes.len(), empty);
}

// Metrics in points (× ppp), indexed by depth.min(4).
const FIELD_PAD: f32 = 6.0;
/// Gap between the children of a depth-(d − 1) folder.
const GAP: [f32; 5] = [0.0, 6.0, 3.0, 2.0, 1.5];
/// Inner padding of a depth-d panel.
const PAD: [f32; 5] = [0.0, 4.0, 3.0, 2.0, 1.0];
const RAD: [f32; 5] = [12.0, 10.0, 7.0, 5.0, 4.0];
const SMALL_SIDE: f32 = 5.0;
const SMALL_AREA: f32 = 150.0;
const OPEN_SIDE: f32 = 30.0;
const OPEN_AREA: f32 = 2400.0;

/// Height of a depth-`depth` panel's header strip in pixels (0: none).
pub fn header(depth: u8, w: f32, h: f32, ppp: f32) -> f32 {
    let (w, h) = (w / ppp, h / ppp);
    let pt = match depth {
        1 if w >= 76.0 && h >= 64.0 => 26.0,
        2 if w >= 92.0 && h >= 54.0 => 20.0,
        // deeper boxes keep their name when they are large
        3.. if w >= 110.0 && h >= 70.0 => 16.0,
        _ => 0.0,
    };
    (pt * ppp).round()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    /// How many folder levels deep the map goes, 1..=4 (0: all); all but
    /// the deepest are boxes with a header.
    pub levels: u8,
    /// Physical pixels per point.
    pub ppp: f32,
    pub show_free: bool,
}

impl Default for Style {
    fn default() -> Self {
        Style { levels: 3, ppp: 1.0, show_free: false }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tile {
    /// The location itself (item 0), the field the map sits in.
    #[default]
    Root,
    /// An opened folder: a box, maybe with a header strip, around its children.
    Panel,
    /// A folder that was not opened: one flat tile.
    Folder,
    /// A file, or a pseudo file such as slack or filesystem metadata.
    File,
    /// "+N more": the small items of `node` not drawn on their own.
    Rest,
    /// Free or unaccounted space.
    Space,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Item {
    /// Pixels, on whole pixels, gaps already taken off.
    pub r: TmRect,
    /// Tree node; for a Rest, the folder whose small items it holds.
    pub node: u32,
    pub parent: u32,
    /// Child items of a Root or Panel: `first..first + count`.
    pub first: u32,
    pub count: u32,
    /// Bytes the tile stands for (a Rest: exactly the items it holds).
    pub bytes: u64,
    /// Rest: items in it, files below them and the newest mtime among them.
    pub n: u32,
    pub files: u32,
    pub mtime: u32,
    /// Panel: header strip height in pixels (0: none).
    pub head: f32,
    /// Corner radius in pixels.
    pub rad: f32,
    pub depth: u8,
    /// Folder levels used down to it (see `Style::levels`): a folder that
    /// is all but the whole of its box uses none.
    pub lvl: u8,
    /// Most of its parent's box: 90 % of the bytes or more.
    pub thru: bool,
    /// Panel: the box whose header strip carries its name (0: its own). A
    /// box that is most of a named one gets no strip of its own, so a chain
    /// of them costs one line (see `Geo::crumbs`).
    pub fold: u32,
    pub tile: Tile,
}

/// A tile or header with room for its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label {
    pub item: u32,
    /// Large tile, or the header of a depth-1 panel.
    pub big: bool,
    /// Room for a size line under the name.
    pub sub: bool,
    /// In a panel's header strip.
    pub head: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Geo {
    /// Parents before children; the children of an item are contiguous.
    pub items: Vec<Item>,
    /// Node -> item, for every item but Rest tiles.
    pub index: FxHashMap<u32, usize>,
    pub labels: Vec<Label>,
    /// Per Panel with a header strip, the boxes named in it after its own
    /// name, outermost first (see `Item::fold`).
    pub crumbs: FxHashMap<u32, Vec<u32>>,
    /// Grafted virtual disks below the location where they have a rect of
    /// their own: (container, rect, drawn on its own).
    pub mounts: Vec<(u32, TmRect, bool)>,
    pub w: usize,
    pub h: usize,
    pub root_node: u32,
    pub style: Style,
}

fn size_of(t: &Tree, c: u32, show_free: bool) -> u64 {
    let n = t.node(c);
    if n.flags & (flags::DELETED | flags::LINK_DUP) != 0 || (n.flags & flags::FREE != 0 && !show_free) {
        0
    } else {
        n.alloc
    }
}

/// Free or unaccounted space: drawn hatched, in no class.
fn is_space(t: &Tree, c: u32) -> bool {
    let n = t.node(c);
    n.child_count == 0 && n.flags & flags::VIRTUAL != 0 && n.flags & (flags::FREE | flags::UNACCOUNTED) != 0
}

/// A folder's children laid out inside its box.
struct Kids {
    head: f32,
    /// (node, bytes) of the children above the size threshold, largest first;
    /// a last `NONE` entry stands for all the small ones together.
    entries: Vec<(u32, u64)>,
    rects: Vec<TmRect>,
    rows: Vec<(usize, TmRect)>,
    /// Bytes of all children, and how many have any.
    total: u64,
    live: u32,
    /// Files below the small children and their newest mtime.
    small_files: u32,
    small_mtime: u32,
    /// Entries from here on are drawn together as one "+N more" in `rest`
    /// (see `tail`; `entries.len()`: none).
    rest_at: usize,
    rest: Option<TmRect>,
}

/// Lays out the children of `node` in its box `r` at `depth`, under a
/// header strip if it has room and `named`. Shared by `layout` and the
/// functions that look inside tiles, so they always agree.
fn child_geom(t: &Tree, node: u32, r: TmRect, depth: u8, named: bool, st: &Style) -> Option<Kids> {
    let ppp = st.ppp;
    let d = depth.min(4) as usize;
    let head = if depth == 0 || !named { 0.0 } else { header(depth, r.w(), r.h(), ppp) };
    let p = PAD[d] * ppp;
    let inner = TmRect::new(r.x0 + p, r.y0 + if head > 0.0 { head } else { p }, r.x1 - p, r.y1 - p);
    if inner.w() <= 2.0 || inner.h() <= 2.0 {
        return None;
    }
    let kids = t.children(node);
    let total: u64 = kids.iter().map(|&c| size_of(t, c, st.show_free)).sum();
    if total == 0 {
        return None;
    }
    let scale = inner.area() as f64 / total as f64;
    let min_area = (SMALL_AREA * ppp * ppp) as f64;
    let mut k = Kids { head, entries: Vec::new(), rects: Vec::new(), rows: Vec::new(), total, live: 0, small_files: 0, small_mtime: 0, rest_at: 0, rest: None };
    // small children go straight into one lump: a folder of a million files
    // costs one pass, not a million tiles
    let mut small = 0u64;
    for &c in kids {
        let s = size_of(t, c, st.show_free);
        if s == 0 {
            continue;
        }
        k.live += 1;
        if s as f64 * scale < min_area {
            let nd = t.node(c);
            small += s;
            k.small_files = k.small_files.saturating_add(nd.files);
            k.small_mtime = k.small_mtime.max(nd.mtime);
        } else {
            k.entries.push((c, s));
        }
    }
    // stored order is by size already; sizes differ from it only where flags zero them
    k.entries.sort_by(|a, b| b.1.cmp(&a.1));
    if small > 0 {
        k.entries.push((NONE, small));
    }
    let mut areas: Vec<f64> = k.entries.iter().map(|e| e.1 as f64 * scale).collect();
    squarify(&areas, inner, &mut k.rects, &mut k.rows);
    let g = (GAP[(d + 1).min(4)] * ppp / 2.0).max(0.5);
    let tiny = |q: &TmRect| {
        let q = q.shrink(g).snap();
        q.min_side() < SMALL_SIDE * ppp || q.area() < SMALL_AREA * ppp * ppp
    };
    (k.rest_at, k.rest) = tail(&k.entries, &k.rects, &k.rows, &tiny);
    // the tail (last, so in the far corner) squeezed into a sliver would
    // lose its tile to the gaps: it takes room from the others until it is
    // 2 px across inside them
    let need = (2.0 * g + 2.0 * ppp + 1.0) as f64;
    let (ia, long) = (inner.area() as f64, inner.w().max(inner.h()) as f64);
    for _ in 0..3 {
        let Some(rr) = k.rest.filter(|rr| k.rest_at > 0 && (rr.min_side() as f64) < need) else {
            break;
        };
        let have: f64 = areas[k.rest_at..].iter().sum();
        // its short side is its area over a side of at most `long`
        let want = (have * need / (rr.min_side() as f64).max(1e-3)).min(need * long).min(ia / 4.0);
        if want <= have || have <= 0.0 {
            break;
        }
        let (fo, ft) = ((ia - want) / (ia - have), want / have);
        let at = k.rest_at;
        areas.iter_mut().enumerate().for_each(|(q, a)| *a *= if q < at { fo } else { ft });
        k.rects.clear();
        k.rows.clear();
        squarify(&areas, inner, &mut k.rects, &mut k.rows);
        (k.rest_at, k.rest) = tail(&k.entries, &k.rects, &k.rows, &tiny);
    }
    for r in k.rects.iter_mut().chain(k.rows.iter_mut().map(|r| &mut r.1)).chain(k.rest.iter_mut()) {
        *r = r.shrink(g).snap();
    }
    Some(k)
}

/// Where the tiles drawn together as one "+N more" start among `entries`
/// (laid out in `rects` and `rows`, before the gaps), and the part of the
/// box they cover: the trailing rows holding only the lump and tiles too
/// small to show (`tiny`), else such tiles at the end of the last row.
fn tail(entries: &[(u32, u64)], rects: &[TmRect], rows: &[(usize, TmRect)], tiny: &dyn Fn(&TmRect) -> bool) -> (usize, Option<TmRect>) {
    let n = entries.len();
    let small = |q: usize| entries[q].0 == NONE || tiny(&rects[q]);
    let mut out = (n, None);
    for ri in (0..rows.len()).rev() {
        let (s, e) = (rows[ri].0, rows.get(ri + 1).map_or(n, |r| r.0));
        if (s..e).all(small) {
            out = (s, Some(rows[ri].1));
            continue;
        }
        // the last row ends in the far corner: its own small tiles at the end
        if ri + 1 == rows.len() {
            let q = (s..e).rev().take_while(|&q| small(q)).last().unwrap_or(e);
            if q < e {
                let (a, b) = (rects[q], rects[e - 1]);
                out = (q, Some(TmRect::new(a.x0.min(b.x0), a.y0.min(b.y0), a.x1.max(b.x1), a.y1.max(b.y1))));
            }
        }
        break;
    }
    out
}

/// Lays out the map of `root` at `w`×`h` pixels.
pub fn layout(t: &Tree, root: u32, w: usize, h: usize, st: &Style) -> Geo {
    let w = w.max(1);
    let h = h.max(1);
    let st = Style { ppp: if st.ppp > 0.0 { st.ppp } else { 1.0 }, ..*st };
    let ppp = st.ppp;
    let mut g = Geo { w, h, root_node: root, style: st, ..Default::default() };
    let full = TmRect::new(0.0, 0.0, w as f32, h as f32);
    g.items.push(Item { r: full, node: root, bytes: t.node(root).alloc, rad: RAD[0] * ppp, ..Default::default() });
    let field = full.shrink(FIELD_PAD * ppp).snap();
    let mut stack = vec![0usize];
    while let Some(i) = stack.pop() {
        open(t, &mut g, i, field, &mut stack);
    }
    g.index.reserve(g.items.len());
    for (i, it) in g.items.iter().enumerate() {
        if it.tile != Tile::Rest {
            g.index.insert(it.node, i);
        }
    }
    for (i, it) in g.items.iter().enumerate().skip(1) {
        if it.tile == Tile::Panel {
            if it.head > 0.0 {
                g.labels.push(Label { item: i as u32, big: it.depth == 1, sub: true, head: true });
            }
            continue;
        }
        let (lw, lh) = (it.r.w() / ppp, it.r.h() / ppp);
        if lw >= 54.0 && lh >= 26.0 {
            let big = lw >= 150.0 && lh >= 80.0;
            g.labels.push(Label { item: i as u32, big, sub: lh >= if big { 50.0 } else { 40.0 }, head: false });
        }
    }
    for gr in &t.grafts {
        let c = gr.container;
        if c == root || c as usize >= t.nodes.len() || !t.is_ancestor(root, c) {
            continue;
        }
        // not its own rect (a "+N more", a lump, a box around it): no frame
        if let Some((r, spot @ (Spot::Drawn | Spot::Inside))) = g.locate(t, c) {
            if r.w() >= 8.0 && r.h() >= 8.0 {
                g.mounts.push((c, r, spot == Spot::Drawn));
            }
        }
    }
    g
}

/// Opens item `idx` if it may and can be opened: pushes its children (and a
/// Rest for the small ones) and queues the folders among them.
fn open(t: &Tree, g: &mut Geo, idx: usize, field: TmRect, stack: &mut Vec<usize>) {
    let st = g.style;
    let ppp = st.ppp;
    let it = g.items[idx];
    let depth = it.depth;
    let r = if depth == 0 { field } else { it.r };
    if depth > 0 {
        let may = (st.levels == 0 || it.lvl < st.levels) && depth < u8::MAX;
        if !may || r.w() < OPEN_SIDE * ppp || r.h() < OPEN_SIDE * ppp || r.area() < OPEN_AREA * ppp * ppp {
            return;
        }
    }
    // most of a named box: its name goes into that box's strip, so a
    // chain like Steam > steamapps > common costs one line
    let pa = &g.items[it.parent as usize];
    let fold = match (it.thru, pa.tile) {
        (true, Tile::Panel) if pa.head > 0.0 => it.parent,
        (true, Tile::Panel) => pa.fold,
        _ => 0,
    };
    let Some(k) = child_geom(t, it.node, r, depth, fold == 0, &st) else {
        return;
    };
    if k.rest_at == 0 && depth > 0 {
        // nothing but small items inside: a box of dots says less than a tile
        return;
    }
    if depth > 0 {
        let p = &mut g.items[idx];
        p.tile = Tile::Panel;
        p.head = k.head;
        p.rad = RAD[depth.min(4) as usize] * ppp;
        p.fold = fold;
        if fold != 0 {
            g.crumbs.entry(fold).or_default().push(idx as u32);
        }
    }
    let lim = k.rest_at;
    let first = g.items.len();
    let (mut drawn, mut drawn_bytes) = (0u32, 0u64);
    let (mut files, mut mtime) = (k.small_files, k.small_mtime);
    for (q, &(c, b)) in k.entries.iter().enumerate() {
        if c == NONE {
            continue;
        }
        let r = k.rects[q];
        let nd = t.node(c);
        if q >= lim || r.w() < 1.0 || r.h() < 1.0 {
            files = files.saturating_add(nd.files);
            mtime = mtime.max(nd.mtime);
            continue;
        }
        let leaf = nd.child_count == 0;
        let tile = if is_space(t, c) {
            Tile::Space
        } else if leaf && !nd.is_dir() {
            Tile::File
        } else {
            Tile::Folder
        };
        let ms = r.min_side();
        let rad = match tile {
            Tile::File => (4.0 * ppp).min(ms / 4.0),
            Tile::Space => (8.0 * ppp).min(ms / 2.0),
            _ => (6.0 * ppp).min(ms / 4.0),
        };
        // one folder that is all but the whole box: the box was only the way
        // to it, so it takes no level of its own (a lone Steam > steamapps
        // > common still shows the games)
        let lvl = if b as f64 >= k.total as f64 * 0.95 { it.lvl } else { it.lvl.saturating_add(1) };
        let thru = b as f64 >= k.total as f64 * 0.9;
        g.items.push(Item { r, node: c, parent: idx as u32, bytes: b, rad, depth: depth + 1, lvl, thru, tile, ..Default::default() });
        drawn += 1;
        drawn_bytes += b;
    }
    let n = k.live - drawn;
    if let Some(r) = k.rest.filter(|r| r.w() >= 1.0 && r.h() >= 1.0 && n > 0) {
        let rad = (4.0 * ppp).min(r.min_side() / 4.0);
        g.items.push(Item {
            r,
            node: it.node,
            parent: idx as u32,
            bytes: k.total - drawn_bytes,
            n,
            files,
            mtime,
            rad,
            depth: depth + 1,
            lvl: it.lvl.saturating_add(1),
            tile: Tile::Rest,
            ..Default::default()
        });
    }
    g.items[idx].first = first as u32;
    g.items[idx].count = (g.items.len() - first) as u32;
    for i in (first..g.items.len()).rev() {
        if g.items[i].tile == Tile::Folder {
            stack.push(i);
        }
    }
}

/// How `Geo::locate` found a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    /// Its own tile.
    Drawn,
    /// Its own rect inside a folder tile.
    Inside,
    /// Only what holds it: a "+N more", the lump of small items in a folder
    /// tile, or the closest rect above it inside a folder tile.
    Within,
}

/// Folders with more children than this are not looked into on the UI
/// thread (`Geo::locate`): a node below one is placed at the folder.
const LOOK_INTO: usize = 50_000;

impl Geo {
    /// Deepest item under the point (pixels); item 0 in the gaps, None outside.
    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        if self.items.is_empty() || !self.items[0].r.contains(x, y) {
            return None;
        }
        let mut cur = 0usize;
        loop {
            let it = &self.items[cur];
            let s = it.first as usize;
            let e = s + it.count as usize;
            match (s..e).find(|&i| self.items[i].r.contains(x, y)) {
                Some(i) => cur = i,
                None => return Some(cur),
            }
        }
    }

    /// Item indices from item 0 down to `idx`.
    pub fn path_to(&self, idx: usize) -> Vec<usize> {
        let mut v = vec![idx];
        let mut cur = idx;
        while cur != 0 {
            cur = self.items[cur].parent as usize;
            v.push(cur);
        }
        v.reverse();
        v
    }

    /// Item of a node drawn on its own.
    pub fn find_node(&self, node: u32) -> Option<usize> {
        self.index.get(&node).copied()
    }

    /// The Rest tile among the children of item `idx`.
    pub fn rest_of(&self, idx: usize) -> Option<usize> {
        let it = self.items.get(idx)?;
        let s = it.first as usize;
        (s..s + it.count as usize).rev().find(|&i| self.items[i].tile == Tile::Rest)
    }

    /// Where a node is: its tile, its spot inside a folder tile, or what
    /// holds it (see `Spot`). None for the location, outside it, and below
    /// a box with no "+N more" to hold it. Looks into at most `LOOK_INTO`
    /// children per level.
    pub fn locate(&self, t: &Tree, node: u32) -> Option<(TmRect, Spot)> {
        if self.items.is_empty() || node as usize >= t.nodes.len() {
            return None;
        }
        if let Some(&i) = self.index.get(&node) {
            return (i != 0).then_some((self.items[i].r, Spot::Drawn));
        }
        // the closest ancestor drawn on its own
        let mut chain = vec![node];
        let mut cur = node;
        let a = loop {
            let p = t.parent(cur)?;
            if let Some(&i) = self.index.get(&p) {
                break i;
            }
            chain.push(p);
            cur = p;
        };
        let it = &self.items[a];
        if it.tile != Tile::Folder {
            // not drawn below an open box: among its small items (a box
            // around it says nothing, the whole map less)
            return self.rest_of(a).map(|j| (self.items[j].r, Spot::Within));
        }
        let (mut r, mut cur, mut depth) = (it.r, it.node, it.depth);
        let mut left = chain.len();
        for &nx in chain.iter().rev().take(64) {
            if t.children(cur).len() > LOOK_INTO {
                break;
            }
            let Some(k) = child_geom(t, cur, r, depth, true, &self.style) else {
                break;
            };
            match k.entries.iter().position(|e| e.0 == nx) {
                Some(q) if k.rects[q].w() >= 2.0 && k.rects[q].h() >= 2.0 => r = k.rects[q],
                Some(_) => break,
                None => {
                    // one of the small ones: their lump
                    if let Some(lr) = k.rects.last().filter(|lr| k.entries.last().is_some_and(|e| e.0 == NONE) && lr.w() >= 2.0 && lr.h() >= 2.0) {
                        r = *lr;
                    }
                    break;
                }
            }
            left -= 1;
            cur = nx;
            depth = depth.saturating_add(1);
        }
        Some((r, if left == 0 { Spot::Inside } else { Spot::Within }))
    }

    /// Nodes under the point from the location's child down, also inside a
    /// folder tile as deep as tiles stay 2 px wide (see `chain_from`).
    pub fn chain_at(&self, t: &Tree, x: f32, y: f32) -> Vec<u32> {
        self.hit(x, y).map_or_else(Vec::new, |i| self.chain_from(t, i, x, y))
    }

    /// Nodes from the location's child down to item `i`, then on under the
    /// point inside it when it is a folder tile, as deep as tiles stay 2 px
    /// wide and folders hold at most `LOOK_INTO` children (as `locate`).
    /// Costs O(children) per level opened, so call it on clicks, not per frame.
    pub fn chain_from(&self, t: &Tree, i: usize, x: f32, y: f32) -> Vec<u32> {
        let path = self.path_to(i);
        let mut v: Vec<u32> = path[1..].iter().filter(|&&j| self.items[j].tile != Tile::Rest).map(|&j| self.items[j].node).collect();
        let it = &self.items[i];
        if it.tile != Tile::Folder {
            return v;
        }
        let (mut r, mut cur, mut depth) = (it.r, it.node, it.depth);
        for _ in 0..64 {
            if t.children(cur).len() > LOOK_INTO {
                break;
            }
            let Some(k) = child_geom(t, cur, r, depth, true, &self.style) else {
                break;
            };
            let Some(q) = k.rects.iter().position(|q| q.contains(x, y)) else {
                break;
            };
            let (c, cr) = (k.entries[q].0, k.rects[q]);
            if c == NONE || cr.w() < 2.0 || cr.h() < 2.0 {
                break;
            }
            v.push(c);
            if t.node(c).child_count == 0 {
                break;
            }
            (r, cur, depth) = (cr, c, depth.saturating_add(1));
        }
        v
    }
}

/// No class: Root, Panel and Space tiles, pseudo files in Type and Age.
pub const NO_CLASS: u8 = u8::MAX;

/// Classes of the Cleanup colouring; 0..=3 are `Safety as u8`.
pub mod class {
    pub const SAFE: u8 = 0;
    pub const REBUILD: u8 = 1;
    pub const REVIEW: u8 = 2;
    pub const INFO: u8 = 3;
    pub const EXCLUDED: u8 = 4;
    pub const NOT_FLAGGED: u8 = 5;
    pub const COUNT: usize = 6;
}

/// What the map is coloured by. Every lens carries `dom`
/// (`Tree::dominant_kinds`) for the type filter.
#[derive(Clone, Copy)]
pub enum Lens<'a> {
    Type {
        dom: &'a [u8],
    },
    /// `dom_age` from `Tree::dominant_ages`.
    Age {
        dom: &'a [u8],
        dom_age: &'a [u8],
    },
    /// Insight safety of flagged nodes; excluded nodes win over flags.
    Cleanup {
        dom: &'a [u8],
        flagged: &'a FxHashMap<u32, Safety>,
        excluded: &'a FxHashSet<u32>,
    },
}

impl Lens<'_> {
    fn dom(&self) -> &[u8] {
        match self {
            Lens::Type { dom } | Lens::Age { dom, .. } | Lens::Cleanup { dom, .. } => dom,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Shade {
    /// Per item, the class in the lens (`NO_CLASS` for Root, Panel, Space).
    pub class: Vec<u8>,
    /// Per item, the file type (`Kind as u8`), so a type filter works in every lens.
    pub kind: Vec<u8>,
    /// Cleanup: per item, the tag in effect (own or inherited, NOT_FLAGGED if none).
    pub tag: Vec<u8>,
    /// Cleanup: bytes per class below a folder, from the tags inside it (exact, sparse).
    pub below: FxHashMap<u32, [u64; class::COUNT]>,
    /// Per Rest item: bytes per class of what it holds.
    pub rest_mix: FxHashMap<u32, Vec<(u8, u64)>>,
    /// Cleanup: Folder and Rest tiles that mix classes, by bytes per class
    /// (class order), drawn as stacked bands: every "+N more", and the
    /// folder tiles whose `parts` would not show all their classes.
    pub bands: FxHashMap<u32, Vec<(u8, u64)>>,
    /// Cleanup: per Folder tile that mixes classes, where inside it the
    /// other classes are (pixels, painted in order over the tile's class),
    /// from the geometry `Geo::locate` uses, so markers sit on their colour.
    pub parts: FxHashMap<u32, Vec<(TmRect, u8)>>,
    /// Cleanup: free and unaccounted space below a node (it has no class).
    pub space: FxHashMap<u32, u64>,
    /// Bytes per class of the location, in legend order.
    pub legend: Vec<(u8, u64)>,
}

fn type_class(t: &Tree, dom: &[u8], c: u32) -> u8 {
    let nd = t.node(c);
    if nd.flags & flags::SLACK != 0 {
        Kind::DiskImage as u8
    } else if nd.flags & flags::VIRTUAL != 0 && nd.child_count == 0 {
        NO_CLASS
    } else {
        dom.get(c as usize).copied().unwrap_or(Kind::Other as u8)
    }
}

fn age_class(t: &Tree, dom_age: &[u8], c: u32) -> u8 {
    let nd = t.node(c);
    if nd.flags & flags::VIRTUAL != 0 && nd.flags & flags::SLACK == 0 && nd.child_count == 0 {
        NO_CLASS
    } else {
        dom_age.get(c as usize).copied().unwrap_or(AGE_UNKNOWN)
    }
}

/// The tag in effect at `c` below a node tagged `parent`.
fn tag_of(flagged: &FxHashMap<u32, Safety>, excluded: &FxHashSet<u32>, parent: u8, c: u32) -> u8 {
    if parent == class::EXCLUDED || excluded.contains(&c) {
        class::EXCLUDED
    } else {
        flagged.get(&c).map_or(parent, |s| *s as u8)
    }
}

/// Exact bytes per class below every folder holding a tag, up to `root`:
/// each tag adds its bytes to its class and takes them from the class of the
/// nearest tag above it, so nesting comes out right. Nothing below an
/// excluded folder counts on its own: excluded wins.
fn cleanup_below(t: &Tree, root: u32, flagged: &FxHashMap<u32, Safety>, excluded: &FxHashSet<u32>) -> FxHashMap<u32, [u64; class::COUNT]> {
    let mut acc: FxHashMap<u32, [i64; class::COUNT]> = FxHashMap::default();
    let mut add = |from: u32, cls: u8, v: i64| {
        let mut c = from;
        loop {
            acc.entry(c).or_insert([0; class::COUNT])[cls as usize] += v;
            if c == root {
                break;
            }
            match t.parent(c) {
                Some(p) => c = p,
                None => break,
            }
        }
    };
    let tagged = excluded.iter().copied().chain(flagged.keys().copied().filter(|x| !excluded.contains(x)));
    for x in tagged {
        if x as usize >= t.nodes.len() || t.node(x).flags & flags::NO_TOTALS != 0 {
            continue;
        }
        let cls = if excluded.contains(&x) { class::EXCLUDED } else { flagged[&x] as u8 };
        // under the location? an excluded folder above? the nearest flag above, inside the location?
        let (mut under, mut excl_above, mut nearest) = (false, false, None);
        let mut cur = x;
        loop {
            if cur == root {
                under = true;
            }
            let Some(p) = t.parent(cur) else {
                break;
            };
            if excluded.contains(&p) {
                excl_above = true;
                break;
            }
            if nearest.is_none() {
                if let Some(s) = flagged.get(&p) {
                    nearest = Some((p, *s as u8, !under));
                }
            }
            cur = p;
        }
        if !under || excl_above {
            continue;
        }
        let v = t.node(x).alloc as i64;
        add(x, cls, v);
        if let Some((y, ycls, true)) = nearest {
            add(y, ycls, -v);
        }
    }
    acc.into_iter().map(|(k, v)| (k, v.map(|b| b.max(0) as u64))).collect()
}

/// Bytes per Cleanup class of a node whose tag in effect is `tag`.
fn cleanup_mix(below: &FxHashMap<u32, [u64; class::COUNT]>, node: u32, bytes: u64, tag: u8) -> [u64; class::COUNT] {
    let mut m = below.get(&node).copied().unwrap_or_default();
    let sum: u64 = m.iter().sum();
    m[tag as usize] += bytes.saturating_sub(sum);
    m
}

/// Free and unaccounted space counted in the size of each folder up to
/// `root` (free space is not; both only hang off the volume root).
fn space_below(t: &Tree, root: u32) -> FxHashMap<u32, u64> {
    let mut out: FxHashMap<u32, u64> = FxHashMap::default();
    for &c in t.children(t.root) {
        if !is_space(t, c) || t.node(c).flags & flags::NO_TOTALS != 0 || c == root || !t.is_ancestor(root, c) {
            continue;
        }
        let mut cur = t.parent(c);
        while let Some(p) = cur {
            *out.entry(p).or_default() += t.node(c).alloc;
            if p == root {
                break;
            }
            cur = t.parent(p);
        }
    }
    out
}

/// Bytes per Cleanup class of item `idx`'s node, without free and
/// unaccounted space (which has no class).
fn cleanup_item_mix(sh: &Shade, it: &Item, idx: usize) -> [u64; class::COUNT] {
    let tag = sh.tag.get(idx).copied().unwrap_or(class::NOT_FLAGGED);
    let space = sh.space.get(&it.node).copied().unwrap_or(0);
    cleanup_mix(&sh.below, it.node, it.bytes.saturating_sub(space), tag)
}

/// Most children of a folder tile looked into for where its classes are.
const PARTS_LOOK: usize = 50_000;
/// Most spots a folder tile shows its other classes in: the largest.
const MAX_PARTS: usize = 8;

/// Where inside the folder tile box `r` (of `node`, tagged `tag`, at
/// `depth`) the classes other than `base` are, as (rect, class, bytes of
/// the class there): children of another class get their rect, mixed ones
/// the same inside them, the "+N more" the class most of its bytes are in.
/// Rects are the ones a box would give them, gaps included, so they read as
/// tiles; ones too small for a tile and slivers are left out, and only
/// roomy folders are looked into. `budget` caps the folders opened.
#[allow(clippy::too_many_arguments)]
fn cleanup_parts(
    t: &Tree,
    st: &Style,
    (node, r, depth, tag, base): (u32, TmRect, u8, u8, u8),
    flagged: &FxHashMap<u32, Safety>,
    excluded: &FxHashSet<u32>,
    below: &FxHashMap<u32, [u64; class::COUNT]>,
    out: &mut Vec<(TmRect, u8, u64)>,
    budget: &mut usize,
) {
    if t.children(node).len() > PARTS_LOOK || *budget == 0 {
        return;
    }
    *budget -= 1;
    let Some(k) = child_geom(t, node, r, depth, true, st) else {
        return;
    };
    let ppp = st.ppp;
    let small = |q: &TmRect| q.min_side() < SMALL_SIDE * ppp || q.area() < SMALL_AREA * ppp * ppp;
    let roomy = 16.0 * ppp;
    let mut big = [0u64; class::COUNT];
    for (q, &(c, b)) in k.entries.iter().enumerate().take(k.rest_at) {
        if c == NONE || is_space(t, c) {
            continue;
        }
        let ct = tag_of(flagged, excluded, tag, c);
        let m = cleanup_mix(below, c, b, ct);
        for (a, x) in big.iter_mut().zip(m) {
            *a += x;
        }
        let rq = k.rects[q];
        if small(&rq) {
            continue;
        }
        let cc = argmax(&m);
        if cc != base {
            out.push((rq, cc, m[cc as usize]));
        }
        if bands_of(&m).is_some() && rq.min_side() >= roomy {
            cleanup_parts(t, st, (c, rq, depth.saturating_add(1), ct, cc), flagged, excluded, below, out, budget);
        }
    }
    // the small ones together, where a box would draw its "+N more"
    if let Some(lr) = k.rest.filter(|lr| !small(lr)) {
        let all = cleanup_mix(below, node, k.total, tag);
        let rest: Vec<u64> = all.iter().zip(big).map(|(a, b)| a.saturating_sub(b)).collect();
        let lc = argmax(&rest);
        if lc != base && lc != NO_CLASS {
            out.push((lr, lc, rest[lc as usize]));
        }
    }
}

/// The parts (see `cleanup_parts`) of a folder tile whose bytes per class
/// are `m` and colour `base`, if they show every class of 3 % or more: at
/// least half of its bytes in spots of its own. The largest `MAX_PARTS`
/// are kept, in the order they paint.
fn shown_parts(mut parts: Vec<(TmRect, u8, u64)>, m: &[u64; class::COUNT], base: u8) -> Option<Vec<(TmRect, u8)>> {
    if parts.len() > MAX_PARTS {
        let mut by: Vec<usize> = (0..parts.len()).collect();
        by.sort_by(|&a, &b| parts[b].2.cmp(&parts[a].2));
        let mut keep = vec![false; parts.len()];
        for &i in &by[..MAX_PARTS] {
            keep[i] = true;
        }
        let mut k = keep.into_iter();
        parts.retain(|_| k.next().unwrap_or(false));
    }
    let total: u64 = m.iter().sum();
    let mut shown = [0u64; class::COUNT];
    for p in &parts {
        shown[p.1 as usize] += p.2;
    }
    let seen = (0..class::COUNT).all(|k| k as u8 == base || (m[k] as f64) < total as f64 * 0.03 || shown[k] * 2 >= m[k]);
    (seen && !parts.is_empty()).then(|| parts.into_iter().map(|p| (p.0, p.1)).collect())
}

fn argmax(h: &[u64]) -> u8 {
    let mut best = (NO_CLASS, 0u64);
    for (k, &b) in h.iter().enumerate() {
        if b > best.1 {
            best = (k as u8, b);
        }
    }
    best.0
}

/// A mix worth showing as bands: at least two classes of 3 % or more.
fn bands_of(m: &[u64]) -> Option<Vec<(u8, u64)>> {
    let total: u64 = m.iter().sum();
    let big = m.iter().filter(|&&b| b > 0 && b as f64 >= total as f64 * 0.03).count();
    (big >= 2).then(|| m.iter().enumerate().filter(|(_, &b)| b > 0).map(|(k, &b)| (k as u8, b)).collect())
}

/// Non-empty classes of a histogram in legend order: Type by bytes, the
/// others in class order.
fn ordered(lens: &Lens, h: &[u64]) -> Vec<(u8, u64)> {
    let mut v: Vec<(u8, u64)> = h.iter().enumerate().filter(|(_, &b)| b > 0).map(|(k, &b)| (k as u8, b)).collect();
    if let Lens::Type { .. } = lens {
        v.sort_by(|a, b| b.1.cmp(&a.1));
    }
    v
}

/// Classes every tile of `g` gets in `lens`, and the legend of the location.
pub fn shade(t: &Tree, g: &Geo, lens: &Lens) -> Shade {
    let n = g.items.len();
    let dom = lens.dom();
    let show_free = g.style.show_free;
    let mut sh = Shade { class: vec![NO_CLASS; n], kind: vec![NO_CLASS; n], ..Default::default() };
    if n == 0 {
        return sh;
    }
    if let Lens::Cleanup { flagged, excluded, .. } = lens {
        // the location's own tag: an excluded folder anywhere above wins
        let mut tag0 = None;
        let mut cur = Some(g.root_node);
        while let Some(c) = cur {
            if excluded.contains(&c) {
                tag0 = Some(class::EXCLUDED);
                break;
            }
            if tag0.is_none() {
                tag0 = flagged.get(&c).map(|s| *s as u8);
            }
            cur = t.parent(c);
        }
        sh.tag = vec![class::NOT_FLAGGED; n];
        sh.tag[0] = tag0.unwrap_or(class::NOT_FLAGGED);
        for i in 1..n {
            let it = &g.items[i];
            let pt = sh.tag[it.parent as usize];
            sh.tag[i] = if it.tile == Tile::Rest { pt } else { tag_of(flagged, excluded, pt, it.node) };
        }
        sh.below = cleanup_below(t, g.root_node, flagged, excluded);
        sh.space = space_below(t, g.root_node);
    }
    let classes = match lens {
        Lens::Type { .. } => Kind::ALL.len(),
        Lens::Age { .. } => AGE_UNKNOWN as usize + 1,
        Lens::Cleanup { .. } => class::COUNT,
    };
    for (i, it) in g.items.iter().enumerate() {
        let node = it.node;
        match it.tile {
            Tile::Root | Tile::Panel | Tile::Space => {}
            Tile::File => {
                let k = type_class(t, dom, node);
                sh.kind[i] = k;
                sh.class[i] = match lens {
                    Lens::Type { .. } => k,
                    Lens::Age { dom_age, .. } => age_class(t, dom_age, node),
                    Lens::Cleanup { .. } => sh.tag[i],
                };
            }
            Tile::Folder => {
                let k = dom.get(node as usize).copied().unwrap_or(Kind::Other as u8);
                sh.kind[i] = k;
                sh.class[i] = match lens {
                    Lens::Type { .. } => k,
                    Lens::Age { dom_age, .. } => age_class(t, dom_age, node),
                    Lens::Cleanup { flagged, excluded, .. } => {
                        let m = cleanup_item_mix(&sh, it, i);
                        let c = argmax(&m);
                        if let Some(b) = bands_of(&m) {
                            // each class where its folders are, or bands where that would hide one
                            let (mut parts, mut budget) = (Vec::new(), 256usize);
                            cleanup_parts(t, &g.style, (node, it.r, it.depth, sh.tag[i], c), flagged, excluded, &sh.below, &mut parts, &mut budget);
                            match shown_parts(parts, &m, c) {
                                Some(p) => {
                                    sh.parts.insert(i as u32, p);
                                }
                                None => {
                                    sh.bands.insert(i as u32, b);
                                }
                            }
                        }
                        c
                    }
                };
            }
            Tile::Rest => {
                // what the small items of the folder hold (the ones not drawn)
                let (mut th, mut lh) = ([0u64; 16], [0u64; 16]);
                for &c in t.children(node) {
                    let s = size_of(t, c, show_free);
                    if s == 0 || g.index.contains_key(&c) || is_space(t, c) {
                        continue;
                    }
                    let k = type_class(t, dom, c);
                    if k != NO_CLASS {
                        th[k as usize & 15] += s;
                    }
                    match lens {
                        Lens::Type { .. } => {}
                        Lens::Age { dom_age, .. } => {
                            let a = age_class(t, dom_age, c);
                            if a != NO_CLASS {
                                lh[a as usize] += s;
                            }
                        }
                        Lens::Cleanup { flagged, excluded, .. } => {
                            let m = cleanup_mix(&sh.below, c, s, tag_of(flagged, excluded, sh.tag[i], c));
                            for (a, b) in lh.iter_mut().zip(m) {
                                *a += b;
                            }
                        }
                    }
                }
                if let Lens::Type { .. } = lens {
                    lh = th;
                }
                sh.kind[i] = argmax(&th);
                sh.class[i] = argmax(&lh[..classes]);
                if let Lens::Cleanup { .. } = lens {
                    if let Some(b) = bands_of(&lh[..classes]) {
                        sh.bands.insert(i as u32, b);
                    }
                }
                sh.rest_mix.insert(i as u32, ordered(lens, &lh[..classes]));
            }
        }
    }
    sh.legend = composition(t, g, &sh, lens, 0, 2048, 200_000);
    sh
}

/// Bytes per class inside item `idx`, in legend order. Exact for Cleanup and
/// for Rest tiles; Type and Age open at most `max_open` folders (largest
/// first) and class the rest by what they mostly hold.
pub fn composition(t: &Tree, g: &Geo, sh: &Shade, lens: &Lens, idx: usize, max_open: usize, max_pieces: usize) -> Vec<(u8, u64)> {
    let Some(it) = g.items.get(idx) else {
        return Vec::new();
    };
    let mut h = [0u64; 16];
    match it.tile {
        Tile::Space => {}
        Tile::File => {
            if let Some(&c) = sh.class.get(idx).filter(|&&c| c != NO_CLASS) {
                h[c as usize & 15] += it.bytes;
            }
        }
        Tile::Rest => return sh.rest_mix.get(&(idx as u32)).cloned().unwrap_or_default(),
        Tile::Root | Tile::Panel | Tile::Folder => match lens {
            Lens::Cleanup { .. } => {
                h[..class::COUNT].copy_from_slice(&cleanup_item_mix(sh, it, idx));
            }
            Lens::Type { dom } | Lens::Age { dom, .. } => {
                // a folder's own blocks are in its tile and take its colour
                for p in t.breakdown(&[it.node], max_open, max_pieces) {
                    let c = match lens {
                        Lens::Age { dom_age, .. } => age_class(t, dom_age, p.node),
                        _ => type_class(t, dom, p.node),
                    };
                    if c != NO_CLASS {
                        h[c as usize & 15] += p.bytes;
                    }
                }
            }
        },
    }
    ordered(lens, &h)
}

/// Tiles a search lights up: those under a match and those holding one
/// (a match inside a folder tile or among the "+N more" lights it).
pub fn lit(t: &Tree, g: &Geo, hits: &FxHashSet<u32>) -> Vec<bool> {
    let n = g.items.len();
    let mut lit = vec![false; n];
    if n == 0 || hits.is_empty() {
        return lit;
    }
    let root = g.root_node;
    // matches inside the location and their ancestors up to it
    let mut marked: FxHashSet<u32> = FxHashSet::default();
    let mut path = Vec::new();
    for &h in hits {
        if h as usize >= t.nodes.len() {
            continue;
        }
        path.clear();
        let mut cur = h;
        let inside = loop {
            if marked.contains(&cur) {
                break true;
            }
            path.push(cur);
            if cur == root {
                break true;
            }
            match t.parent(cur) {
                Some(p) => cur = p,
                None => break false,
            }
        };
        if inside {
            marked.extend(path.iter().copied());
        }
    }
    let mut under = vec![false; n];
    under[0] = std::iter::once(root).chain(t.ancestors(root)).any(|a| hits.contains(&a));
    lit[0] = under[0] || marked.contains(&root);
    for i in 1..n {
        let it = &g.items[i];
        let own = it.tile != Tile::Rest;
        under[i] = under[it.parent as usize] || (own && hits.contains(&it.node));
        lit[i] = under[i] || (own && marked.contains(&it.node));
    }
    for &m in &marked {
        if m == root || g.index.contains_key(&m) {
            continue;
        }
        if let Some(r) = t.parent(m).and_then(|p| g.index.get(&p)).and_then(|&pi| g.rest_of(pi)) {
            lit[r] = true;
        }
    }
    lit
}

/// Tiles a type filter lights up: those holding any file of type `k`
/// (`below`: `Tree::kinds_below`), as a search lights those holding a
/// match, so files of the type show wherever they are.
pub fn kind_lit(t: &Tree, g: &Geo, below: &[u16], k: u8) -> Vec<bool> {
    let bit = 1u16 << (k & 15);
    let has = |c: u32| below.get(c as usize).is_some_and(|m| m & bit != 0);
    let show_free = g.style.show_free;
    g.items
        .iter()
        .map(|it| match it.tile {
            Tile::Space => false,
            // its small items: the children without a tile of their own
            Tile::Rest => t.children(it.node).iter().any(|&c| !g.index.contains_key(&c) && size_of(t, c, show_free) > 0 && has(c)),
            _ => has(it.node),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::{TreeBuilder, TreeInfo};

    const MB: u64 = 1 << 20;

    fn tree(f: impl FnOnce(&mut TreeBuilder, u32)) -> Tree {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        f(&mut b, root);
        b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() })
    }

    fn style(levels: u8) -> Style {
        Style { levels, ..Default::default() }
    }

    /// Three levels of folders with mixed file sizes.
    fn mixed() -> Tree {
        tree(|b, root| {
            let mut seed = 7u64;
            let mut rnd = move |lo: u64, hi: u64| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                lo + (seed >> 33) % (hi - lo)
            };
            for i in 0..6 {
                let d = b.push(root, &format!("d{i}"), flags::DIR, 0, 0, 0);
                for j in 0..5 {
                    let e = b.push(d, &format!("e{j}"), flags::DIR, 0, 0, 0);
                    for k in 0..8 {
                        let s = rnd(1, 400) * MB;
                        b.push(e, &format!("f{k}.bin"), 0, s, s, 0);
                    }
                    for k in 0..30 {
                        b.push(e, &format!("tiny{k}.txt"), 0, 2 * MB, 2 * MB, 0);
                    }
                }
                let s = rnd(1, 2000) * MB;
                b.push(d, "loose.iso", 0, s, s, 0);
            }
            b.push(root, "top.mp4", 0, 900 * MB, 900 * MB, 0);
        })
    }

    fn inner(g: &Geo, i: usize) -> TmRect {
        let it = &g.items[i];
        if i == 0 {
            return it.r.shrink(FIELD_PAD * g.style.ppp).snap();
        }
        let p = PAD[it.depth.min(4) as usize] * g.style.ppp;
        TmRect::new(it.r.x0 + p, it.r.y0 + if it.head > 0.0 { it.head } else { p }, it.r.x1 - p, it.r.y1 - p)
    }

    fn apart(a: &TmRect, b: &TmRect) -> bool {
        a.x1 + 1.0 <= b.x0 || b.x1 + 1.0 <= a.x0 || a.y1 + 1.0 <= b.y0 || b.y1 + 1.0 <= a.y0
    }

    #[test]
    fn items_nest_inside_their_parents() {
        let t = mixed();
        for levels in 0..=4 {
            let g = layout(&t, t.root, 1000, 600, &style(levels));
            assert!(g.items.len() >= 8, "levels {levels}: {}", g.items.len());
            for (i, it) in g.items.iter().enumerate().skip(1) {
                let p = it.parent as usize;
                assert!(p < i, "parents come first");
                let pr = inner(&g, p);
                assert!(it.r.x0 >= pr.x0 && it.r.y0 >= pr.y0 && it.r.x1 <= pr.x1 && it.r.y1 <= pr.y1, "levels {levels}: {:?} outside {:?}", it.r, pr);
                assert!(it.r.w() >= 1.0 && it.r.h() >= 1.0);
                assert_eq!(it.r, it.r.snap(), "whole pixels");
            }
            for (i, it) in g.items.iter().enumerate() {
                let s = it.first as usize;
                let kids = &g.items[s..s + it.count as usize];
                assert!(kids.iter().all(|k| k.parent as usize == i));
                for (a, ka) in kids.iter().enumerate() {
                    for kb in &kids[a + 1..] {
                        assert!(apart(&ka.r, &kb.r), "levels {levels}: siblings {:?} {:?}", ka.r, kb.r);
                    }
                }
            }
        }
    }

    #[test]
    fn levels_cap_how_deep_folders_open() {
        let t = tree(|b, root| {
            let mut d = root;
            for i in 0..7 {
                b.push(d, &format!("side{i}.bin"), 0, 600 * MB, 600 * MB, 0);
                b.push(d, &format!("other{i}.bin"), 0, 400 * MB, 400 * MB, 0);
                d = b.push(d, &format!("lvl{i}"), flags::DIR, 0, 0, 0);
            }
            b.push(d, "core.bin", 0, 4000 * MB, 4000 * MB, 0);
            b.push(d, "core2.bin", 0, 3000 * MB, 3000 * MB, 0);
        });
        let deepest = |g: &Geo| g.items.iter().filter(|it| it.tile == Tile::Panel).map(|it| it.depth).max().unwrap_or(0);
        for levels in 1..=4 {
            let g = layout(&t, t.root, 1000, 600, &style(levels));
            assert_eq!(deepest(&g), levels - 1, "levels {levels}");
            // the folder at the last level is a tile
            assert!(g.items.iter().any(|it| it.tile == Tile::Folder && it.depth == levels));
        }
        let all = layout(&t, t.root, 1000, 600, &style(0));
        assert!(deepest(&all) > 3, "{}", deepest(&all));
    }

    #[test]
    fn a_folder_that_is_all_of_its_box_takes_no_level() {
        // x holds only y, y only z: the way to z's files costs no levels
        let t = tree(|b, root| {
            let x = b.push(root, "x", flags::DIR, 0, 0, 0);
            let y = b.push(x, "y", flags::DIR, 0, 0, 0);
            let z = b.push(y, "z", flags::DIR, 0, 0, 0);
            for (i, s) in [1000u64, 800, 600].iter().enumerate() {
                let f = b.push(z, &format!("f{i}"), flags::DIR, 0, 0, 0);
                b.push(f, "a.bin", 0, s * MB / 2, s * MB / 2, 0);
                b.push(f, "b.bin", 0, s * MB / 2, s * MB / 2, 0);
            }
            let w = b.push(root, "w", flags::DIR, 0, 0, 0);
            for i in 0..2 {
                let v = b.push(w, &format!("v{i}"), flags::DIR, 0, 0, 0);
                b.push(v, "c.bin", 0, 500 * MB, 500 * MB, 0);
            }
        });
        let tile = |g: &Geo, p: &str| g.find_node(t.resolve(p).unwrap()).map(|i| g.items[i].tile);
        let g = layout(&t, t.root, 1000, 600, &style(2));
        for p in ["x", "x\\y", "x\\y\\z"] {
            assert_eq!(tile(&g, p), Some(Tile::Panel), "{p}");
        }
        assert_eq!(tile(&g, "x\\y\\z\\f0"), Some(Tile::Folder));
        // a folder beside others still takes its level
        assert_eq!(tile(&g, "w"), Some(Tile::Panel));
        assert_eq!(tile(&g, "w\\v0"), Some(Tile::Folder));
        // one level: the top boxes stay tiles
        let g1 = layout(&t, t.root, 1000, 600, &style(1));
        assert_eq!(tile(&g1, "x"), Some(Tile::Folder));
        // the location's only folder opens even at one level
        let x = t.resolve("x").unwrap();
        let gx = layout(&t, x, 1000, 600, &style(1));
        assert_eq!(gx.items[gx.find_node(t.resolve("x\\y\\z").unwrap()).unwrap()].tile, Tile::Panel);
        assert_eq!(tile(&gx, "x\\y\\z\\f0"), Some(Tile::Folder));
    }

    #[test]
    fn a_chain_of_lone_folders_shares_one_header() {
        // x holds only y, y only z: one strip "x > y > z", z's boxes right under it
        let t = tree(|b, root| {
            let x = b.push(root, "x", flags::DIR, 0, 0, 0);
            let y = b.push(x, "y", flags::DIR, 0, 0, 0);
            let z = b.push(y, "z", flags::DIR, 0, 0, 0);
            for (i, s) in [1000u64, 800, 600].iter().enumerate() {
                let f = b.push(z, &format!("f{i}"), flags::DIR, 0, 0, 0);
                for k in 0..4 {
                    b.push(f, &format!("{k}.bin"), 0, s * MB / 4, s * MB / 4, 0);
                }
            }
            let w = b.push(root, "w", flags::DIR, 0, 0, 0);
            for i in 0..2 {
                let v = b.push(w, &format!("v{i}"), flags::DIR, 0, 0, 0);
                b.push(v, "c.bin", 0, 500 * MB, 500 * MB, 0);
            }
            // most of u, beside a small file: shares u's strip too
            let u = b.push(root, "u", flags::DIR, 0, 0, 0);
            let most = b.push(u, "most", flags::DIR, 0, 0, 0);
            for k in 0..4 {
                b.push(most, &format!("{k}.bin"), 0, 230 * MB, 230 * MB, 0);
            }
            b.push(u, "side.bin", 0, 80 * MB, 80 * MB, 0);
        });
        let n = |p: &str| t.resolve(p).unwrap();
        let g = layout(&t, t.root, 1000, 600, &style(0));
        let (u, most) = (g.find_node(n("u")).unwrap(), g.find_node(n("u\\most")).unwrap());
        assert_eq!((g.items[most].tile, g.items[most].fold), (Tile::Panel, u as u32));
        for levels in [2u8, 0] {
            let g = layout(&t, t.root, 1000, 600, &style(levels));
            let it = |p: &str| g.find_node(n(p)).unwrap();
            let (x, y, z) = (it("x"), it("x\\y"), it("x\\y\\z"));
            assert!(g.items[x].head > 0.0);
            for i in [y, z] {
                assert_eq!((g.items[i].tile, g.items[i].head, g.items[i].fold), (Tile::Panel, 0.0, x as u32), "levels {levels}");
            }
            assert_eq!(g.crumbs[&(x as u32)], vec![y as u32, z as u32]);
            assert_eq!(g.labels.iter().filter(|l| l.head).map(|l| l.item as usize).filter(|&i| i == y || i == z).count(), 0);
            // the boxes in z start one strip below x's top, not three
            let f0 = it("x\\y\\z\\f0");
            assert!(g.items[f0].r.y0 - g.items[x].r.y0 <= g.items[x].head + 12.0, "{:?} in {:?}", g.items[f0].r, g.items[x].r);
            // a box beside others keeps its own strip
            assert!(!g.crumbs.contains_key(&(it("w") as u32)));
            // the strip is x's; a crumb's chain ends at its box
            let xr = g.items[x].r;
            assert_eq!(g.hit(xr.x0 + 20.0, xr.y0 + 8.0), Some(x));
            assert_eq!(g.chain_from(&t, z, xr.x0 + 20.0, xr.y0 + 8.0), vec![n("x"), n("x\\y"), n("x\\y\\z")]);
        }
        // zoomed into x: the location has no strip, y keeps its own and z joins it
        let gx = layout(&t, n("x"), 1000, 600, &style(3));
        let (y, z) = (gx.find_node(n("x\\y")).unwrap(), gx.find_node(n("x\\y\\z")).unwrap());
        assert!(gx.items[y].head > 0.0 && gx.items[y].fold == 0);
        assert_eq!(gx.crumbs[&(y as u32)], vec![z as u32]);
    }

    /// Every child with bytes of every box has a tile or is counted in the
    /// box's drawn "+N more".
    fn all_accounted(t: &Tree, g: &Geo) -> Result<(), String> {
        for it in g.items.iter().filter(|it| matches!(it.tile, Tile::Root | Tile::Panel) && it.count > 0) {
            let kids = &g.items[it.first as usize..(it.first + it.count) as usize];
            let all: u64 = t.children(it.node).iter().map(|&c| size_of(t, c, g.style.show_free)).sum();
            let drawn: u64 = kids.iter().map(|k| k.bytes).sum();
            let live = t.children(it.node).iter().filter(|&&c| size_of(t, c, g.style.show_free) > 0).count();
            let held: usize = kids.iter().map(|k| if k.tile == Tile::Rest { k.n as usize } else { 1 }).sum();
            if drawn != all || held != live {
                return Err(format!("{} at {:?}: {drawn} of {all} bytes, {held} of {live} items", t.path(it.node), it.r));
            }
            if let Some(r) = kids.iter().find(|k| k.tile == Tile::Rest) {
                if r.r.w() < 1.0 || r.r.h() < 1.0 {
                    return Err(format!("{}: rest {:?}", t.path(it.node), r.r));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn no_small_item_is_lost_beside_big_tiles() {
        let (t, _) = crate::demo::build(42);
        let mut boxes = 0;
        for (w, h) in [(1040, 336), (1040, 368), (1000, 600), (1600, 700), (760, 300), (420, 260), (200, 120)] {
            for levels in 0..=4 {
                for show_free in [false, true] {
                    let g = layout(&t, t.root, w, h, &Style { levels, ppp: 1.0, show_free });
                    if let Err(e) = all_accounted(&t, &g) {
                        panic!("{w}x{h} levels {levels}: {e}");
                    }
                    boxes += g.items.iter().filter(|it| it.tile == Tile::Panel).count();
                }
            }
        }
        assert!(boxes > 100, "{boxes}");
        // the root's small system files sit in a "+N more" a pointer can find
        let g = layout(&t, t.root, 1040, 336, &style(3));
        let swap = t.resolve("swapfile.sys").unwrap();
        let (r, spot) = g.locate(&t, swap).expect("swapfile.sys is on the map");
        let rest = g.rest_of(0).expect("the root has a +N more");
        assert_eq!((r, spot), (g.items[rest].r, Spot::Within));
        assert!(r.min_side() >= 2.0, "{r:?}");
    }

    #[test]
    fn small_items_become_one_rest() {
        let t = tree(|b, root| {
            let d = b.push(root, "d", flags::DIR, 0, 0, 0);
            for (i, s) in [900u64, 600, 300].iter().enumerate() {
                b.push(d, &format!("big{i}.bin"), 0, s * MB, s * MB, 0);
            }
            for i in 0..10_000 {
                b.push(d, &format!("t{i}.txt"), 0, 30_000, 32_768, 100 + i);
            }
        });
        let d = t.resolve("d").unwrap();
        let g = layout(&t, d, 1000, 600, &style(3));
        let rests: Vec<&Item> = g.items.iter().filter(|it| it.tile == Tile::Rest).collect();
        assert_eq!(rests.len(), 1);
        let rest = rests[0];
        let drawn: Vec<&Item> = g.items[1..].iter().filter(|it| it.tile != Tile::Rest).collect();
        assert_eq!(rest.n as usize + drawn.len(), 10_003);
        let sizes: u64 = t.children(d).iter().map(|&c| t.node(c).alloc).sum();
        assert_eq!(drawn.iter().map(|it| it.bytes).sum::<u64>() + rest.bytes, sizes);
        assert_eq!(rest.files, 10_000);
        assert_eq!(rest.mtime, 100 + 9_999);
        assert!(g.items.len() < 50, "{}", g.items.len());
        for it in drawn {
            assert!(it.r.min_side() >= SMALL_SIDE && it.r.area() >= SMALL_AREA, "{:?}", it.r);
        }
    }

    #[test]
    fn free_space_tile_follows_show_free() {
        let mut t = tree(|b, root| {
            b.push(root, "big.iso", 0, 4000 * MB, 4000 * MB, 0);
            for i in 0..200 {
                b.push(root, &format!("t{i}.txt"), 0, 1000, 4096, 0);
            }
        });
        let free = t.add_virtual_child(t.root, "Free space", flags::FREE, 0, 3000 * MB);
        let on = layout(&t, t.root, 800, 500, &Style { show_free: true, ..style(3) });
        let i = on.find_node(free).expect("free space drawn");
        assert_eq!(on.items[i].tile, Tile::Space);
        assert_eq!(on.items[i].bytes, 3000 * MB);
        let off = layout(&t, t.root, 800, 500, &style(3));
        assert!(off.find_node(free).is_none());
        assert!(off.items.iter().all(|it| it.tile != Tile::Space));
    }

    #[test]
    fn headers_need_room_and_scale_with_ppp() {
        assert_eq!(header(1, 400.0, 300.0, 1.0), 26.0);
        assert_eq!(header(1, 70.0, 60.0, 1.0), 0.0);
        assert_eq!(header(2, 100.0, 60.0, 1.0), 20.0);
        assert_eq!(header(2, 90.0, 60.0, 1.0), 0.0);
        // deeper boxes: a compact strip when large
        assert_eq!(header(3, 500.0, 500.0, 1.0), 16.0);
        assert_eq!(header(5, 110.0, 70.0, 1.0), 16.0);
        assert_eq!(header(3, 100.0, 500.0, 1.0), 0.0);
        assert_eq!(header(1, 140.0, 120.0, 2.0), 0.0);
        assert_eq!(header(1, 160.0, 130.0, 2.0), 52.0);
        let t = mixed();
        let g1 = layout(&t, t.root, 1000, 600, &style(3));
        let big = g1.items.iter().find(|it| it.tile == Tile::Panel && it.depth == 1 && it.r.w() > 200.0 && it.r.h() > 150.0).expect("big panel");
        assert_eq!(big.head, 26.0);
        let g2 = layout(&t, t.root, 2000, 1200, &Style { ppp: 2.0, ..style(3) });
        let (n1, n2) = (g1.items.len() as f64, g2.items.len() as f64);
        assert!((n1 - n2).abs() <= n1 * 0.02, "{n1} vs {n2}");
        for it in &g1.items[1..] {
            // deeper down a sibling crossing the small-tile threshold reshuffles a row
            if it.tile == Tile::Rest || it.depth > 2 {
                continue;
            }
            let Some(j) = g2.find_node(it.node) else {
                continue;
            };
            let r2 = g2.items[j].r;
            for (a, b) in [(it.r.x0, r2.x0), (it.r.y0, r2.y0), (it.r.x1, r2.x1), (it.r.y1, r2.y1)] {
                assert!((a * 2.0 - b).abs() <= 2.0, "{:?} vs {:?}", it.r, r2);
            }
        }
    }

    #[test]
    fn hit_finds_tiles_headers_and_gaps() {
        let t = mixed();
        let g = layout(&t, t.root, 1000, 600, &style(3));
        let file = g.items.iter().position(|it| it.tile == Tile::File && it.depth == 2).unwrap();
        let r = g.items[file].r;
        assert_eq!(g.hit((r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0), Some(file));
        let panel = g.items.iter().position(|it| it.tile == Tile::Panel && it.depth == 1 && it.head > 0.0).unwrap();
        let p = g.items[panel].r;
        assert_eq!(g.hit(p.x0 + 20.0, p.y0 + 10.0), Some(panel));
        // the field padding and the gaps between depth-1 boxes belong to the root
        assert_eq!(g.hit(2.0, 2.0), Some(0));
        let gap = (g.items[panel].r.x0 - 1.0, (p.y0 + p.y1) / 2.0);
        if gap.0 > 6.0 {
            assert_eq!(g.hit(gap.0, gap.1), Some(0));
        }
        assert_eq!(g.hit(-1.0, 5.0), None);
        assert_eq!(g.hit(5.0, 600.0), None);
    }

    #[test]
    fn locate_matches_the_drawn_rect() {
        let t = mixed();
        let g3 = layout(&t, t.root, 1000, 600, &style(3));
        let g1 = layout(&t, t.root, 1000, 600, &style(1));
        let mut checked = 0;
        for it in &g3.items {
            if it.depth != 2 || it.tile == Tile::Rest {
                continue;
            }
            let (r, spot) = g1.locate(&t, it.node).unwrap();
            assert_eq!(spot, Spot::Inside);
            for (a, b) in [(it.r.x0, r.x0), (it.r.y0, r.y0), (it.r.x1, r.x1), (it.r.y1, r.y1)] {
                assert!((a - b).abs() <= 0.5, "{:?} vs {:?}", it.r, r);
            }
            checked += 1;
        }
        assert!(checked > 5);
        // drawn tiles locate to themselves, the location to nothing
        let f = g3.items.iter().position(|it| it.tile == Tile::File).unwrap();
        assert_eq!(g3.locate(&t, g3.items[f].node), Some((g3.items[f].r, Spot::Drawn)));
        assert_eq!(g3.locate(&t, t.root), None);
        // a lumped file sits in its folder's "+N more"
        let tiny = t.resolve("d0\\e0\\tiny3.txt").unwrap();
        let e0 = g3.find_node(t.resolve("d0\\e0").unwrap()).unwrap();
        assert_eq!(g3.items[e0].tile, Tile::Panel);
        let rest = g3.rest_of(e0).unwrap();
        assert_eq!(g3.locate(&t, tiny), Some((g3.items[rest].r, Spot::Within)));
        // outside the location
        let d1 = t.resolve("d1").unwrap();
        let in_d1 = layout(&t, d1, 600, 400, &style(3));
        assert_eq!(in_d1.locate(&t, tiny), None);
    }

    #[test]
    fn chain_at_descends_into_folder_tiles() {
        let t = mixed();
        let g = layout(&t, t.root, 1000, 600, &style(1));
        let g3 = layout(&t, t.root, 1000, 600, &style(3));
        let f = g3.items.iter().position(|it| it.tile == Tile::File && it.depth == 3 && it.r.w() > 6.0 && it.r.h() > 6.0).expect("a file two folders down");
        let r = g3.items[f].r;
        let (x, y) = ((r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0);
        let file = g3.items[f].node;
        let e = t.parent(file).unwrap();
        let d = t.parent(e).unwrap();
        assert_eq!(g.chain_at(&t, x, y), vec![d, e, file]);
        assert_eq!(g3.chain_at(&t, x, y), vec![d, e, file]);
        let (lr, spot) = g.locate(&t, file).unwrap();
        assert!(spot == Spot::Inside && lr.contains(x, y));
        assert!(g.chain_at(&t, -5.0, 0.0).is_empty());
        assert!(g.chain_at(&t, 1.0, 1.0).is_empty());
        // a folder too big to look into on a click ends the chain, as locate does
        let huge = tree(|b, root| {
            let d = b.push(root, "d", flags::DIR, 0, 0, 0);
            b.push(d, "big.bin", 0, 4000 * MB, 4000 * MB, 0);
            for i in 0..LOOK_INTO + 10 {
                b.push(d, &format!("t{i}"), 0, 4096, 4096, 0);
            }
            b.push(root, "other.bin", 0, 3000 * MB, 3000 * MB, 0);
        });
        let gh = layout(&huge, huge.root, 1000, 600, &style(1));
        let d = gh.find_node(huge.resolve("d").unwrap()).unwrap();
        assert_eq!(gh.items[d].tile, Tile::Folder);
        let r = gh.items[d].r;
        let (cx, cy) = ((r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0);
        assert_eq!(gh.chain_at(&huge, cx, cy), vec![gh.items[d].node]);
        assert_eq!(gh.locate(&huge, huge.resolve("d\\big.bin").unwrap()).map(|l| l.1), Some(Spot::Within));
    }

    #[test]
    fn deleted_and_link_copies_take_no_space() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let a = b.push(root, "a", flags::DIR, 0, 0, 0);
        let bb = b.push(root, "b", flags::DIR, 0, 0, 0);
        let l1 = b.push(a, "x.vhdx", 0, 2000 * MB, 2000 * MB, 0);
        let l2 = b.push(bb, "x-link.vhdx", 0, 2000 * MB, 2000 * MB, 0);
        b.push(bb, "keep.bin", 0, 500 * MB, 500 * MB, 0);
        b.push(a, "gone.iso", 0, 3000 * MB, 3000 * MB, 0);
        b.link_keys.push((l1, 5));
        b.link_keys.push((l2, 5));
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let gone = t.resolve("a\\gone.iso").unwrap();
        t.remove_subtree(gone);
        let g = layout(&t, t.root, 800, 500, &style(0));
        assert!(g.find_node(gone).is_none());
        let dup = [t.resolve("a\\x.vhdx").unwrap(), t.resolve("b\\x-link.vhdx").unwrap()].into_iter().find(|&n| t.node(n).flags & flags::LINK_DUP != 0).unwrap();
        assert!(g.find_node(dup).is_none());
        let top: u64 = g.items.iter().filter(|it| it.depth == 1).map(|it| it.bytes).sum();
        assert_eq!(top, t.node(t.root).alloc);
        assert_eq!(top, 2500 * MB);
    }

    fn cleanup_tree() -> Tree {
        tree(|b, root| {
            let temp = b.push(root, "Temp", flags::DIR, 0, 0, 0);
            let keep = b.push(temp, "keep", flags::DIR, 0, 0, 0);
            b.push(keep, "k.bin", 0, 300 * MB, 300 * MB, 0);
            b.push(temp, "junk.tmp", 0, 700 * MB, 700 * MB, 0);
            let ex = b.push(root, "Excl", flags::DIR, 0, 0, 0);
            let fl = b.push(ex, "cache", flags::DIR, 0, 0, 0);
            b.push(fl, "c.bin", 0, 400 * MB, 400 * MB, 0);
            b.push(ex, "own.bin", 0, 200 * MB, 200 * MB, 0);
            let mixed = b.push(root, "Mixed", flags::DIR, 0, 0, 0);
            let gen = b.push(mixed, "gen", flags::DIR, 0, 0, 0);
            b.push(gen, "g.bin", 0, 700 * MB, 700 * MB, 0);
            b.push(mixed, "src.rs", 0, 300 * MB, 300 * MB, 0);
            b.push(root, "plain.doc", 0, 600 * MB, 600 * MB, 0);
        })
    }

    #[test]
    fn cleanup_classes_with_exclusions() {
        let t = cleanup_tree();
        let n = |p: &str| t.resolve(p).unwrap();
        let mut flagged = FxHashMap::default();
        flagged.insert(n("Temp"), Safety::Safe);
        flagged.insert(n("Excl\\cache"), Safety::Rebuild);
        flagged.insert(n("Mixed\\gen"), Safety::Review);
        let excluded: FxHashSet<u32> = [n("Temp\\keep"), n("Excl")].into_iter().collect();
        let dom = t.dominant_kinds();
        let lens = Lens::Cleanup { dom: &dom, flagged: &flagged, excluded: &excluded };
        let g = layout(&t, t.root, 1000, 600, &style(0));
        let sh = shade(&t, &g, &lens);
        let cls = |p: &str| sh.class[g.find_node(n(p)).unwrap_or_else(|| panic!("{p} not drawn"))];
        assert_eq!(cls("Temp\\keep\\k.bin"), class::EXCLUDED);
        assert_eq!(cls("Temp\\junk.tmp"), class::SAFE);
        assert_eq!(cls("Excl\\cache\\c.bin"), class::EXCLUDED);
        assert_eq!(cls("Excl\\own.bin"), class::EXCLUDED);
        assert_eq!(cls("Mixed\\gen\\g.bin"), class::REVIEW);
        assert_eq!(cls("plain.doc"), class::NOT_FLAGGED);
        assert_eq!(sh.tag[0], class::NOT_FLAGGED);
        // exact bytes per class at the location
        let below = sh.below[&t.root];
        assert_eq!(below[class::SAFE as usize], 700 * MB);
        assert_eq!(below[class::EXCLUDED as usize], 900 * MB);
        assert_eq!(below[class::REVIEW as usize], 700 * MB);
        assert_eq!(below[class::REBUILD as usize], 0);
        let legend: FxHashMap<u8, u64> = sh.legend.iter().copied().collect();
        assert_eq!(legend[&class::EXCLUDED], 900 * MB);
        assert_eq!(legend[&class::NOT_FLAGGED], 900 * MB);
        assert_eq!(sh.legend.iter().map(|x| x.1).sum::<u64>(), t.node(t.root).alloc);
        assert!(sh.legend.windows(2).all(|w| w[0].0 < w[1].0), "class order");
        // folder tiles take the class holding most of their bytes
        let g1 = layout(&t, t.root, 1000, 600, &style(1));
        let s1 = shade(&t, &g1, &lens);
        let c1 = |p: &str| s1.class[g1.find_node(n(p)).unwrap()];
        assert_eq!(c1("Mixed"), class::REVIEW);
        assert_eq!(c1("Temp"), class::SAFE);
        assert_eq!(c1("Excl"), class::EXCLUDED);
        // an excluded folder above the location makes it all excluded
        let inside = layout(&t, n("Excl\\cache"), 600, 400, &style(3));
        let si = shade(&t, &inside, &lens);
        assert_eq!(si.tag[0], class::EXCLUDED);
        assert_eq!(si.class[inside.find_node(n("Excl\\cache\\c.bin")).unwrap()], class::EXCLUDED);
        assert_eq!(si.legend, vec![(class::EXCLUDED, 400 * MB)]);
    }

    #[test]
    fn cleanup_bands_follow_bytes() {
        // a: 30 % in a safe-to-clean folder; c: 1 % in one
        let t = tree(|b, root| {
            let a = b.push(root, "a", flags::DIR, 0, 0, 0);
            let cache = b.push(a, "cache", flags::DIR, 0, 0, 0);
            b.push(cache, "x.bin", 0, 300 * MB, 300 * MB, 0);
            b.push(a, "data.bin", 0, 700 * MB, 700 * MB, 0);
            let c = b.push(root, "c", flags::DIR, 0, 0, 0);
            let tmp = b.push(c, "tmp", flags::DIR, 0, 0, 0);
            b.push(tmp, "t.bin", 0, 10 * MB, 10 * MB, 0);
            b.push(c, "big.bin", 0, 990 * MB, 990 * MB, 0);
        });
        let n = |p: &str| t.resolve(p).unwrap();
        let mut flagged = FxHashMap::default();
        flagged.insert(n("a\\cache"), Safety::Safe);
        flagged.insert(n("c\\tmp"), Safety::Safe);
        let excluded = FxHashSet::default();
        let dom = t.dominant_kinds();
        let lens = Lens::Cleanup { dom: &dom, flagged: &flagged, excluded: &excluded };
        let shows = |sh: &Shade, i: usize, c: u8| {
            sh.bands.get(&(i as u32)).is_some_and(|b| b.iter().any(|e| e.0 == c)) || sh.parts.get(&(i as u32)).is_some_and(|p| p.iter().any(|e| e.1 == c))
        };
        // a small tile has no room to show where: bands by bytes
        let g = layout(&t, t.root, 76, 60, &style(1));
        let sh = shade(&t, &g, &lens);
        let a = g.find_node(n("a")).unwrap();
        let ar = g.items[a].r;
        assert_eq!(g.items[a].tile, Tile::Folder);
        assert!(ar.w() <= 40.0 && ar.h() <= 50.0, "{ar:?}");
        assert_eq!(sh.bands[&(a as u32)], vec![(class::SAFE, 300 * MB), (class::NOT_FLAGGED, 700 * MB)]);
        assert!(!sh.parts.contains_key(&(a as u32)));
        assert_eq!(sh.class[a], class::NOT_FLAGGED);
        // a large one shows its safe folder where it is
        let g = layout(&t, t.root, 800, 500, &style(1));
        let sh = shade(&t, &g, &lens);
        let a = g.find_node(n("a")).unwrap();
        assert!(shows(&sh, a, class::SAFE));
        assert!(!sh.bands.contains_key(&(a as u32)));
        // 1 %: neither
        for (w, h) in [(76, 60), (800, 500)] {
            let g = layout(&t, t.root, w, h, &style(1));
            let sh = shade(&t, &g, &lens);
            let c = g.find_node(n("c")).unwrap();
            assert!(!sh.bands.contains_key(&(c as u32)) && !sh.parts.contains_key(&(c as u32)));
        }
        // no bands in the other lenses
        let tl = shade(&t, &g, &Lens::Type { dom: &dom });
        assert!(tl.bands.is_empty() && tl.parts.is_empty());
    }

    #[test]
    fn small_folder_tiles_still_show_every_cleanup_class() {
        // folders of about 30x20 px with 30 % safe to clean in a subfolder, on any map
        let t = tree(|b, root| {
            for i in 0..40 {
                let d = b.push(root, &format!("d{i}"), flags::DIR, 0, 0, 0);
                let cache = b.push(d, "cache", flags::DIR, 0, 0, 0);
                for k in 0..3 {
                    b.push(cache, &format!("c{k}.bin"), 0, 100 * MB, 100 * MB, 0);
                }
                for k in 0..7 {
                    b.push(d, &format!("f{k}.bin"), 0, 100 * MB, 100 * MB, 0);
                }
            }
        });
        let mut flagged = FxHashMap::default();
        for i in 0..40 {
            flagged.insert(t.resolve(&format!("d{i}\\cache")).unwrap(), Safety::Safe);
        }
        let excluded = FxHashSet::default();
        let dom = t.dominant_kinds();
        let lens = Lens::Cleanup { dom: &dom, flagged: &flagged, excluded: &excluded };
        let mut sizes = Vec::new();
        for (w, h) in [(260, 190), (420, 300), (1040, 336), (1600, 700)] {
            for levels in [1u8, 3] {
                let g = layout(&t, t.root, w, h, &style(levels));
                let sh = shade(&t, &g, &lens);
                for (i, it) in g.items.iter().enumerate().filter(|(_, it)| it.tile == Tile::Folder && it.depth == 1) {
                    let banded = sh.bands.get(&(i as u32)).is_some_and(|b| b.contains(&(class::SAFE, 300 * MB)));
                    let part = sh.parts.get(&(i as u32)).is_some_and(|p| p.iter().any(|e| e.1 == class::SAFE));
                    assert!(banded || part, "{w}x{h} levels {levels}: {:?}", it.r);
                    sizes.push(it.r.w() * it.r.h());
                }
            }
        }
        assert!(sizes.iter().any(|&a| a <= 30.0 * 20.0 * 1.3), "a small tile was tried");
    }

    #[test]
    fn lit_contains_matches() {
        let t = mixed();
        let g = layout(&t, t.root, 1000, 600, &style(1));
        let n = |p: &str| t.resolve(p).unwrap();
        let hits: FxHashSet<u32> = [n("d2\\e1\\f3.bin")].into_iter().collect();
        let l = lit(&t, &g, &hits);
        assert!(l[g.find_node(n("d2")).unwrap()]);
        assert!(!l[g.find_node(n("d3")).unwrap()]);
        assert!(l[0]);
        // a match among the small items lights the "+N more"
        let e = n("d4\\e0");
        let ge = layout(&t, e, 300, 200, &style(3));
        let rest = ge.rest_of(0).expect("tiny files lumped");
        let hits: FxHashSet<u32> = [n("d4\\e0\\tiny7.txt")].into_iter().collect();
        let l = lit(&t, &ge, &hits);
        assert!(l[rest]);
        assert!(ge.items.iter().enumerate().filter(|(_, it)| it.tile == Tile::File).all(|(i, _)| !l[i]));
        // everything below a matching folder is lit
        let hits: FxHashSet<u32> = [e].into_iter().collect();
        assert!(lit(&t, &ge, &hits).iter().all(|&x| x));
    }

    #[test]
    fn type_and_age_classes() {
        let now = 2_000 * 1440;
        let mut t = tree(|b, root| {
            let v = b.push(root, "videos", flags::DIR, 0, 0, 0);
            b.push(v, "a.mp4", 0, 900 * MB, 900 * MB, now - 1440);
            b.push(v, "b.mp4", 0, 800 * MB, 800 * MB, now - 1440);
            b.push(root, "old.zip", 0, 500 * MB, 500 * MB, now - 900 * 1440);
        });
        t.add_virtual_child(t.root, "Unaccounted space", flags::UNACCOUNTED, 0, 300 * MB);
        let dom = t.dominant_kinds();
        let ages = t.dominant_ages(now);
        let g = layout(&t, t.root, 800, 500, &style(1));
        let n = |p: &str| g.find_node(t.resolve(p).unwrap()).unwrap();
        let ty = shade(&t, &g, &Lens::Type { dom: &dom });
        assert_eq!(ty.class[n("videos")], Kind::Video as u8);
        assert_eq!(ty.class[n("old.zip")], Kind::Archive as u8);
        let ua = n("Unaccounted space");
        assert_eq!(g.items[ua].tile, Tile::Space);
        assert_eq!(ty.class[ua], NO_CLASS);
        // pseudo nodes are not a file type
        assert_eq!(ty.legend, vec![(Kind::Video as u8, 1700 * MB), (Kind::Archive as u8, 500 * MB)]);
        let ag = shade(&t, &g, &Lens::Age { dom: &dom, dom_age: &ages });
        assert_eq!(ag.class[n("videos")], 0);
        assert_eq!(ag.class[n("old.zip")], 5);
        assert_eq!(ag.kind[n("videos")], Kind::Video as u8);
        assert_eq!(ag.legend, vec![(0, 1700 * MB), (5, 500 * MB)]);
        let comp = composition(&t, &g, &ag, &Lens::Age { dom: &dom, dom_age: &ages }, n("videos"), 256, 20_000);
        assert_eq!(comp, vec![(0, 1700 * MB)]);
    }

    #[test]
    fn legends_leave_out_what_no_tile_shows() {
        let now = 2_000 * 1440;
        let mut t = tree(|b, root| {
            for i in 0..50 {
                // folders with blocks of their own and new files
                let d = b.push(root, &format!("d{i}"), flags::DIR, 0, 64 * MB, now - 1440);
                b.push(d, "f.bin", 0, 500 * MB, 500 * MB, now - 1440);
            }
            let tmp = b.push(root, "tmp", flags::DIR, 0, 0, now);
            b.push(tmp, "t.bin", 0, 2000 * MB, 2000 * MB, now - 1440);
        });
        t.add_virtual_child(t.root, "Unaccounted space", flags::UNACCOUNTED, 0, 5000 * MB);
        let dom = t.dominant_kinds();
        let ages = t.dominant_ages(now);
        let g = layout(&t, t.root, 1000, 600, &style(1));
        // a folder's own blocks take its colour: no "Unknown" age
        let ag = shade(&t, &g, &Lens::Age { dom: &dom, dom_age: &ages });
        assert!(ag.legend.iter().all(|e| e.0 != AGE_UNKNOWN), "{:?}", ag.legend);
        assert_eq!(ag.legend.iter().map(|e| e.1).sum::<u64>(), t.node(t.root).alloc - 5000 * MB);
        // unaccounted space is in no Cleanup class either
        let mut flagged = FxHashMap::default();
        flagged.insert(t.resolve("tmp").unwrap(), Safety::Safe);
        let excluded = FxHashSet::default();
        let cl = shade(&t, &g, &Lens::Cleanup { dom: &dom, flagged: &flagged, excluded: &excluded });
        let legend: FxHashMap<u8, u64> = cl.legend.iter().copied().collect();
        assert_eq!(legend[&class::SAFE], 2000 * MB);
        assert_eq!(legend[&class::NOT_FLAGGED], 50 * 564 * MB);
        let ua = g.items.iter().position(|it| it.tile == Tile::Space).expect("unaccounted drawn");
        assert_eq!(cl.class[ua], NO_CLASS);
        assert!(composition(&t, &g, &cl, &Lens::Cleanup { dom: &dom, flagged: &flagged, excluded: &excluded }, ua, 256, 20_000).is_empty());
    }

    #[test]
    fn a_type_filter_lights_every_tile_holding_the_type() {
        let t = tree(|b, root| {
            let a = b.push(root, "a", flags::DIR, 0, 0, 0);
            b.push(a, "big.doc", 0, 3000 * MB, 3000 * MB, 0);
            b.push(a, "clip.mp4", 0, 40 * MB, 40 * MB, 0);
            let bb = b.push(root, "b", flags::DIR, 0, 0, 0);
            b.push(bb, "other.doc", 0, 2000 * MB, 2000 * MB, 0);
            b.push(root, "movie.mp4", 0, 1000 * MB, 1000 * MB, 0);
            let c = b.push(root, "c", flags::DIR, 0, 0, 0);
            b.push(c, "c.doc", 0, 900 * MB, 900 * MB, 0);
            for i in 0..2000 {
                b.push(c, &format!("t{i}.txt"), 0, MB / 4, MB / 4, 0);
            }
            b.push(c, "tiny.mp4", 0, MB / 4, MB / 4, 0);
        });
        let below = t.kinds_below();
        let n = |p: &str| t.resolve(p).unwrap();
        let v = Kind::Video as u8;
        // a mostly-documents folder holding a video is lit, one without is not
        let g = layout(&t, t.root, 1000, 600, &style(1));
        let l = kind_lit(&t, &g, &below, v);
        assert!(l[g.find_node(n("a")).unwrap()]);
        assert!(!l[g.find_node(n("b")).unwrap()]);
        assert!(l[g.find_node(n("movie.mp4")).unwrap()]);
        // a video among the small items lights the "+N more", not the files beside it
        let gc = layout(&t, n("c"), 600, 400, &style(3));
        let lc = kind_lit(&t, &gc, &below, v);
        let rest = gc.rest_of(0).expect("small files lumped");
        assert!(lc[rest]);
        assert!(!lc[gc.find_node(n("c\\c.doc")).unwrap()]);
        assert!(below[t.root as usize] & (1 << Kind::Document as u8) != 0);
    }

    #[test]
    fn cleanup_colours_sit_where_their_folders_are() {
        let t = tree(|b, root| {
            let a = b.push(root, "a", flags::DIR, 0, 0, 0);
            let local = b.push(a, "Local", flags::DIR, 0, 0, 0);
            let temp = b.push(local, "Temp", flags::DIR, 0, 0, 0);
            b.push(temp, "x.tmp", 0, 600 * MB, 600 * MB, 0);
            b.push(local, "keep.bin", 0, 900 * MB, 900 * MB, 0);
            b.push(a, "data.bin", 0, 2500 * MB, 2500 * MB, 0);
            b.push(root, "other.bin", 0, 3000 * MB, 3000 * MB, 0);
        });
        let n = |p: &str| t.resolve(p).unwrap();
        let mut flagged = FxHashMap::default();
        flagged.insert(n("a\\Local\\Temp"), Safety::Safe);
        let excluded = FxHashSet::default();
        let dom = t.dominant_kinds();
        let lens = Lens::Cleanup { dom: &dom, flagged: &flagged, excluded: &excluded };
        let g = layout(&t, t.root, 1000, 600, &style(1));
        let sh = shade(&t, &g, &lens);
        let a = g.find_node(n("a")).unwrap();
        assert_eq!(g.items[a].tile, Tile::Folder);
        assert_eq!(sh.class[a], class::NOT_FLAGGED);
        // Temp, two folders down, is green where its ring would be
        let (tr, spot) = g.locate(&t, n("a\\Local\\Temp")).unwrap();
        assert_eq!(spot, Spot::Inside);
        let parts = &sh.parts[&(a as u32)];
        let (pr, pc) = parts.iter().find(|p| p.1 == class::SAFE).copied().expect("a safe part");
        assert_eq!(pc, class::SAFE);
        assert!(pr.x0 <= tr.x0 && pr.y0 <= tr.y0 && pr.x1 >= tr.x1 && pr.y1 >= tr.y1, "{pr:?} vs {tr:?}");
        assert!(pr.area() <= tr.area() * 1.5);
        // inside the tile, every part stays in it, big enough for a tile
        let ar = g.items[a].r;
        assert!(parts.iter().all(|(r, _)| r.x0 >= ar.x0 && r.y0 >= ar.y0 && r.x1 <= ar.x1 && r.y1 <= ar.y1));
        assert!(parts.iter().all(|(r, _)| r.min_side() >= SMALL_SIDE && r.area() >= SMALL_AREA));
        assert!(!sh.bands.contains_key(&(a as u32)));
        // one class only: no parts
        let none: FxHashMap<u32, Safety> = FxHashMap::default();
        let plain = shade(&t, &g, &Lens::Cleanup { dom: &dom, flagged: &none, excluded: &excluded });
        assert!(plain.parts.is_empty());
    }

    #[test]
    fn mounts_are_located_under_folder_tiles() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let wsl = b.push(root, "wsl", flags::DIR, 0, 0, 0);
        let deep = b.push(wsl, "distro", flags::DIR, 0, 0, 0);
        b.push(deep, "ext4.vhdx", 0, 8000 * MB, 8000 * MB, 0);
        b.push(root, "other.bin", 0, 3000 * MB, 3000 * MB, 0);
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let vhdx = t.resolve("wsl\\distro\\ext4.vhdx").unwrap();
        let mut lb = TreeBuilder::new(false);
        let r = lb.push(NONE, "/", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        lb.root = r;
        let home = lb.push(r, "home", flags::DIR, 0, 4096, 0);
        lb.push(home, "model.gguf", 0, 6000 * MB, 6000 * MB, 0);
        let info = crate::codec::HelperInfo { total_bytes: 1 << 40, free_bytes: (1 << 40) - 6000 * MB, used_bytes: 6000 * MB, ..Default::default() };
        t.graft(vhdx, &crate::wsl::wrap_for_graft(lb, &info, 8000 * MB, "Ubuntu"), "Ubuntu");
        let g1 = layout(&t, t.root, 1000, 600, &style(1));
        assert_eq!(g1.mounts.len(), 1);
        let (c, r, drawn) = g1.mounts[0];
        assert_eq!(c, vhdx);
        assert!(!drawn && r.w() >= 8.0);
        let wr = g1.items[g1.find_node(t.resolve("wsl").unwrap()).unwrap()].r;
        assert!(r.x0 >= wr.x0 && r.x1 <= wr.x1 && r.y0 >= wr.y0 && r.y1 <= wr.y1);
        let g0 = layout(&t, t.root, 1000, 600, &style(0));
        assert_eq!(g0.mounts.len(), 1);
        assert!(g0.mounts[0].2, "drawn on its own");
        // inside the disk there is no frame to draw
        let inner = layout(&t, vhdx, 600, 400, &style(3));
        assert!(inner.mounts.is_empty());
    }

    #[test]
    fn a_disk_lumped_with_small_items_gets_no_frame() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let d = b.push(root, "d", flags::DIR, 0, 0, 0);
        b.push(d, "ext4.vhdx", 0, MB, MB, 0);
        for i in 0..4000 {
            b.push(d, &format!("f{i}.bin"), 0, 20 * MB, 20 * MB, 0);
        }
        b.push(root, "big.bin", 0, 9000 * MB, 9000 * MB, 0);
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let vhdx = t.resolve("d\\ext4.vhdx").unwrap();
        let mut lb = TreeBuilder::new(false);
        let r = lb.push(NONE, "/", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        lb.root = r;
        lb.push(r, "x.bin", 0, MB / 2, MB / 2, 0);
        let info = crate::codec::HelperInfo { total_bytes: 1 << 40, free_bytes: 1 << 39, used_bytes: MB / 2, ..Default::default() };
        t.graft(vhdx, &crate::wsl::wrap_for_graft(lb, &info, MB, "Ubuntu"), "Ubuntu");
        for levels in [1, 3] {
            let g = layout(&t, t.root, 1000, 600, &style(levels));
            let (_, spot) = g.locate(&t, vhdx).expect("located");
            assert_eq!(spot, Spot::Within, "levels {levels}");
            assert!(g.mounts.is_empty(), "levels {levels}: {:?}", g.mounts);
        }
    }

    #[test]
    fn squarify_covers_area() {
        let sizes: Vec<f64> = [6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0].iter().map(|a| a * 100.0).collect();
        let (mut out, mut rows) = (Vec::new(), Vec::new());
        let r = TmRect::new(0.0, 0.0, 60.0, 40.0);
        squarify(&sizes, r, &mut out, &mut rows);
        assert_eq!(out.len(), sizes.len());
        let area: f32 = out.iter().map(|r| r.area()).sum();
        assert!((area - 2400.0).abs() < 1.0, "{area}");
        for r in &out {
            assert!(r.w() > 0.0 && r.h() > 0.0);
        }
        // rows start in order, the first with all of r free; each row's free
        // rect holds every rect from that row on
        assert_eq!(rows[0], (0, r));
        assert!(rows.windows(2).all(|w| w[0].0 < w[1].0));
        for (k, &(s, fr)) in rows.iter().enumerate() {
            let e = rows.get(k + 1).map_or(out.len(), |x| x.0);
            assert!(e > s);
            for q in &out[s..] {
                assert!(q.x0 >= fr.x0 - 1e-3 && q.y0 >= fr.y0 - 1e-3 && q.x1 <= fr.x1 + 1e-3 && q.y1 <= fr.y1 + 1e-3);
            }
            let row_area: f32 = out[s..].iter().map(|r| r.area()).sum();
            assert!((row_area - fr.area()).abs() < 1.0);
        }
    }

    #[test]
    #[ignore]
    fn layout_two_million_nodes() {
        let t = tree(|b, root| {
            let mut seed = 1u64;
            let mut rnd = move |m: u64| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (seed >> 33) % m
            };
            let mut dirs = vec![root];
            while b.nodes.len() < 2_000_000 {
                let p = dirs[rnd(dirs.len() as u64) as usize];
                if rnd(8) == 0 {
                    dirs.push(b.push(p, "d", flags::DIR, 0, 0, 0));
                } else {
                    let e = rnd(14);
                    let s = 1 + rnd(1 << (8 + e));
                    b.push(p, "f.bin", 0, s, s, 0);
                }
            }
            // one flat folder of half a million files
            let flat = b.push(root, "flat", flags::DIR, 0, 0, 0);
            for _ in 0..500_000 {
                b.push(flat, "x.txt", 0, 1 << 20, 1 << 20, 0);
            }
        });
        let dom = t.dominant_kinds();
        let mut flagged = FxHashMap::default();
        for id in (0..t.nodes.len() as u32).step_by(997) {
            flagged.insert(id, Safety::Safe);
        }
        let excluded = FxHashSet::default();
        let flat = t.resolve("flat").unwrap();
        for (loc, levels) in [(t.root, 3), (t.root, 0), (flat, 3)] {
            let t0 = std::time::Instant::now();
            let g = layout(&t, loc, 1600, 700, &style(levels));
            let t1 = t0.elapsed();
            let sh = shade(&t, &g, &Lens::Type { dom: &dom });
            let t2 = t0.elapsed();
            let sc = shade(&t, &g, &Lens::Cleanup { dom: &dom, flagged: &flagged, excluded: &excluded });
            let t3 = t0.elapsed();
            eprintln!(
                "{} levels {levels}: {} items, layout {:.1} ms, type shade {:.1} ms, cleanup shade {:.1} ms ({} legend)",
                t.name(loc),
                g.items.len(),
                t1.as_secs_f64() * 1e3,
                (t2 - t1).as_secs_f64() * 1e3,
                (t3 - t2).as_secs_f64() * 1e3,
                sh.legend.len() + sc.legend.len()
            );
        }
    }
}
