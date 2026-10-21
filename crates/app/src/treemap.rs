//! Treemap picture: the geometry and colour classes of
//! `strata_core::treemap`, painted into one texture on worker threads.
//! Folders are flat boxes with a header strip, files flat rounded tiles,
//! small items a dotted "+N more" tile.

use crate::theme::{kind_color, lens_fill, mix, MapPal, Pal};
use egui::{Color32, ColorImage};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use std::ops::Deref;
use std::sync::Arc;
use strata_core::insights::Safety;
use strata_core::kind::Kind;
use strata_core::tree::{flags, Tree, AGE_UNKNOWN};
use strata_core::treemap::{self as core_tm, Lens, Style};
pub use strata_core::treemap::{Geo, Shade, Tile, TmRect, NO_CLASS};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, Default)]
pub enum ColorMode {
    #[default]
    Type,
    Age,
    Cleanup,
}

/// Names of the age buckets (`tree::age_bucket`).
pub const AGE_LABELS: [&str; 7] = ["Past week", "Past month", "Past 3 months", "Past year", "1–2 years", "Older", "Unknown"];

/// What the geometry depends on: (tree generation, show free space, levels, ppp bits).
pub type GeoKey = (u64, bool, u8, u32);
/// What the colour classes depend on: (colouring, analysis, exclusions hash, day in the Age colouring).
pub type ShadeKey = (ColorMode, u64, u64, u32);

#[derive(Clone)]
pub struct Params {
    pub mode: ColorMode,
    pub now: u32,
    /// Node -> safety for the Cleanup colouring (insight items).
    pub cleanup: Arc<FxHashMap<u32, Safety>>,
    /// Folders excluded from insights, resolved to nodes.
    pub excluded: Arc<FxHashSet<u32>>,
    /// If set, only tiles under or holding these nodes are drawn at full brightness.
    pub highlight: Option<Arc<FxHashSet<u32>>>,
    /// Only tiles holding files of this type at full brightness.
    pub kind_filter: Option<Kind>,
    /// Only this class of the colouring at full brightness.
    pub iso: Option<u8>,
    pub show_free: bool,
    /// How many folder levels deep the map goes (0: all; see `Style::levels`).
    pub levels: u8,
    /// Physical pixels per point.
    pub ppp: f32,
    pub pal: Pal,
}

pub struct Layout {
    pub geo: Arc<Geo>,
    pub shade: Arc<Shade>,
    pub geo_key: GeoKey,
    pub shade_key: ShadeKey,
    /// Per item, its fill before dimming (label ink is picked against it).
    pub fill: Vec<Color32>,
    /// Per item, drawn dimmed.
    pub dim: Vec<bool>,
    /// Per item, where it has colours other than `fill` (pixels): a label
    /// crossing them gets a backing.
    pub patches: FxHashMap<u32, Vec<TmRect>>,
}

impl Deref for Layout {
    type Target = Geo;
    fn deref(&self) -> &Geo {
        &self.geo
    }
}

pub struct Rendered {
    pub image: ColorImage,
    pub layout: Layout,
    /// Dominant file type per node (see Tree::dominant_kinds), kept for the next render.
    pub dom: Arc<Vec<u8>>,
    /// Dominant age bucket per node and the day it was computed for (Age colouring).
    pub dom_age: Option<(u32, Arc<Vec<u8>>)>,
    /// File types below each node (see Tree::kinds_below), once a type filter needed them.
    pub kinds: Option<Arc<Vec<u16>>>,
    /// Bytes per file type of the location (see `type_totals`), in the Type colouring.
    pub totals: Option<Arc<Vec<(u8, u64)>>>,
}

/// Bytes per file type (`Kind as u8`) of the files below `root`, largest
/// first: exact, counted as the Types tab counts them, so the Type legend
/// says what that tab says. O(files below), so worked out once per place.
pub fn type_totals(t: &Tree, root: u32) -> Vec<(u8, u64)> {
    let mut h = [0u64; 16];
    t.for_each_in(root, |id, nd| {
        if crate::view_side::counts_as_file(nd) {
            let k = if nd.flags & flags::SLACK != 0 { Kind::DiskImage } else { t.kind(id) };
            h[k as usize & 15] += nd.alloc;
        }
    });
    let mut v: Vec<(u8, u64)> = h.iter().enumerate().filter(|e| *e.1 > 0).map(|(k, &b)| (k as u8, b)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    v
}

/// Lays out, classifies and paints the treemap of `root` at `w`×`h` physical
/// pixels. A previous picture's geometry is reused when only colours,
/// filters or the search change, and its classes too when the colouring is
/// the same. `totals`: `type_totals` of `root` from an earlier picture.
#[allow(clippy::too_many_arguments)]
pub fn render(
    t: &Tree,
    root: u32,
    w: usize,
    h: usize,
    p: &Params,
    geo_key: GeoKey,
    shade_key: ShadeKey,
    reuse: Option<Arc<Layout>>,
    dom: Option<Arc<Vec<u8>>>,
    dom_age: Option<Arc<Vec<u8>>>,
    kinds: Option<Arc<Vec<u16>>>,
    totals: Option<Arc<Vec<(u8, u64)>>>,
) -> Rendered {
    let w = w.max(1);
    let h = h.max(1);
    let n = t.nodes.len();
    let dom = dom.filter(|d| d.len() == n).unwrap_or_else(|| Arc::new(t.dominant_kinds()));
    let day = p.now / 1440;
    let dom_age = match p.mode {
        ColorMode::Age => Some(dom_age.filter(|d| d.len() == n).unwrap_or_else(|| Arc::new(t.dominant_ages(p.now)))),
        _ => None,
    };
    let reuse = reuse.filter(|l| l.root_node == root && l.w == w && l.h == h && l.geo_key == geo_key);
    let geo = match &reuse {
        Some(l) => l.geo.clone(),
        None => Arc::new(core_tm::layout(t, root, w, h, &Style { levels: p.levels, ppp: p.ppp, show_free: p.show_free })),
    };
    // the Type legend: exact bytes per type, as the Types tab has them
    let totals = (p.mode == ColorMode::Type).then(|| totals.unwrap_or_else(|| Arc::new(type_totals(t, root))));
    // classes are per item: only with the same geometry
    let shade = match reuse.filter(|l| l.shade_key == shade_key) {
        Some(l) => l.shade.clone(),
        None => {
            let lens = match p.mode {
                ColorMode::Type => Lens::Type { dom: &dom },
                ColorMode::Age => Lens::Age { dom: &dom, dom_age: dom_age.as_deref().map_or(&[][..], |v| &v[..]) },
                ColorMode::Cleanup => Lens::Cleanup { dom: &dom, flagged: &p.cleanup, excluded: &p.excluded },
            };
            let mut sh = core_tm::shade(t, &geo, &lens);
            if let Some(tt) = &totals {
                sh.legend = tt.to_vec();
            }
            Arc::new(sh)
        }
    };
    let lit = p.highlight.as_ref().map(|hits| core_tm::lit(t, &geo, hits));
    // a type filter lights what holds the type, not only what is mostly it;
    // so does a type shown alone from the legend, as its pin would
    let lit_kind = p.kind_filter.map(|k| k as u8).or(p.iso.filter(|_| p.mode == ColorMode::Type));
    let kinds = match lit_kind {
        Some(_) => Some(kinds.filter(|k| k.len() == n).unwrap_or_else(|| Arc::new(t.kinds_below()))),
        None => kinds,
    };
    let klit = lit_kind.zip(kinds.as_ref()).map(|(k, below)| (k, core_tm::kind_lit(t, &geo, below, k)));
    let klit = klit.as_ref().map(|(k, l)| (*k, l.as_slice()));
    let (image, (fill, dim, patches)) = raster(t, &geo, &shade, lit.as_deref(), klit, p);
    Rendered { image, layout: Layout { geo, shade, geo_key, shade_key, fill, dim, patches }, dom, dom_age: dom_age.map(|d| (day, d)), kinds, totals }
}

/// What a click on the map picks among the nodes under the pointer
/// (`chain`, from the location's child down): the first click the top one,
/// each further click one level deeper; a double-click the deepest.
pub fn click_pick(chain: &[u32], sel: Option<u32>, double: bool) -> Option<u32> {
    let last = *chain.last()?;
    if double {
        return Some(last);
    }
    Some(match sel.and_then(|s| chain.iter().position(|&n| n == s)) {
        Some(k) => chain[(k + 1).min(chain.len() - 1)],
        None => chain[0],
    })
}

// ----------------------------------------------------------------------
// Raster

/// Rows per band painted by one worker.
const BAND: usize = 32;

/// How a rounded rect is filled; colours with an alpha per pixel.
#[derive(Clone, Debug)]
pub(crate) enum Fill<'a> {
    Flat(Color32),
    /// Horizontal bands: (first row, end row, colour, alpha).
    Bands(Vec<(i32, i32, Color32, f32)>),
    /// Dots of `ink` at alpha `a` on a `p`×`p` grid (`mask` per pixel), over what is there.
    Dots {
        ink: Color32,
        a: f32,
        mask: &'a [f32],
        p: i32,
    },
    /// Diagonal stripes, `period` pixels along x + y, half `a` and half `b`.
    Stripes {
        a: Color32,
        b: Color32,
        period: f32,
    },
    /// Stripes under a dashed `line` (the edge of unaccounted space).
    Dashed {
        line: Color32,
        dash: i32,
        a: Color32,
        b: Color32,
        period: f32,
    },
    /// Every other diagonal band in `band` (slack inside a virtual disk).
    Slack {
        base: Color32,
        band: Color32,
        period: i32,
    },
}

impl Fill<'_> {
    /// The colour of a whole row, when it does not change along it.
    #[inline]
    fn row(&self, y: i32) -> Option<(Color32, f32)> {
        match self {
            Fill::Flat(c) => Some((*c, 1.0)),
            Fill::Bands(v) => Some(v.iter().find(|b| y >= b.0 && y < b.1).map_or((Color32::TRANSPARENT, 0.0), |b| (b.2, b.3))),
            _ => None,
        }
    }

    #[inline]
    fn at(&self, x: i32, y: i32) -> (Color32, f32) {
        let stripe = |a: Color32, b: Color32, period: f32| if ((x + y) as f32 / period).rem_euclid(1.0) < 0.5 { a } else { b };
        match self {
            Fill::Flat(_) | Fill::Bands(_) => self.row(y).unwrap_or((Color32::TRANSPARENT, 0.0)),
            Fill::Dots { ink, a, mask, p } => (*ink, a * mask[(y.rem_euclid(*p) * p + x.rem_euclid(*p)) as usize]),
            Fill::Stripes { a, b, period } => (stripe(*a, *b, *period), 1.0),
            Fill::Dashed { line, dash, a, b, period } => ((if ((x + y) / dash) % 2 == 0 { *line } else { stripe(*a, *b, *period) }), 1.0),
            Fill::Slack { base, band, period } => ((if ((x + y) / period) % 2 == 0 { *band } else { *base }), 1.0),
        }
    }
}

/// `d` moved toward `s` by `t` (opaque colours, sRGB bytes like `theme::mix`).
#[inline]
fn blend(d: Color32, s: Color32, t: f32) -> Color32 {
    let [dr, dg, db, _] = d.to_array();
    let [sr, sg, sb, _] = s.to_array();
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t + 0.5) as u8;
    Color32::from_rgb(l(dr, sr), l(dg, sg), l(db, sb))
}

#[inline]
fn put(row: &mut [Color32], x: i32, c: Color32, t: f32) {
    let p = &mut row[x as usize];
    if t >= 0.999 {
        *p = c;
    } else if t > 0.002 {
        *p = blend(*p, c, t);
    }
}

/// Paints the rounded rect `r` (x0, y0, x1, y1 on whole pixels, corner
/// radius `rad` in pixels) at `alpha` into `band`: rows `y_off..` of an image
/// `stride` pixels wide. Straight runs are filled as spans; only the corner
/// squares are anti-aliased (rounded-box distance) against what is below.
pub(crate) fn fill_rrect(band: &mut [Color32], y_off: i32, stride: usize, r: [i32; 4], rad: f32, fill: &Fill, alpha: f32) {
    let rows = (band.len() / stride.max(1)) as i32;
    let [x0, y0, x1, y1] = r;
    let (cx0, cx1) = (x0.max(0), x1.min(stride as i32));
    let (cy0, cy1) = (y0.max(y_off), y1.min(y_off + rows));
    if cx1 <= cx0 || cy1 <= cy0 || alpha <= 0.0 {
        return;
    }
    let rad = rad.min((x1 - x0).min(y1 - y0) as f32 / 2.0).max(0.0);
    let rc = rad.ceil() as i32;
    let (fx0, fy0, fx1, fy1) = (x0 as f32 + rad, y0 as f32 + rad, x1 as f32 - rad, y1 as f32 - rad);
    for y in cy0..cy1 {
        let row = &mut band[(y - y_off) as usize * stride..][..stride];
        let py = y as f32 + 0.5;
        let dy = if py < fy0 {
            fy0 - py
        } else if py > fy1 {
            py - fy1
        } else {
            0.0
        };
        let (s0, s1) = if dy > 0.0 { ((x0 + rc).clamp(cx0, cx1), (x1 - rc).clamp(cx0, cx1)) } else { (cx0, cx1) };
        let s1 = s1.max(s0);
        for x in (cx0..s0).chain(s1..cx1) {
            let px = x as f32 + 0.5;
            let dx = if px < fx0 {
                fx0 - px
            } else if px > fx1 {
                px - fx1
            } else {
                0.0
            };
            let cov = if dx > 0.0 { (0.5 - ((dx * dx + dy * dy).sqrt() - rad)).clamp(0.0, 1.0) } else { 1.0 };
            let (c, a) = fill.at(x, y);
            put(row, x, c, cov * a * alpha);
        }
        if s1 <= s0 {
            continue;
        }
        match fill.row(y) {
            Some((c, a)) if a * alpha >= 0.999 => row[s0 as usize..s1 as usize].fill(c),
            Some((c, a)) => {
                let t = a * alpha;
                if t > 0.002 {
                    for p in &mut row[s0 as usize..s1 as usize] {
                        *p = blend(*p, c, t);
                    }
                }
            }
            None => {
                for x in s0..s1 {
                    let (c, a) = fill.at(x, y);
                    put(row, x, c, a * alpha);
                }
            }
        }
    }
}

/// Anti-aliased dot of radius `r` in the middle of a `p`×`p` cell.
fn dot_mask(p: i32, r: f32) -> Vec<f32> {
    let c = p as f32 / 2.0;
    (0..p * p)
        .map(|i| {
            let (x, y) = ((i % p) as f32 + 0.5, (i / p) as f32 + 0.5);
            (r + 0.5 - ((x - c).powi(2) + (y - c).powi(2)).sqrt()).clamp(0.0, 1.0)
        })
        .collect()
}

/// Rows of the bands a tile spanning `y0..y1` is split into, stacked bottom
/// up in the order of `mix` (class, bytes), heights by bytes, edges on whole
/// pixels; a band under 2 px goes to the next one up (the top one down).
/// The tile's label sits in the top band.
pub(crate) fn band_rows(y0: i32, y1: i32, mix: &[(u8, u64)]) -> Vec<(i32, i32, u8)> {
    let total: u64 = mix.iter().map(|m| m.1).sum();
    let mut out: Vec<(i32, i32, u8)> = Vec::new();
    if total == 0 || y1 <= y0 {
        return out;
    }
    let h = (y1 - y0) as f64;
    let (mut cum, mut below) = (0u64, y1);
    for (k, &(c, b)) in mix.iter().enumerate() {
        cum += b;
        let last = k + 1 == mix.len();
        let edge = if last { y0 } else { y1 - (h * cum as f64 / total as f64).round() as i32 };
        if below - edge < 2 {
            if last {
                if let Some(top) = out.last_mut() {
                    top.0 = y0;
                    continue;
                }
            } else {
                continue;
            }
        }
        out.push((edge, below, c));
        below = edge;
    }
    out
}

/// FNV-1a of a name, as a stable tint offset in -1..=1.
fn jitter(name: &str) -> f32 {
    let mut h: u32 = 0x811C_9DC5;
    for b in name.bytes() {
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
    }
    (h % 2001) as f32 / 1000.0 - 1.0
}

/// Classes drawn without much variation (they would look like noise).
fn neutral(mode: ColorMode, c: u8) -> bool {
    c == NO_CLASS
        || match mode {
            ColorMode::Type => matches!(Kind::from_u8(c), Kind::Other | Kind::System | Kind::Log),
            ColorMode::Age => c == AGE_UNKNOWN,
            ColorMode::Cleanup => true,
        }
}

/// A tile's fill from its class colour `base` in colouring `mode`: folder
/// tiles and "+N more" a step from it, files by a stable tint `j` (-1..=1)
/// around it. In the Cleanup colouring a "+N more" keeps more of its colour,
/// so Excluded stays apart from Not flagged there too.
fn tile_look(tile: Tile, base: Color32, mp: &MapPal, j: f32, mode: ColorMode) -> Color32 {
    let (white, black, dark) = (Color32::WHITE, Color32::BLACK, mp.dark);
    let cleanup = mode == ColorMode::Cleanup;
    match tile {
        Tile::Folder if dark => mix(base, black, 0.12),
        Tile::Folder => mix(base, white, 0.30),
        Tile::File if dark => mix(base, black, 0.08 - 0.07 * j),
        Tile::File if j >= 0.0 => mix(base, white, 0.22 * j),
        Tile::File => mix(base, black, -0.05 * j),
        _ if dark => mix(base, mp.well, if cleanup { 0.45 } else { 0.70 }),
        _ => mix(base, white, if cleanup { 0.3 } else { 0.5 }),
    }
}

/// The 1 px edge of a folder tile (or a spot like one) filled `f`.
fn tile_edge(f: Color32, mp: &MapPal) -> Color32 {
    if mp.dark {
        mix(f, Color32::WHITE, 0.14)
    } else {
        mix(f, mp.ink, 0.10)
    }
}

/// How strongly a tile that only holds some of an isolated type shows:
/// between lit and dimmed, so the bright tiles are the type's own.
const HOLDS_ALPHA: f32 = 0.55;

fn px(r: &TmRect) -> [i32; 4] {
    [r.x0.round() as i32, r.y0.round() as i32, r.x1.round() as i32, r.y1.round() as i32]
}

fn inset(r: [i32; 4], d: i32) -> [i32; 4] {
    [r[0] + d, r[1] + d, r[2] - d, r[3] - d]
}

struct Op<'a> {
    r: [i32; 4],
    rad: f32,
    fill: Fill<'a>,
    alpha: f32,
}

/// What `raster` gives the labels: per item its fill before dimming,
/// whether it is dimmed, and where it has other colours.
type Looks = (Vec<Color32>, Vec<bool>, FxHashMap<u32, Vec<TmRect>>);

/// How far a dimmed tile goes toward its colour from what is under it.
pub(crate) fn dim_alpha(dark: bool) -> f32 {
    if dark {
        0.16
    } else {
        0.22
    }
}

/// Paints every item, parents first (`klit`: a type and the tiles it lights).
fn raster(t: &Tree, g: &Geo, sh: &Shade, lit: Option<&[bool]>, klit: Option<(u8, &[bool])>, p: &Params) -> (ColorImage, Looks) {
    let (w, h) = (g.w, g.h);
    let mp = MapPal::new(&p.pal);
    let dark = p.pal.dark;
    let ppp = g.style.ppp;
    let mode = p.mode;
    let n = g.items.len();
    let mut fill = vec![mp.well; n];
    let mut dim = vec![false; n];
    let mut patches: FxHashMap<u32, Vec<TmRect>> = FxHashMap::default();
    let dot_p = ((5.0 * ppp).round() as i32).max(3);
    let mask = dot_mask(dot_p, 0.9 * ppp);
    let dim_a = dim_alpha(dark);
    // in the Type colouring a type shown alone lights what holds it (`klit`)
    let iso = p.iso.filter(|_| mode != ColorMode::Type);
    let stripe = 12.0 * ppp * std::f32::consts::SQRT_2;
    let (white, black) = (Color32::WHITE, Color32::BLACK);
    let mut ops: Vec<Op> = Vec::with_capacity(n * 2);
    for (i, it) in g.items.iter().enumerate() {
        let r = px(&it.r);
        let rad = it.rad;
        let pi = it.parent as usize;
        match it.tile {
            Tile::Root => ops.push(Op { r, rad, fill: Fill::Flat(mp.well), alpha: 1.0 }),
            Tile::Panel => {
                let c = if it.depth <= 1 {
                    mp.panel
                } else if dark {
                    mix(fill[pi], white, 0.035)
                } else {
                    mix(fill[pi], mp.ink, 0.045)
                };
                fill[i] = c;
                if it.depth <= 1 {
                    ops.push(Op { r, rad, fill: Fill::Flat(mp.line), alpha: 1.0 });
                    ops.push(Op { r: inset(r, 1), rad: (rad - 1.0).max(0.0), fill: Fill::Flat(c), alpha: 1.0 });
                } else {
                    ops.push(Op { r, rad, fill: Fill::Flat(c), alpha: 1.0 });
                }
            }
            Tile::Space => {
                let unacc = t.node(it.node).flags & flags::UNACCOUNTED != 0;
                let off = p.kind_filter.is_some() || p.iso.is_some() || lit.is_some_and(|l| !l[i]);
                let alpha = if off { dim_a } else { 1.0 };
                fill[i] = mp.hatch[0];
                dim[i] = off;
                let (a, b) = (mp.hatch[0], mp.hatch[1]);
                if unacc && !off {
                    ops.push(Op { r, rad, fill: Fill::Dashed { line: mp.hatch_line, dash: ((4.0 * ppp).round() as i32).max(2), a, b, period: stripe }, alpha });
                    ops.push(Op { r: inset(r, 1), rad: (rad - 1.0).max(0.0), fill: Fill::Stripes { a, b, period: stripe }, alpha });
                } else {
                    ops.push(Op { r, rad, fill: Fill::Stripes { a, b, period: stripe }, alpha });
                }
            }
            Tile::File | Tile::Folder | Tile::Rest => {
                let cls = sh.class.get(i).copied().unwrap_or(NO_CLASS);
                let off = klit.is_some_and(|(_, l)| !l[i]) || lit.is_some_and(|l| !l[i]);
                let iso_off = |c: u8| iso.is_some_and(|x| x != c);
                // lit for holding some of a type it is not mostly: half strength, an edge in that type's colour
                let holds = klit.map(|(k, _)| k).filter(|&k| !off && Some(&k) != sh.kind.get(i) && matches!(it.tile, Tile::Folder | Tile::Rest));
                let look = |base: Color32| tile_look(it.tile, base, &mp, 0.0, mode);
                // mixing classes ("+N more", or folder tiles whose parts would hide one): bands,
                // the largest on top under the label
                let bands = sh.bands.get(&(i as u32)).filter(|_| matches!(it.tile, Tile::Folder | Tile::Rest)).map(|b| {
                    let mut m = b.clone();
                    m.sort_by_key(|e| e.1);
                    m
                });
                let top = bands.as_ref().and_then(|m| m.last()).map_or(cls, |e| e.0);
                let c = if it.tile == Tile::File {
                    let j = if mode == ColorMode::Cleanup { 0.0 } else { jitter(t.name(it.node)) * if neutral(mode, cls) { 0.5 } else { 1.0 } };
                    tile_look(Tile::File, lens_fill(mode, cls, dark), &mp, j, mode)
                } else {
                    look(lens_fill(mode, top, dark))
                };
                fill[i] = c;
                dim[i] = off || iso_off(top);
                // a folder tile's edge (wider in a holding type's colour), the body inside it
                let small = r[2] - r[0] < 4 || r[3] - r[1] < 4;
                let e = match holds {
                    Some(_) if !small => ((2.0 * ppp).round() as i32).max(1),
                    None if it.tile == Tile::Folder && !small && !dim[i] => 1,
                    _ => 0,
                };
                let br = inset(r, e);
                let brad = (rad - e as f32).max(0.0);
                let body = match &bands {
                    Some(m) => {
                        let rows = band_rows(br[1], br[3], m);
                        let a = |c: u8| if off || iso_off(c) { dim_a } else { 1.0 };
                        let below: Vec<TmRect> = rows.iter().rev().skip(1).map(|b| TmRect::new(r[0] as f32, b.0 as f32, r[2] as f32, b.1 as f32)).collect();
                        if !below.is_empty() {
                            patches.insert(i as u32, below);
                        }
                        Fill::Bands(rows.iter().map(|&(y0, y1, c)| (y0, y1, look(lens_fill(mode, c, dark)), a(c))).collect())
                    }
                    None => Fill::Flat(c),
                };
                // bands dim one by one; the rest of the tile as a whole
                let alpha = match (&bands, holds) {
                    (None, _) if dim[i] => dim_a,
                    (_, Some(_)) => HOLDS_ALPHA,
                    _ => 1.0,
                };
                if holds.is_some() {
                    // what shows: the body over what it lies on
                    fill[i] = blend(fill[pi], c, HOLDS_ALPHA);
                }
                match holds {
                    Some(k) if e > 0 => {
                        ops.push(Op { r, rad, fill: Fill::Flat(kind_color(Kind::from_u8(k))), alpha: 1.0 });
                        ops.push(Op { r: br, rad: brad, fill: Fill::Flat(fill[pi]), alpha: 1.0 });
                        ops.push(Op { r: br, rad: brad, fill: body, alpha });
                    }
                    _ if e > 0 => {
                        ops.push(Op { r, rad, fill: Fill::Flat(tile_edge(c, &mp)), alpha: 1.0 });
                        ops.push(Op { r: br, rad: brad, fill: body, alpha });
                    }
                    _ if it.tile == Tile::File && t.node(it.node).flags & flags::SLACK != 0 => {
                        ops.push(Op { r, rad, fill: Fill::Slack { base: c, band: mix(c, black, 0.18), period: ((4.0 * ppp).round() as i32).max(2) }, alpha });
                    }
                    _ => ops.push(Op { r, rad, fill: body, alpha }),
                }
                // a folder tile mixing classes: each where it is inside, drawn as the tiles a
                // box would show there (gaps, rounded, an edge)
                if let Some(parts) = sh.parts.get(&(i as u32)).filter(|_| it.tile == Tile::Folder) {
                    // kept inside the tile's edge and rounded corners
                    let clip = inset(r, ((0.3 * rad).ceil() as i32).max(e + 1));
                    let mut drawn = Vec::with_capacity(parts.len());
                    for (pr, c) in parts {
                        let q = px(pr);
                        let q = [q[0].max(clip[0]), q[1].max(clip[1]), q[2].min(clip[2]), q[3].min(clip[3])];
                        if q[2] - q[0] < 4 || q[3] - q[1] < 4 {
                            continue;
                        }
                        let a = if off || iso_off(*c) { dim_a } else { alpha };
                        let pf = look(lens_fill(mode, *c, dark));
                        let prad = (4.0 * ppp).min((q[2] - q[0]).min(q[3] - q[1]) as f32 / 4.0);
                        ops.push(Op { r: q, rad: prad, fill: Fill::Flat(tile_edge(pf, &mp)), alpha: a });
                        ops.push(Op { r: inset(q, 1), rad: (prad - 1.0).max(0.0), fill: Fill::Flat(pf), alpha: a });
                        drawn.push(TmRect::new(q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32));
                    }
                    if !drawn.is_empty() {
                        patches.insert(i as u32, drawn);
                    }
                }
                if it.tile == Tile::Rest {
                    let ink = if dark { white } else { mp.ink };
                    ops.push(Op { r, rad, fill: Fill::Dots { ink, a: 0.30, mask: &mask, p: dot_p }, alpha: if dim[i] { dim_a } else { 1.0 } });
                }
            }
        }
    }
    // each band of rows paints the ops that reach it, in order
    let nb = h.div_ceil(BAND);
    let mut lists: Vec<Vec<u32>> = vec![Vec::new(); nb];
    for (k, op) in ops.iter().enumerate() {
        let (y0, y1) = (op.r[1].max(0) as usize, op.r[3].clamp(0, h as i32) as usize);
        if y1 <= y0 || op.r[2] <= op.r[0] {
            continue;
        }
        for l in &mut lists[y0 / BAND..=(y1 - 1) / BAND] {
            l.push(k as u32);
        }
    }
    let mut pixels = vec![mp.bg; w * h];
    pixels.par_chunks_mut(w * BAND).zip(lists.par_iter()).enumerate().for_each(|(b, (chunk, list))| {
        for &k in list {
            let op = &ops[k as usize];
            fill_rrect(chunk, (b * BAND) as i32, w, op.r, op.rad, &op.fill, op.alpha);
        }
    });
    (ColorImage::new([w, h], pixels), (fill, dim, patches))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{cleanup_fill, Pal};
    use strata_core::tree::{TreeBuilder, TreeInfo, NONE};
    use strata_core::treemap::class;

    fn img(w: usize, h: usize, c: Color32) -> Vec<Color32> {
        vec![c; w * h]
    }

    #[test]
    fn fill_rrect_covers_and_blends() {
        let (w, h) = (40usize, 30usize);
        let bg = Color32::from_rgb(10, 20, 30);
        let red = Color32::from_rgb(200, 40, 40);
        let r = [5, 4, 35, 26];
        let mut px = img(w, h, bg);
        fill_rrect(&mut px, 0, w, r, 6.0, &Fill::Flat(red), 1.0);
        let at = |px: &[Color32], x: i32, y: i32| px[y as usize * w + x as usize];
        // the interior and the middle of every edge are fully covered
        for (x, y) in [(20, 15), (5, 15), (34, 15), (20, 4), (20, 25)] {
            assert_eq!(at(&px, x, y), red, "({x},{y})");
        }
        // corners are cut, the same way on all four
        assert_eq!(at(&px, 5, 4), bg);
        for (x, y) in [(34, 4), (5, 25), (34, 25)] {
            assert_eq!(at(&px, x, y), at(&px, 5, 4));
        }
        let edge = at(&px, 6, 6);
        assert_eq!(at(&px, 33, 6), edge);
        assert_eq!(at(&px, 6, 23), edge);
        // nothing outside the rect
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                if x < r[0] || x >= r[2] || y < r[1] || y >= r[3] {
                    assert_eq!(at(&px, x, y), bg, "({x},{y})");
                }
            }
        }
        // half alpha blends halfway, also when painted in two bands
        let mut a = img(w, h, bg);
        let (top, bottom) = a.split_at_mut(w * 12);
        fill_rrect(top, 0, w, r, 6.0, &Fill::Flat(red), 0.5);
        fill_rrect(bottom, 12, w, r, 6.0, &Fill::Flat(red), 0.5);
        let half = at(&a, 20, 15);
        assert_eq!(half, blend(bg, red, 0.5));
        assert_eq!(at(&a, 20, 11), half);
        // patterned tiles (dots, stripes) stay inside their rect too
        let mask = dot_mask(5, 0.9);
        for f in [
            Fill::Dots { ink: red, a: 0.3, mask: &mask, p: 5 },
            Fill::Stripes { a: red, b: Color32::WHITE, period: 17.0 },
            Fill::Dashed { line: red, dash: 4, a: Color32::WHITE, b: red, period: 17.0 },
        ] {
            let mut px = img(w, h, bg);
            fill_rrect(&mut px, 0, w, [10, 10, 20, 18], 2.0, &f, 1.0);
            for y in 0..h as i32 {
                for x in 0..w as i32 {
                    if !(10..20).contains(&x) || !(10..18).contains(&y) {
                        assert_eq!(at(&px, x, y), bg, "{f:?} ({x},{y})");
                    }
                }
            }
            assert!(px.iter().any(|&c| c != bg), "{f:?}");
        }
        // clipped at the image edges
        let mut px = img(w, h, bg);
        fill_rrect(&mut px, 0, w, [-10, -10, 100, 100], 0.0, &Fill::Flat(red), 1.0);
        assert!(px.iter().all(|&c| c == red));
    }

    #[test]
    fn bands_stack_bottom_up_by_bytes() {
        // 30 % safe at the bottom, the rest above
        assert_eq!(band_rows(0, 100, &[(class::SAFE, 30), (class::NOT_FLAGGED, 70)]), vec![(70, 100, class::SAFE), (0, 70, class::NOT_FLAGGED)]);
        // a band under 2 px goes to the one above it
        assert_eq!(band_rows(0, 100, &[(class::SAFE, 1), (class::REVIEW, 49), (class::NOT_FLAGGED, 50)]), vec![(50, 100, class::REVIEW), (0, 50, class::NOT_FLAGGED)]);
        // a thin top band goes to the one below
        assert_eq!(band_rows(10, 110, &[(class::SAFE, 99), (class::NOT_FLAGGED, 1)]), vec![(10, 110, class::SAFE)]);
        assert!(band_rows(0, 0, &[(class::SAFE, 1)]).is_empty());
    }

    #[test]
    fn click_pick_goes_one_level_deeper() {
        let chain = [10, 20, 30];
        assert_eq!(click_pick(&chain, None, false), Some(10));
        assert_eq!(click_pick(&chain, Some(99), false), Some(10));
        assert_eq!(click_pick(&chain, Some(10), false), Some(20));
        assert_eq!(click_pick(&chain, Some(20), false), Some(30));
        assert_eq!(click_pick(&chain, Some(30), false), Some(30));
        assert_eq!(click_pick(&chain, None, true), Some(30));
        assert_eq!(click_pick(&chain, Some(10), true), Some(30));
        assert_eq!(click_pick(&[], None, false), None);
    }

    /// Relative luminance and OKLCH chroma of an sRGB colour.
    fn lum_chroma(c: Color32) -> (f64, f64) {
        let lin = |v: u8| {
            let v = v as f64 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        let [r, g, b, _] = c.to_array();
        let (r, g, b) = (lin(r), lin(g), lin(b));
        let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
        let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
        let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
        let a = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s;
        let bb = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s;
        (0.2126 * r + 0.7152 * g + 0.0722 * b, (a * a + bb * bb).sqrt())
    }

    #[test]
    fn excluded_color_is_close_to_not_flagged() {
        for dark in [false, true] {
            let (ex, nf, info) = (cleanup_fill(class::EXCLUDED, dark), cleanup_fill(class::NOT_FLAGGED, dark), cleanup_fill(class::INFO, dark));
            assert!(ex != nf && ex != info && nf != info);
            let ((le, ce), (ln, cn)) = (lum_chroma(ex), lum_chroma(nf));
            assert!((0.03..=0.30).contains(&(le - ln).abs()), "dark {dark}: {le} vs {ln}");
            assert!(ce < 0.04 && cn < 0.04, "dark {dark}: chroma {ce} {cn}");
            // lavender "Good to know" is clearly more colourful
            assert!(lum_chroma(info).1 > ce + 0.03, "dark {dark}");
            // and the two stay apart as every kind of tile
            let mp = MapPal::new(&Pal::new(dark, None));
            for (tile, j) in [(Tile::File, 0.0), (Tile::Folder, 0.0), (Tile::Rest, 0.0)] {
                let (a, b) = (tile_look(tile, ex, &mp, j, ColorMode::Cleanup), tile_look(tile, nf, &mp, j, ColorMode::Cleanup));
                assert!(delta_e(a, b) >= 8.0, "dark {dark} {tile:?}: {}", delta_e(a, b));
            }
        }
    }

    #[test]
    fn map_labels_read_on_every_tile_colour() {
        use crate::theme::{ink_on, lens_fill, MapPal};
        let classes = |mode: ColorMode| -> Vec<u8> {
            match mode {
                ColorMode::Type => Kind::ALL.iter().map(|k| *k as u8).collect(),
                ColorMode::Age => (0..=AGE_UNKNOWN).collect(),
                ColorMode::Cleanup => (0..class::COUNT as u8).collect(),
            }
        };
        for dark in [false, true] {
            let mp = MapPal::new(&Pal::new(dark, None));
            for mode in [ColorMode::Type, ColorMode::Age, ColorMode::Cleanup] {
                for c in classes(mode) {
                    let base = lens_fill(mode, c, dark);
                    let grey = match mode {
                        ColorMode::Type => matches!(Kind::from_u8(c), Kind::Other | Kind::System | Kind::Log),
                        ColorMode::Age => c == AGE_UNKNOWN,
                        ColorMode::Cleanup => c >= class::EXCLUDED,
                    };
                    for (tile, j) in [(Tile::Folder, 0.0), (Tile::Rest, 0.0), (Tile::File, -1.0), (Tile::File, 0.0), (Tile::File, 1.0)] {
                        let f = tile_look(tile, base, &mp, j, mode);
                        let (ink, cr) = ink_on(f, mp.text_dark);
                        // one ink for the colours, white on the dark theme's greys and dots:
                        // names in a row do not flip between black and white
                        let white = dark && (grey || tile == Tile::Rest);
                        assert_eq!(ink == Color32::WHITE, white, "dark {dark} {mode:?} class {c} {tile:?} {j}: {cr}");
                        // (the strong blue of the past week tops out a little under 4.5 in the light
                        // theme, a little over it in the dark one)
                        let week = mode == ColorMode::Age && c == 0;
                        let least = match (dark, white) {
                            (true, false) if week => 4.5,
                            (true, false) => 5.3,
                            (true, true) => 4.5,
                            _ => 4.2,
                        };
                        assert!(cr >= least, "dark {dark} {mode:?} class {c} {tile:?} {j}: {cr}");
                    }
                }
            }
        }
    }

    /// CIE76 distance of two sRGB colours.
    fn delta_e(a: Color32, b: Color32) -> f64 {
        let lab = |c: Color32| {
            let lin = |v: u8| {
                let v = v as f64 / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            let [r, g, b, _] = c.to_array();
            let (r, g, b) = (lin(r), lin(g), lin(b));
            let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047;
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883;
            let f = |t: f64| if t > 0.008856 { t.cbrt() } else { 7.787 * t + 16.0 / 116.0 };
            (116.0 * f(y) - 16.0, 500.0 * (f(x) - f(y)), 200.0 * (f(y) - f(z)))
        };
        let (a, b) = (lab(a), lab(b));
        ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2) + (a.2 - b.2).powi(2)).sqrt()
    }

    #[test]
    fn age_steps_read_apart_in_both_themes() {
        use crate::theme::age_fill;
        for dark in [false, true] {
            let mp = MapPal::new(&Pal::new(dark, None));
            for b in 0..5u8 {
                let (x, y) = (age_fill(b, dark), age_fill(b + 1, dark));
                assert!(delta_e(x, y) >= 10.0, "dark {dark}: {b} vs {}: {}", b + 1, delta_e(x, y));
                let (fx, fy) = (tile_look(Tile::Folder, x, &mp, 0.0, ColorMode::Age), tile_look(Tile::Folder, y, &mp, 0.0, ColorMode::Age));
                assert!(delta_e(fx, fy) >= 9.0, "dark {dark} folder tiles {b}: {}", delta_e(fx, fy));
            }
            // up to a year each step is lighter
            assert!((0..3u8).all(|b| crate::theme::luminance(age_fill(b + 1, dark)) > crate::theme::luminance(age_fill(b, dark)) * 1.15), "dark {dark}");
        }
    }

    #[test]
    fn neutral_types_stay_apart() {
        use crate::theme::kind_fill;
        for dark in [false, true] {
            let mp = MapPal::new(&Pal::new(dark, None));
            let (o, s, l) = (kind_fill(Kind::Other, dark), kind_fill(Kind::System, dark), kind_fill(Kind::Log, dark));
            // Other and System files share a legend; in the dark theme Logs
            // sit close to both (in the light one they are bluer)
            let pairs = if dark { vec![(o, s), (s, l), (o, l)] } else { vec![(o, s)] };
            for (a, b) in pairs {
                assert!(delta_e(a, b) >= 10.0, "dark {dark}: {a:?} {b:?} {}", delta_e(a, b));
                let (fa, fb) = (tile_look(Tile::Folder, a, &mp, 0.0, ColorMode::Type), tile_look(Tile::Folder, b, &mp, 0.0, ColorMode::Type));
                assert!(delta_e(fa, fb) >= 10.0, "dark {dark} folder tiles: {}", delta_e(fa, fb));
            }
        }
    }

    #[test]
    fn a_type_filter_lights_folders_holding_the_type() {
        let (t, _) = strata_core::demo::build(42);
        let p = Params {
            mode: ColorMode::Type,
            now: strata_core::demo::NOW,
            cleanup: Arc::new(FxHashMap::default()),
            excluded: Arc::new(FxHashSet::default()),
            highlight: None,
            kind_filter: Some(Kind::Video),
            iso: None,
            show_free: false,
            levels: 3,
            ppp: 1.0,
            pal: Pal::new(true, None),
        };
        let r = render(&t, t.root, 1100, 420, &p, (1, false, 3, 0), (ColorMode::Type, 0, 0, 0), None, None, None, None, None);
        let below = r.kinds.as_ref().expect("kept for the next picture");
        let l = &r.layout;
        let mut lit_other = 0;
        for (i, it) in l.items.iter().enumerate() {
            if !matches!(it.tile, Tile::Folder | Tile::File) {
                continue;
            }
            let holds = below[it.node as usize] & (1 << Kind::Video as u8) != 0;
            assert_eq!(l.dim[i], !holds, "{}", t.path(it.node));
            if holds && l.shade.kind[i] != Kind::Video as u8 {
                lit_other += 1;
            }
        }
        // folders mostly of another type light up for the videos in them
        assert!(lit_other > 0);
        // hovering the type's chip shows what its click pins
        let hover = Params { kind_filter: None, iso: Some(Kind::Video as u8), ..p.clone() };
        let h = render(&t, t.root, 1100, 420, &hover, (1, false, 3, 0), (ColorMode::Type, 0, 0, 0), None, None, None, None, None);
        assert_eq!(h.layout.dim, r.layout.dim);
        assert!(h.image.pixels == r.image.pixels);
    }

    #[test]
    fn render_paints_every_colouring() {
        let (t, _) = strata_core::demo::build(42);
        let (w, h) = (900usize, 520usize);
        for dark in [false, true] {
            for mode in [ColorMode::Type, ColorMode::Age, ColorMode::Cleanup] {
                for levels in [1u8, 3, 0] {
                    let p = Params {
                        mode,
                        now: strata_core::demo::NOW,
                        cleanup: Arc::new(FxHashMap::default()),
                        excluded: Arc::new([t.resolve("C:\\Users").unwrap()].into_iter().collect()),
                        highlight: None,
                        kind_filter: None,
                        iso: None,
                        show_free: false,
                        levels,
                        ppp: 1.0,
                        pal: Pal::new(dark, None),
                    };
                    let r = render(&t, t.root, w, h, &p, (1, false, levels, 0), (mode, 0, 1, 0), None, None, None, None, None);
                    assert_eq!(r.image.size, [w, h]);
                    assert_eq!(r.layout.fill.len(), r.layout.items.len());
                    assert_eq!(r.layout.dim.len(), r.layout.items.len());
                    assert!(r.layout.items.len() > 10);
                    // the corner outside the rounded well is the page background
                    assert_eq!(r.image.pixels[0], p.pal.bg);
                    assert_eq!(r.dom_age.is_some(), mode == ColorMode::Age);
                    if mode == ColorMode::Cleanup {
                        assert!(r.layout.shade.legend.iter().any(|l| l.0 == class::EXCLUDED));
                    }
                    // the Type legend has the Types tab's exact bytes
                    if mode == ColorMode::Type {
                        assert_eq!(r.layout.shade.legend, type_totals(&t, t.root));
                        assert!(r.totals.is_some());
                    }
                    // same geometry: reused, classes too when the colouring is the same
                    let prev = Arc::new(r.layout);
                    let again = render(
                        &t,
                        t.root,
                        w,
                        h,
                        &Params { kind_filter: Some(Kind::Binary), ..p.clone() },
                        prev.geo_key,
                        prev.shade_key,
                        Some(prev.clone()),
                        Some(r.dom),
                        None,
                        None,
                        None,
                    );
                    assert!(Arc::ptr_eq(&again.layout.geo, &prev.geo) && Arc::ptr_eq(&again.layout.shade, &prev.shade));
                    assert!(again.layout.dim.iter().any(|&d| d));
                }
            }
        }
    }

    #[test]
    fn small_folder_tiles_paint_every_cleanup_class() {
        // folders of about 30x20 px, 30 % of each in a safe-to-clean subfolder
        const MB: u64 = 1 << 20;
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let mut caches = Vec::new();
        for i in 0..40 {
            let d = b.push(root, &format!("d{i}"), flags::DIR, 0, 0, 0);
            let cache = b.push(d, "cache", flags::DIR, 0, 0, 0);
            caches.push(cache);
            for k in 0..3 {
                b.push(cache, &format!("c{k}.bin"), 0, 100 * MB, 100 * MB, 0);
            }
            for k in 0..7 {
                b.push(d, &format!("f{k}.bin"), 0, 100 * MB, 100 * MB, 0);
            }
        }
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let cleanup: FxHashMap<u32, Safety> = caches.iter().map(|&c| (c, Safety::Safe)).collect();
        for dark in [false, true] {
            let p = Params {
                mode: ColorMode::Cleanup,
                now: 0,
                cleanup: Arc::new(cleanup.clone()),
                excluded: Arc::new(FxHashSet::default()),
                highlight: None,
                kind_filter: None,
                iso: None,
                show_free: false,
                levels: 1,
                ppp: 1.0,
                pal: Pal::new(dark, None),
            };
            let (w, h) = (260usize, 190usize);
            let r = render(&t, t.root, w, h, &p, (1, false, 1, 0), (ColorMode::Cleanup, 0, 0, 0), None, None, None, None, None);
            let mp = MapPal::new(&p.pal);
            let safe = tile_look(Tile::Folder, cleanup_fill(class::SAFE, dark), &mp, 0.0, ColorMode::Cleanup);
            let mut tried = 0;
            for it in r.layout.items.iter().filter(|it| it.tile == Tile::Folder) {
                let q = px(&it.r);
                let any = (q[1]..q[3]).any(|y| (q[0]..q[2]).any(|x| r.image.pixels[y as usize * w + x as usize] == safe));
                assert!(any, "dark {dark}: no safe colour in {:?}", it.r);
                tried += 1;
            }
            assert!(tried >= 10, "{tried}");
            assert!(r.layout.items.iter().any(|it| it.tile == Tile::Folder && it.r.w() * it.r.h() <= 30.0 * 20.0 * 1.5));
        }
    }
}
