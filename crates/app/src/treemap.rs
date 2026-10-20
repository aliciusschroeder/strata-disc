//! Squarified cushion treemap rendered on worker threads into a texture.

use crate::theme::{kind_color, mix, Pal};
use egui::{Color32, ColorImage};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;
use strata_core::insights::Safety;
use strata_core::kind::Kind;
use strata_core::tree::{flags, SyncPtr, Tree};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, Default)]
pub enum ColorMode {
    #[default]
    Type,
    Age,
    Cleanup,
}

#[derive(Clone, Copy, Debug)]
pub struct TmRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl TmRect {
    pub fn w(&self) -> f32 {
        self.x1 - self.x0
    }
    pub fn h(&self) -> f32 {
        self.y1 - self.y0
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Item {
    pub r: TmRect,
    /// Tree node; for lumped remainders, the parent directory.
    pub node: u32,
    pub first: u32,
    pub count: u32,
    pub lumped: bool,
    pub parent: u32,
}

pub struct Layout {
    pub items: Vec<Item>,
    pub w: usize,
    pub h: usize,
    pub root_node: u32,
    /// Cushion surface coefficients per item (reused when only colors change).
    pub surf: Vec<[f32; 4]>,
    /// Node -> item index for visible (non-lumped) items.
    pub index: FxHashMap<u32, usize>,
    /// Share of the area per file type, largest first (for the legend).
    pub kinds: Vec<(Kind, f32)>,
    /// Inputs the geometry depends on: (gen, show_free).
    pub geo_key: (u64, bool),
}

impl Layout {
    /// Deepest item index under the point (physical pixels).
    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        if self.items.is_empty() || !self.items[0].r.contains(x, y) {
            return None;
        }
        let mut cur = 0usize;
        loop {
            let it = &self.items[cur];
            if it.count == 0 {
                return Some(cur);
            }
            let s = it.first as usize;
            let e = s + it.count as usize;
            match (s..e).find(|&i| self.items[i].r.contains(x, y)) {
                Some(i) => cur = i,
                None => return Some(cur),
            }
        }
    }

    /// Chain of item indices from root to `idx`.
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

    /// Item index for a node if it is visible in this layout.
    pub fn find_node(&self, node: u32) -> Option<usize> {
        self.index.get(&node).copied()
    }
}

#[derive(Clone)]
pub struct Params {
    pub mode: ColorMode,
    pub dark: bool,
    pub now: u32,
    /// Node -> safety for cleanup lens (insight items).
    pub cleanup: Arc<FxHashMap<u32, Safety>>,
    /// If set, only these nodes (and their descendants) are drawn at full brightness.
    pub highlight: Option<Arc<FxHashSet<u32>>>,
    pub kind_filter: Option<Kind>,
    pub show_free: bool,
    pub pal: Pal,
}

pub struct Rendered {
    pub image: ColorImage,
    pub layout: Layout,
    /// Dominant file type per node (see Tree::dominant_kinds), kept for the next render.
    pub dom: Arc<Vec<u8>>,
}

fn argmax_kind(h: &[u64; 16]) -> Kind {
    let mut best = (0usize, 0u64);
    for (k, &b) in h.iter().enumerate() {
        if b > best.1 {
            best = (k, b);
        }
    }
    Kind::from_u8(best.0 as u8)
}

const MIN_AREA: f32 = 3.0;

struct Builder<'a> {
    t: &'a Tree,
    items: Vec<Item>,
    /// cushion coefficients per item
    surf: Vec<[f32; 4]>,
    show_free: bool,
}

const H0: f32 = 0.42;
const F: f32 = 0.82;

fn add_ridge(s: &mut [f32; 4], r: &TmRect, h: f32) {
    let w = r.w().max(0.0001);
    let hh = r.h().max(0.0001);
    s[0] += 4.0 * h * (r.x1 + r.x0) / w;
    s[1] -= 4.0 * h / w;
    s[2] += 4.0 * h * (r.y1 + r.y0) / hh;
    s[3] -= 4.0 * h / hh;
}

fn worst(row_sum: f64, row_min: f64, row_max: f64, side: f64) -> f64 {
    let s2 = row_sum * row_sum;
    let w2 = side * side;
    (w2 * row_max / s2).max(s2 / (w2 * row_min))
}

impl<'a> Builder<'a> {
    fn size_of(&self, id: u32) -> u64 {
        let n = self.t.node(id);
        if n.flags & (flags::DELETED | flags::LINK_DUP) != 0 {
            0
        } else if n.flags & flags::FREE != 0 && !self.show_free {
            0
        } else {
            n.alloc
        }
    }

    /// Lays out children of item `idx` (a directory) inside its rect.
    fn layout_children(&mut self, idx: usize, depth: u8) {
        let it = self.items[idx];
        let node = it.node;
        let r = it.r;
        let area = (r.w() * r.h()) as f64;
        if r.w() < 2.0 || r.h() < 2.0 {
            return;
        }
        let kids = self.t.children(node);
        let total: u64 = kids.iter().map(|&c| self.size_of(c)).sum();
        if total == 0 {
            return;
        }
        let scale = area / total as f64;
        // Collect children above the size threshold; lump the rest.
        let mut sizes: Vec<(u32, f64)> = Vec::with_capacity(kids.len().min(4096));
        let mut rest = 0.0f64;
        for &c in kids {
            let a = self.size_of(c) as f64 * scale;
            if a <= 0.0 {
                continue;
            }
            if a < MIN_AREA as f64 || !rest.eq(&0.0) {
                rest += a;
            } else {
                sizes.push((c, a));
            }
        }
        if sizes.is_empty() && rest <= 0.0 {
            return;
        }
        // children already sorted by alloc descending in the tree
        let first = self.items.len() as u32;
        let base_surf = self.surf[idx];
        let mut placed: Vec<(u32, TmRect, bool)> = Vec::with_capacity(sizes.len() + 1);
        let mut entries: Vec<(u32, f64, bool)> = sizes.into_iter().map(|(c, a)| (c, a, false)).collect();
        if rest > 0.0 {
            entries.push((node, rest, true));
        }
        squarify(&entries, r, &mut placed);
        let h = H0 * F.powi(depth as i32);
        for (n, rr, lumped) in placed {
            let mut s = base_surf;
            add_ridge(&mut s, &rr, h);
            self.items.push(Item { r: rr, node: n, first: 0, count: 0, lumped, parent: idx as u32 });
            self.surf.push(s);
        }
        let count = self.items.len() as u32 - first;
        self.items[idx].first = first;
        self.items[idx].count = count;
        for i in first..first + count {
            let ci = self.items[i as usize];
            if !ci.lumped && self.t.node(ci.node).child_count > 0 && ci.r.w() >= 2.0 && ci.r.h() >= 2.0 {
                self.layout_children(i as usize, depth + 1);
            }
        }
    }
}

fn squarify(entries: &[(u32, f64, bool)], r: TmRect, out: &mut Vec<(u32, TmRect, bool)>) {
    let mut x0 = r.x0 as f64;
    let mut y0 = r.y0 as f64;
    let x1 = r.x1 as f64;
    let y1 = r.y1 as f64;
    let mut i = 0usize;
    while i < entries.len() {
        let w = x1 - x0;
        let h = y1 - y0;
        if w <= 0.0 || h <= 0.0 {
            break;
        }
        let side = w.min(h);
        // grow the row while the worst aspect ratio improves
        let mut sum = entries[i].1;
        let mut mn = entries[i].1;
        let mut mx = entries[i].1;
        let mut j = i + 1;
        let mut cur_worst = worst(sum, mn, mx, side);
        while j < entries.len() {
            let a = entries[j].1;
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
        let last_row = j >= entries.len();
        if w >= h {
            // vertical strip on the left
            let strip = if last_row { w } else { sum / h };
            let mut yy = y0;
            for (k, e) in entries[i..j].iter().enumerate() {
                let hh = if k + 1 == j - i { y1 - yy } else { e.1 / strip };
                let rr = TmRect { x0: x0 as f32, y0: yy as f32, x1: (x0 + strip) as f32, y1: (yy + hh) as f32 };
                out.push((e.0, rr, e.2));
                yy += hh;
            }
            x0 += strip;
        } else {
            let strip = if last_row { h } else { sum / w };
            let mut xx = x0;
            for (k, e) in entries[i..j].iter().enumerate() {
                let ww = if k + 1 == j - i { x1 - xx } else { e.1 / strip };
                let rr = TmRect { x0: xx as f32, y0: y0 as f32, x1: (xx + ww) as f32, y1: (y0 + strip) as f32 };
                out.push((e.0, rr, e.2));
                xx += ww;
            }
            y0 += strip;
        }
        i = j;
    }
}

/// Sequential age scale: recent data is cool and quiet, old data warm and
/// prominent, since old data is what a cleanup looks for.
pub fn age_color(mtime: u32, now: u32) -> Color32 {
    if mtime == 0 {
        return Color32::from_rgb(0x80, 0x80, 0x80);
    }
    let d = now.saturating_sub(mtime) / 1440;
    let i = match d {
        0..=7 => 0,
        8..=30 => 1,
        31..=90 => 2,
        91..=365 => 3,
        366..=730 => 4,
        _ => 5,
    };
    AGE_LEGEND[i].1
}

pub const AGE_LEGEND: [(&str, Color32); 6] = [
    ("< 1 week", Color32::from_rgb(0x3E, 0x6F, 0xB8)),
    ("< 1 month", Color32::from_rgb(0x3A, 0x9C, 0xB0)),
    ("< 3 months", Color32::from_rgb(0x5F, 0xB0, 0x7A)),
    ("< 1 year", Color32::from_rgb(0xD9, 0xC1, 0x4A)),
    ("< 2 years", Color32::from_rgb(0xEE, 0x8C, 0x3A)),
    ("older", Color32::from_rgb(0xE0, 0x4F, 0x4A)),
];

fn safety_from_tag(tag: u8) -> Option<Safety> {
    match tag {
        1 => Some(Safety::Safe),
        2 => Some(Safety::Rebuild),
        3 => Some(Safety::Review),
        4 => Some(Safety::Info),
        _ => None,
    }
}

/// Lays out and shades the treemap for `root` at `w`×`h` physical pixels.
/// A previous layout with the same geometry is reused, so color, search and
/// filter changes only re-shade.
pub fn render(t: &Tree, root: u32, w: usize, h: usize, p: &Params, geo_key: (u64, bool), reuse: Option<Arc<Layout>>, dom: Option<Arc<Vec<u8>>>) -> Rendered {
    let w = w.max(1);
    let h = h.max(1);
    let dom = dom.filter(|d| d.len() == t.nodes.len()).unwrap_or_else(|| Arc::new(t.dominant_kinds()));
    let reuse = reuse.filter(|l| l.root_node == root && l.w == w && l.h == h && l.geo_key == geo_key);
    let (items, surf) = match &reuse {
        Some(l) => (l.items.clone(), l.surf.clone()),
        None => {
            let mut b = Builder { t, items: Vec::with_capacity(1 << 14), surf: Vec::with_capacity(1 << 14), show_free: p.show_free };
            let rr = TmRect { x0: 0.0, y0: 0.0, x1: w as f32, y1: h as f32 };
            b.items.push(Item { r: rr, node: root, first: 0, count: 0, lumped: false, parent: 0 });
            b.surf.push([0.0; 4]);
            if t.node(root).child_count > 0 {
                b.layout_children(0, 0);
            }
            (b.items, b.surf)
        }
    };
    // cleanup tags and search highlights, inherited from parents (items are parent-first)
    let inherited = |c: u32, f: &dyn Fn(u32) -> bool| {
        let mut cur = Some(c);
        while let Some(x) = cur {
            if f(x) {
                return true;
            }
            cur = t.parent(x);
        }
        false
    };
    let mut tag = vec![0u8; items.len()];
    let mut hl = vec![false; items.len()];
    {
        let mut cur = Some(root);
        while let Some(c) = cur {
            if let Some(s) = p.cleanup.get(&c) {
                tag[0] = *s as u8 + 1;
                break;
            }
            cur = t.parent(c);
        }
        if let Some(h) = &p.highlight {
            hl[0] = inherited(root, &|x| h.contains(&x));
        }
    }
    for i in 1..items.len() {
        let it = items[i];
        let pi = it.parent as usize;
        tag[i] = if it.lumped { tag[pi] } else { p.cleanup.get(&it.node).map(|x| *x as u8 + 1).unwrap_or(tag[pi]) };
        hl[i] = hl[pi] || (!it.lumped && p.highlight.as_ref().is_some_and(|h| h.contains(&it.node)));
    }

    let index: FxHashMap<u32, usize> = match &reuse {
        Some(l) => l.index.clone(),
        None => {
            let mut index = FxHashMap::default();
            index.reserve(items.len());
            for (i, it) in items.iter().enumerate() {
                if !it.lumped {
                    index.entry(it.node).or_insert(i);
                }
            }
            index
        }
    };
    // what an aggregate block mostly holds: a folder too small to subdivide,
    // or the remainder of small items next to the ones drawn on their own
    let agg_kind: Vec<Kind> = items
        .par_iter()
        .map(|it| {
            if it.count > 0 {
                return Kind::Other;
            }
            if it.lumped {
                let mut hk = [0u64; 16];
                for &c in t.children(it.node) {
                    let cn = t.node(c);
                    if index.contains_key(&c) || cn.flags & (flags::DELETED | flags::LINK_DUP | flags::FREE | flags::VIRTUAL) != 0 {
                        continue;
                    }
                    hk[dom[c as usize] as usize & 15] += cn.alloc;
                }
                argmax_kind(&hk)
            } else {
                Kind::from_u8(dom[it.node as usize])
            }
        })
        .collect();
    // Leaves to shade.
    let mut pixels = vec![p.pal.treemap_bg; w * h];
    let px = SyncPtr(pixels.as_mut_ptr());
    let light = {
        let (lx, ly, lz) = (-1.0f32, -1.0f32, 10.0f32);
        let n = (lx * lx + ly * ly + lz * lz).sqrt();
        (lx / n, ly / n, lz / n)
    };
    let (ia, is) = (0.20f32, 0.86f32);
    let dim = p.highlight.is_some() || p.kind_filter.is_some();
    let lump_col = if p.dark { Color32::from_rgb(0x5A, 0x5C, 0x63) } else { Color32::from_rgb(0xA8, 0xAA, 0xB2) };
    let neutral = if p.dark { Color32::from_rgb(0x4A, 0x4C, 0x52) } else { Color32::from_rgb(0xB8, 0xBA, 0xC2) };
    (0..items.len()).into_par_iter().with_min_len(256).for_each(|i| {
        let it = items[i];
        if it.count > 0 {
            return;
        }
        let nd = t.node(it.node);
        let is_free = nd.flags & flags::FREE != 0 && !it.lumped;
        let is_slack = nd.flags & flags::SLACK != 0 && !it.lumped;
        let mut base = if it.lumped || nd.is_dir() || nd.child_count > 0 {
            // many small items: the color of what they mostly are, a little muted
            match p.mode {
                ColorMode::Type => mix(lump_col, kind_color(agg_kind[i]), 0.7),
                ColorMode::Age if nd.mtime > 0 => mix(lump_col, age_color(nd.mtime, p.now), 0.7),
                _ => lump_col,
            }
        } else {
            match p.mode {
                ColorMode::Type => {
                    if nd.flags & flags::VIRTUAL != 0 {
                        neutral
                    } else {
                        kind_color(t.kind(it.node))
                    }
                }
                ColorMode::Age => age_color(nd.mtime, p.now),
                ColorMode::Cleanup => match safety_from_tag(tag[i]) {
                    Some(s) => p.pal.safety(s),
                    None => neutral,
                },
            }
        };
        if p.mode == ColorMode::Cleanup && safety_from_tag(tag[i]).is_some() && (it.lumped || nd.is_dir()) {
            base = p.pal.safety(safety_from_tag(tag[i]).unwrap());
        }
        if is_slack && p.mode != ColorMode::Cleanup {
            base = if p.dark { Color32::from_rgb(0x8A, 0x92, 0xA6) } else { Color32::from_rgb(0x9C, 0xA4, 0xB8) };
        }
        let mut matched = true;
        if let Some(k) = p.kind_filter {
            matched = if it.lumped || nd.is_dir() || nd.child_count > 0 { agg_kind[i] == k } else { t.kind(it.node) == k };
        }
        if p.highlight.is_some() {
            matched = matched && hl[i];
        }
        let faded = dim && !matched;
        let x0 = it.r.x0.round().max(0.0) as usize;
        let x1 = (it.r.x1.round() as usize).min(w);
        let y0 = it.r.y0.round().max(0.0) as usize;
        let y1 = (it.r.y1.round() as usize).min(h);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let s = surf[i];
        let [br, bg, bb, _] = base.to_array();
        let (br, bg, bb) = (br as f32, bg as f32, bb as f32);
        let bgc = p.pal.treemap_bg;
        for y in y0..y1 {
            let fy = y as f32 + 0.5;
            let ny = -(2.0 * s[3] * fy + s[2]);
            let row = unsafe { px.get().add(y * w) };
            for x in x0..x1 {
                if is_free {
                    // subtle diagonal hatch for free space
                    let on = ((x + y) / 6) % 2 == 0;
                    unsafe { *row.add(x) = if on { mix(bgc, base, 0.10) } else { bgc } };
                    continue;
                }
                let fx = x as f32 + 0.5;
                let nx = -(2.0 * s[1] * fx + s[0]);
                let cosa = (nx * light.0 + ny * light.1 + light.2) / (nx * nx + ny * ny + 1.0).sqrt();
                let mut v = ia + is * cosa.max(0.0);
                if is_slack && ((x + y) / 4) % 2 == 0 {
                    v *= 0.82;
                }
                let mut c = Color32::from_rgb((br * v).min(255.0) as u8, (bg * v).min(255.0) as u8, (bb * v).min(255.0) as u8);
                if faded {
                    // fade toward the background, not toward black
                    c = mix(bgc, c, 0.22);
                }
                unsafe { *row.add(x) = c };
            }
        }
    });
    let image = ColorImage::new([w, h], pixels);
    let kinds = match reuse {
        Some(l) => l.kinds.clone(),
        None => {
            let mut area: FxHashMap<Kind, f32> = FxHashMap::default();
            let mut total = 0.0f32;
            for (i, it) in items.iter().enumerate() {
                if it.count > 0 {
                    continue;
                }
                let nd = t.node(it.node);
                if !it.lumped && nd.flags & flags::VIRTUAL != 0 {
                    continue;
                }
                let k = if it.lumped || nd.is_dir() || nd.child_count > 0 { agg_kind[i] } else { t.kind(it.node) };
                let a = it.r.w() * it.r.h();
                *area.entry(k).or_default() += a;
                total += a;
            }
            let mut kinds: Vec<(Kind, f32)> = area.into_iter().map(|(k, a)| (k, a / total.max(1.0))).collect();
            kinds.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            kinds
        }
    };
    Rendered { image, layout: Layout { items, w, h, root_node: root, surf, index, kinds, geo_key }, dom }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squarify_covers_area() {
        let entries: Vec<(u32, f64, bool)> = [6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0].iter().enumerate().map(|(i, &a)| (i as u32, a * 100.0, false)).collect();
        let mut out = Vec::new();
        squarify(&entries, TmRect { x0: 0.0, y0: 0.0, x1: 60.0, y1: 40.0 }, &mut out);
        let area: f32 = out.iter().map(|(_, r, _)| r.w() * r.h()).sum();
        assert!((area - 2400.0).abs() < 1.0, "{area}");
        for (_, r, _) in &out {
            assert!(r.w() > 0.0 && r.h() > 0.0);
        }
    }
}
