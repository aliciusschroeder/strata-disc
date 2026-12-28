//! Location bar, tree table, search results and treemap.

use crate::app::{now_min, Act, Msg, StrataApp, Work};
use crate::icons::{self, Icon};
use crate::state::*;
use crate::theme::{font, font_semi, ink_on, kind_color, kind_fill, lens_fill, lens_label, lens_mark, mix, swatch_edge, with_alpha, MapPal};
use crate::treemap::{self, ColorMode, Tile, TmRect};
use crate::widgets;
use egui::emath::GuiRounding;
use egui::{pos2, vec2, Align2, Color32, CornerRadius, Rect, Sense, Stroke, StrokeKind, Ui};
use rustc_hash::FxHashSet;
use std::sync::Arc;
use strata_core::fmt;
use strata_core::kind::Kind;
use strata_core::tree::{flags, Tree};
use strata_core::treemap::{Lens, Spot};

pub const ROW_H: f32 = 28.0;
/// Row over the treemap with its location and controls.
const MAP_HEAD_H: f32 = 32.0;
/// Legend chips: height and the gap between them.
const CHIP_H: f32 = 26.0;
const CHIP_GAP: f32 = 6.0;
/// The least height the map keeps when the tree table is made taller.
const MAP_MIN_H: f32 = 180.0;
/// Room under the map for the legend: one row of chips, whatever it shows,
/// so moving around never changes the map's size.
const LEGEND_H: f32 = 8.0 + CHIP_H;
/// The legend's hint, and the shorter one when that does not fit.
const LEGEND_HINTS: [&str; 2] = ["Click a block to select · Scroll to zoom in · Hover a color to isolate it, click to pin", "Hover a color to isolate it, click to pin"];

/// Hover card: width, side and top/bottom padding, gap between its rows.
const CARD_W: f32 = 264.0;
const CARD_PAD: f32 = 14.0;
const CARD_PAD_T: f32 = 13.0;
const CARD_PAD_B: f32 = 12.0;
const CARD_GAP: f32 = 9.0;

/// What the treemap's hover card shows; built when the tile under the
/// pointer changes (see `tm_card`), painted every frame.
pub(crate) struct CardData {
    swatch: Color32,
    /// "Mostly source code", or the class of a file.
    cat: String,
    name: String,
    /// The folder it is in, cut in the middle to the card's width.
    path: String,
    size: String,
    /// "9.3% of C:"; none for free space.
    share: Option<String>,
    /// Composition bar: class fill and share.
    segs: Vec<(Color32, f32)>,
    /// Two columns: (label, value).
    cols: Vec<(&'static str, String)>,
    /// Safety, or "Excluded from insights".
    pills: Vec<(String, Color32)>,
    /// Lines from `card_extra`, cut to the card's width.
    extra: Vec<(String, egui::FontId, Color32)>,
    /// What a click and the wheel do, a line each.
    hint: Vec<String>,
}

/// A legend chip.
struct Chip {
    label: String,
    share: Option<String>,
    fill: Color32,
    bytes: u64,
    /// Pinned (shown alone until clicked again).
    on: bool,
    /// The class shown alone while the pointer is on it.
    iso: Option<u8>,
    click: Option<ChipClick>,
    /// A filter that is not a colour of this colouring: "Showing Video ×",
    /// and what its click does.
    filter: Option<&'static str>,
}

#[derive(Clone, Copy, PartialEq)]
enum ChipClick {
    /// Toggles the type filter (the Type colouring's pin).
    Kind(Kind),
    /// Toggles the pin of a class of the Age or Cleanup colouring.
    Pin(u8),
}

impl StrataApp {
    pub(crate) fn now_m(&self) -> u32 {
        if self.demo {
            strata_core::demo::NOW
        } else {
            now_min()
        }
    }

    pub(crate) fn center(&mut self, ui: &mut Ui) {
        let Some(tree) = self.tree() else {
            self.empty_state(ui);
            return;
        };
        self.location_bar(ui, &tree);
        let pal = self.pal;
        // the table never takes more than ~55% of the height on small windows,
        // and leaves the map's header and legend and at least MAP_MIN_H for the map
        let avail_h = ui.available_height();
        let tree_max = (avail_h - (2.0 + MAP_HEAD_H + 4.0 + LEGEND_H + 4.0) - MAP_MIN_H).max(120.0);
        let tree_h = self.settings.tree_h.min(avail_h * 0.55).min(tree_max).max(120.0);
        let resp = egui::Panel::top("tree-panel").resizable(true).default_size(tree_h).size_range(120.0..=tree_max).frame(egui::Frame::new().fill(pal.bg)).show(ui, |ui| {
            if self.search.active {
                self.search_results(ui);
            } else {
                self.tree_table(ui, &tree);
            }
        });
        let h = resp.response.rect.height();
        if (h - self.settings.tree_h).abs() > 1.0 {
            self.settings.tree_h = h;
        }
        let rect = ui.available_rect_before_wrap();
        let head = Rect::from_min_max(pos2(rect.min.x + 10.0, rect.min.y + 2.0), pos2(rect.max.x - 10.0, rect.min.y + 2.0 + MAP_HEAD_H));
        self.map_header(ui, head, &tree);
        // on whole physical pixels, so the texture maps 1:1 and edges stay crisp
        let bottom = (rect.max.y - 4.0 - LEGEND_H).max(head.max.y + 5.0);
        let tm_rect = Rect::from_min_max(pos2(rect.min.x + 10.0, head.max.y + 4.0), pos2(rect.max.x - 10.0, bottom)).round_to_pixels(ui.ctx().pixels_per_point());
        self.treemap_widget(ui, tm_rect, &tree);
        let lg = Rect::from_min_max(pos2(tm_rect.min.x, tm_rect.max.y + 8.0), pos2(tm_rect.max.x, tm_rect.max.y + LEGEND_H));
        self.treemap_legend(ui, lg);
    }

    /// Row over the map: up, where the map is, its size, then the colouring
    /// and how many folder levels deep the map goes. Narrow windows lose the
    /// control names and the size first, then the controls get tighter, then
    /// the levels go.
    fn map_header(&mut self, ui: &mut Ui, rect: Rect, t: &Tree) {
        let pal = self.pal;
        let vi = self.cur;
        let loc = self.vols[vi].view.location;
        let cy = rect.center().y;
        let wide = rect.width() >= 720.0;
        let levels = rect.width() >= 440.0;
        let pad = if rect.width() >= 560.0 { 24.0 } else { 16.0 };
        // right side, laid out from the right edge
        let ctl = Rect::from_min_max(pos2(rect.min.x + 40.0, cy - 15.0), pos2(rect.max.x, cy + 15.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(ctl).layout(egui::Layout::right_to_left(egui::Align::Center)));
        if levels {
            let lv = ["1", "2", "3", "4", "All"];
            let cur = match self.settings.tm_levels {
                0 => 4,
                l => (l as usize - 1).min(3),
            };
            let tip = "Levels of detail: how many folder levels deep the map goes";
            if let Some(i) = widgets::segmented_pad(&mut child, &pal, &lv, cur, pad, Some(tip)) {
                self.settings.tm_levels = if i == 4 { 0 } else { i as u8 + 1 };
            }
            if wide {
                child.label(egui::RichText::new("Levels").font(font(12.5)).color(pal.text3)).on_hover_text(tip);
            }
            child.add_space(if pad < 24.0 { 6.0 } else { 10.0 });
        }
        let modes = ["Type", "Age", "Cleanup"];
        let sel = match self.settings.color_mode {
            ColorMode::Type => 0,
            ColorMode::Age => 1,
            ColorMode::Cleanup => 2,
        };
        if let Some(i) = widgets::segmented_pad(&mut child, &pal, &modes, sel, pad, None) {
            self.settings.color_mode = match i {
                0 => ColorMode::Type,
                1 => ColorMode::Age,
                _ => ColorMode::Cleanup,
            };
            // an isolated colour belongs to the colouring it was picked in
            self.tm.pin = None;
            self.tm.iso_hover = None;
        }
        if wide {
            child.label(egui::RichText::new("Color").font(font(12.5)).color(pal.text3));
        }
        let right = child.min_rect().min.x - 16.0;
        // left side: up, the location, its size, and the distro when inside WSL
        let up = t.parent(loc).is_some();
        let ur = Rect::from_min_size(pos2(rect.min.x, cy - 15.0), vec2(30.0, 30.0));
        let resp = ui.interact(ur, ui.scope_id().with("map-up"), if up { Sense::click() } else { Sense::hover() });
        let bg = if up && resp.hovered() { pal.card_hover } else { pal.card };
        ui.painter().rect(ur, CornerRadius::same(8), bg, Stroke::new(1.0, pal.border), StrokeKind::Inside);
        icons::paint(ui.painter(), ur.shrink(8.0), Icon::ArrowUp, if up { pal.text } else { with_alpha(pal.text3, 0.5) });
        let resp = resp.on_hover_text("Up one level (Backspace)");
        if up && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.acts.push(Act::ZoomOut);
        }
        let x = ur.max.x + 10.0;
        let avail = right - x;
        if avail < 40.0 {
            return;
        }
        let name_g = ui.fonts_mut(|f| f.layout_no_wrap(loc_name(t, loc), font_semi(13.5), pal.text));
        let (alloc, files) = loc_size(t, loc);
        let info_g = wide.then(|| ui.fonts_mut(|f| f.layout_no_wrap(format!("{}  ·  {}", fmt::size(alloc), fmt::count_of(files, "file", "files")), font(12.5), pal.text3)));
        let tag_g = graft_around(t, loc).map(|g| ui.fonts_mut(|f| f.layout_no_wrap(format!("WSL · {}", g.distro), font_semi(11.5), pal.text)));
        let info_w = info_g.as_ref().map_or(0.0, |g| g.size().x + 10.0);
        let tag_w = tag_g.as_ref().map_or(0.0, |g| 12.0 + g.size().x + 18.0 + wsl_icon(22.0));
        let (show_info, show_tag) = header_fit(avail, name_g.size().x, info_w, tag_w);
        let rest = if show_info { info_w } else { 0.0 } + if show_tag { tag_w } else { 0.0 };
        let ng = widgets::galley_trunc(ui, &loc_name(t, loc), font_semi(13.5), pal.text, avail - rest);
        let mut x1 = x + ng.size().x;
        ui.painter().galley(pos2(x, cy - ng.size().y / 2.0), ng, pal.text);
        if let Some(g) = info_g.filter(|_| show_info) {
            let w = g.size().x;
            ui.painter().galley(pos2(x1 + 10.0, cy - g.size().y / 2.0), g, pal.text3);
            x1 += 10.0 + w;
        }
        if let Some(g) = tag_g.filter(|_| show_tag) {
            let tr = Rect::from_min_size(pos2(x1 + 12.0, cy - 11.0), vec2(g.size().x + 18.0 + wsl_icon(22.0), 22.0));
            wsl_tag(ui.painter(), &pal, tr, Some(g));
        }
    }

    /// Key under the map: a chip per colour with its share of the location.
    /// Hovering a chip shows that colour alone, a click pins it (Esc or a
    /// second click lets go); a type picked in the Types tab shows as a pinned
    /// chip too, and as "Showing …" in the other colourings. One row: the
    /// lightest chips that do not fit go into a "+N more" chip listing them,
    /// also to leave room for the short hint at the end of the row.
    fn treemap_legend(&mut self, ui: &mut Ui, r: Rect) {
        let pal = self.pal;
        let mode = self.settings.color_mode;
        let mut chips: Vec<Chip> = Vec::new();
        let layout = self.tm.layout.clone();
        // the colouring of the picture shown, which may lag the setting by a frame
        let shown = layout.as_ref().map(|l| (l.shade_key.0, l.shade.legend.as_slice()));
        if !self.search.active {
            if let Some((lmode, legend)) = shown {
                let total = legend.iter().map(|e| e.1).sum::<u64>().max(1);
                for &(c, bytes) in legend {
                    let share = bytes as f64 / total as f64;
                    if bytes == 0 {
                        continue;
                    }
                    let on = match lmode {
                        ColorMode::Type => self.tm.kind_filter.map(|k| k as u8) == Some(c),
                        m => self.tm.pin == Some((m, c)),
                    };
                    let click = if lmode == ColorMode::Type { ChipClick::Kind(Kind::from_u8(c)) } else { ChipClick::Pin(c) };
                    // only the current colouring's chips isolate and pin
                    let live = lmode == mode;
                    chips.push(Chip {
                        label: lens_label(lmode, c).to_string(),
                        share: Some(share_text(share)),
                        fill: lens_fill(lmode, c, pal.dark),
                        bytes,
                        on,
                        iso: live.then_some(c),
                        click: live.then_some(click),
                        filter: None,
                    });
                }
            }
        }
        // what is pinned but has no chip of its own: a type from the Types tab
        // in another colouring, or a colour with nothing of it in this place
        if let Some(k) = self.tm.kind_filter {
            if !chips.iter().any(|c| c.click == Some(ChipClick::Kind(k))) {
                // its share when the picture is coloured by type; in another colouring it
                // reads as the filter it is, not as one of that colouring's colours
                let typed = shown.filter(|s| s.0 == ColorMode::Type);
                let share = typed.map(|(_, legend)| {
                    let total = legend.iter().map(|e| e.1).sum::<u64>().max(1);
                    share_text(legend.iter().find(|e| e.0 == k as u8).map_or(0, |e| e.1) as f64 / total as f64)
                });
                let (label, filter) = if typed.is_some() { (k.label().to_string(), None) } else { (format!("Showing {}", k.label()), Some("Show all file types (Esc)")) };
                chips.insert(0, Chip { label, share, fill: kind_fill(k, pal.dark), bytes: u64::MAX, on: true, iso: None, click: Some(ChipClick::Kind(k)), filter });
            }
        }
        if let Some((m, c)) = self.tm.pin.filter(|p| p.0 == mode && p.0 != ColorMode::Type) {
            if !chips.iter().any(|ch| ch.click == Some(ChipClick::Pin(c))) {
                chips.insert(
                    0,
                    Chip {
                        label: lens_label(m, c).to_string(),
                        share: None,
                        fill: lens_fill(m, c, pal.dark),
                        bytes: u64::MAX,
                        on: true,
                        iso: None,
                        click: Some(ChipClick::Pin(c)),
                        filter: None,
                    },
                );
            }
        }
        // one colour shown alone: the others' chips fade, all of them
        let iso = self.tm_iso().or(self.tm.kind_filter.filter(|_| mode == ColorMode::Type).map(|k| k as u8));
        let fade = |c: &Chip| if iso.is_some() && !c.on && c.iso.is_some() && c.iso != iso { 0.5 } else { 1.0 };
        let lfont = font(12.0);
        let galleys: Vec<_> = chips
            .iter()
            .map(|c| {
                let a = fade(c);
                let lg = widgets::galley_trunc(ui, &c.label, lfont.clone(), with_alpha(pal.text, a), 200.0);
                let sg = c.share.as_ref().map(|s| ui.fonts_mut(|f| f.layout_no_wrap(s.clone(), lfont.clone(), with_alpha(pal.text3, a))));
                (lg, sg)
            })
            .collect();
        let widths: Vec<f32> = galleys
            .iter()
            .zip(&chips)
            .map(|((lg, sg), c)| 8.0 + 10.0 + 7.0 + lg.size().x + sg.as_ref().map_or(0.0, |g| 6.0 + g.size().x) + if c.filter.is_some() { 16.0 } else { 0.0 } + 10.0)
            .collect();
        let fit: Vec<(f32, u64)> = widths.iter().zip(&chips).map(|(w, c)| (*w, if c.on { u64::MAX } else { c.bytes })).collect();
        let more_g = |n: usize| ui.fonts_mut(|f| f.layout_no_wrap(format!("+{n} more"), lfont.clone(), pal.text2));
        let hints: Vec<_> = LEGEND_HINTS.iter().map(|h| ui.fonts_mut(|f| f.layout_no_wrap(h.to_string(), font(11.5), pal.text3))).collect();
        // room for the short hint, folding chips for it, unless that leaves too few
        let keep_hint = if self.search.active { 0.0 } else { 16.0 + hints[1].size().x };
        let row_w = if r.width() - keep_hint >= 320.0 { r.width() - keep_hint } else { r.width() };
        let (places, folded) = legend_fold(&fit, row_w, CHIP_GAP, |n| 10.0 + more_g(n).size().x + 10.0);
        let mut row_end = places.last().map_or(0.0, |&(i, x)| x + widths[i]);
        let more = (!folded.is_empty()).then(|| {
            let g = more_g(folded.len());
            let x = if places.is_empty() { 0.0 } else { row_end + CHIP_GAP };
            (Rect::from_min_size(pos2(r.min.x + x, r.min.y), vec2(10.0 + g.size().x + 10.0, CHIP_H)), g)
        });
        if let Some((mr, _)) = &more {
            row_end = mr.max.x - r.min.x;
        }
        // the hint, right-aligned when it fits (what a click and the wheel do
        // is on the hover card too); none of it while searching
        let hint = (!self.search.active).then(|| hints.into_iter().find(|g| row_end + 16.0 + g.size().x <= r.width())).flatten();
        let mut hover = None;
        let mut picked = None;
        let p = ui.painter().clone();
        let cy = r.min.y + CHIP_H / 2.0;
        for &(i, x) in &places {
            let c = &chips[i];
            let (lg, sg) = &galleys[i];
            let cr_ = Rect::from_min_size(pos2(r.min.x + x, r.min.y), vec2(widths[i], CHIP_H));
            let resp = ui.interact(cr_, ui.scope_id().with(("chip", c.label.as_str())), if c.click.is_some() { Sense::click() } else { Sense::hover() });
            let hovered = resp.hovered() && c.click.is_some();
            if hovered {
                hover = c.iso;
            }
            let a = fade(c);
            let bg = if c.on || hovered { pal.hover } else { Color32::TRANSPARENT };
            let border = if c.on { pal.text } else { pal.border };
            p.rect(cr_, CornerRadius::same(13), bg, Stroke::new(1.0, with_alpha(border, a)), StrokeKind::Inside);
            let sw = Rect::from_min_size(pos2(cr_.min.x + 8.0, cy - 5.0), vec2(10.0, 10.0));
            let edge = swatch_edge(c.fill, &pal);
            p.rect(sw, CornerRadius::same(3), with_alpha(c.fill, a), Stroke::new(1.0, with_alpha(edge.color, edge.color.a() as f32 / 255.0 * a)), StrokeKind::Inside);
            let lx = sw.max.x + 7.0;
            p.galley(pos2(lx, cy - lg.size().y / 2.0), lg.clone(), pal.text);
            if let Some(sg) = sg {
                p.galley(pos2(lx + lg.size().x + 6.0, cy - sg.size().y / 2.0), sg.clone(), pal.text3);
            }
            if c.filter.is_some() {
                icons::paint(&p, Rect::from_min_size(pos2(cr_.max.x - 10.0 - 10.0, cy - 5.0), vec2(10.0, 10.0)), Icon::Close, pal.text2);
            }
            let Some(click) = c.click else {
                continue;
            };
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            let resp = if let Some(tip) = c.filter {
                resp.on_hover_text(tip)
            } else if c.on {
                resp.on_hover_text("Click to show all colors (Esc)")
            } else if hint.is_none() {
                resp.on_hover_text("Click to pin")
            } else {
                resp
            };
            if resp.clicked() {
                picked = Some(click);
            }
        }
        // the chips that did not fit, listed on a click
        if let Some((mr, g)) = more {
            let resp = ui.interact(mr, ui.scope_id().with("chip-more"), Sense::click());
            let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
            let bg = if open || resp.hovered() { pal.hover } else { Color32::TRANSPARENT };
            p.rect(mr, CornerRadius::same(13), bg, Stroke::new(1.0, pal.border), StrokeKind::Inside);
            p.galley(pos2(mr.min.x + 10.0, cy - g.size().y / 2.0), g, pal.text2);
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("More colors");
            egui::Popup::menu(&resp).show(|ui| {
                let w = folded.iter().map(|&i| widths[i]).fold(160.0f32, f32::max);
                for &i in &folded {
                    let c = &chips[i];
                    let (lg, sg) = &galleys[i];
                    let (row, rresp) = ui.allocate_exact_size(vec2(w, CHIP_H), if c.click.is_some() { Sense::click() } else { Sense::hover() });
                    let hovered = rresp.hovered() && c.click.is_some();
                    if hovered {
                        hover = c.iso;
                        ui.painter().rect_filled(row, CornerRadius::same(6), pal.hover);
                    }
                    let a = fade(c);
                    let y = row.center().y;
                    let sw = Rect::from_min_size(pos2(row.min.x + 8.0, y - 5.0), vec2(10.0, 10.0));
                    let edge = swatch_edge(c.fill, &pal);
                    ui.painter().rect(
                        sw,
                        CornerRadius::same(3),
                        with_alpha(c.fill, a),
                        Stroke::new(1.0, with_alpha(edge.color, edge.color.a() as f32 / 255.0 * a)),
                        StrokeKind::Inside,
                    );
                    ui.painter().galley(pos2(sw.max.x + 7.0, y - lg.size().y / 2.0), lg.clone(), pal.text);
                    if let Some(sg) = sg {
                        ui.painter().galley(pos2(row.max.x - 8.0 - sg.size().x, y - sg.size().y / 2.0), sg.clone(), pal.text3);
                    }
                    if let Some(click) = c.click.filter(|_| rresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()) {
                        picked = Some(click);
                    }
                }
            });
        }
        match picked {
            Some(ChipClick::Kind(k)) => self.tm.kind_filter = if self.tm.kind_filter == Some(k) { None } else { Some(k) },
            Some(ChipClick::Pin(cl)) => self.tm.pin = if self.tm.pin == Some((mode, cl)) { None } else { Some((mode, cl)) },
            None => {}
        }
        if self.search.active {
            // what this drive's treemap highlights: every match, or the largest ones when capped
            let (shown, total) = self.search.per_vol.iter().find(|(v, _)| *v == self.cur).map(|(_, r)| (r.hits.len(), r.total_hits)).unwrap_or((0, 0));
            let text = if shown < total {
                format!("Highlighting the {} largest of {} matches", fmt::count(shown as u64), fmt::count(total as u64))
            } else {
                format!("Highlighting {} match{}", fmt::count(total as u64), if total == 1 { "" } else { "es" })
            };
            let x = if row_end > 0.0 { row_end + 12.0 } else { 2.0 };
            let tr = widgets::text_trunc(ui, pos2(r.min.x + x, cy), Align2::LEFT_CENTER, &text, font(12.0), pal.text2, r.width() - x);
            row_end = tr.max.x - r.min.x;
            let hg = ui.fonts_mut(|f| f.layout_no_wrap("Click a block to select · Scroll to zoom in".to_string(), font(11.5), pal.text3));
            if row_end + 16.0 + hg.size().x <= r.width() {
                p.galley(pos2(r.max.x - hg.size().x, cy - hg.size().y / 2.0), hg, pal.text3);
            }
        }
        if let Some(hg) = hint {
            p.galley(pos2(r.max.x - hg.size().x, cy - hg.size().y / 2.0), hg, pal.text3);
        }
        if hover != self.tm.iso_hover {
            self.tm.iso_hover = hover;
            ui.ctx().request_repaint();
        }
    }

    fn empty_state(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let r = ui.max_rect();
        let c = r.center();
        let vi = self.cur;
        let name = self.vol().map(|v| v.name.clone()).unwrap_or_default();
        let image = self.vol().is_some_and(|v| v.kind == VolKind::Image);
        match self.vol().map(|v| v.scan.clone()) {
            Some(ScanState::Scanning { prog, started }) => {
                use std::sync::atomic::Ordering::Relaxed;
                let total = prog.total.load(Relaxed);
                let done = prog.done.load(Relaxed);
                let secs = started.elapsed().as_secs_f64();
                icons::spinner(ui.painter(), Rect::from_center_size(pos2(c.x, c.y - 70.0), vec2(36.0, 36.0)), pal.accent, secs);
                let title = if image { format!("Looking inside {name}") } else { format!("Scanning {name}") };
                ui.painter().text(pos2(c.x, c.y - 24.0), Align2::CENTER_CENTER, title, font_semi(20.0), pal.text);
                let (line1, line2) = if total > 0 {
                    (
                        format!("Reading the master file table · {:.0}%", done as f64 * 100.0 / total.max(1) as f64),
                        format!("{} of {} · {:.1} s", fmt::size(done), fmt::size(total), secs),
                    )
                } else {
                    (
                        format!("{} in {}", fmt::count_of(prog.files.load(Relaxed), "file", "files"), fmt::count_of(prog.dirs.load(Relaxed), "folder", "folders")),
                        format!(
                            "{} found · {:.1} s{}",
                            fmt::size(prog.bytes.load(Relaxed)),
                            secs,
                            // a disk image is read from its file: administrator rights change nothing
                            if self.elevated || image { "" } else { " · running as administrator is about 10× faster" }
                        ),
                    )
                };
                ui.painter().text(pos2(c.x, c.y + 6.0), Align2::CENTER_CENTER, line1, font(13.0), pal.text2);
                ui.painter().text(pos2(c.x, c.y + 26.0), Align2::CENTER_CENTER, line2, font(12.0), pal.text3);
                let pr = Rect::from_center_size(pos2(c.x, c.y + 50.0), vec2(260.0, 5.0));
                let frac = if total > 0 { done as f32 / total as f32 } else { ((secs * 0.6) % 1.0) as f32 };
                widgets::bar(ui.painter(), pr, frac, pal.accent, pal.bar_bg);
                let br = Rect::from_center_size(pos2(c.x, c.y + 86.0), vec2(110.0, 32.0));
                if ui.put(br, |ui: &mut Ui| widgets::button(ui, &pal, Some(Icon::Close), "Cancel", 0, true)).clicked() {
                    self.acts.push(Act::Cancel(vi));
                }
            }
            Some(ScanState::Failed(e)) => {
                let title = if image { format!("Could not look inside {name}") } else { format!("Could not scan {name}") };
                ui.painter().text(c, Align2::CENTER_CENTER, title, font_semi(20.0), pal.text);
                // the reason may take more than a line (what an image holds, what is missing)
                let job = egui::text::LayoutJob {
                    halign: egui::Align::Center,
                    wrap: egui::text::TextWrapping { max_width: (r.width() - 80.0).clamp(200.0, 620.0), ..Default::default() },
                    ..egui::text::LayoutJob::simple_singleline(e, font(13.0), pal.text3)
                };
                let g = ui.fonts_mut(|f| f.layout_job(job));
                let below = g.size().y;
                ui.painter().galley(pos2(c.x, c.y + 20.0), g, pal.text3);
                let br = Rect::from_center_size(pos2(c.x, c.y + 58.0 + below), vec2(110.0, 32.0));
                if ui.put(br, |ui: &mut Ui| widgets::button(ui, &pal, Some(Icon::Refresh), "Try again", 0, true)).clicked() {
                    self.acts.push(Act::Rescan(vi));
                }
            }
            // in line behind the scans that run
            _ if self.scan_queue.contains(&vi) => {
                ui.painter().text(c, Align2::CENTER_CENTER, format!("{name} is waiting"), font_semi(20.0), pal.text);
                ui.painter().text(pos2(c.x, c.y + 28.0), Align2::CENTER_CENTER, "Its scan starts as soon as one of the running scans is done", font(13.0), pal.text3);
                let br = Rect::from_center_size(pos2(c.x, c.y + 74.0), vec2(130.0, 32.0));
                if ui.put(br, |ui: &mut Ui| widgets::button(ui, &pal, Some(Icon::Refresh), "Scan now", 0, true)).clicked() {
                    self.acts.push(Act::Rescan(vi));
                }
            }
            _ => {
                ui.painter().text(c, Align2::CENTER_CENTER, "Nothing scanned yet", font_semi(20.0), pal.text);
                ui.painter().text(pos2(c.x, c.y + 28.0), Align2::CENTER_CENTER, "Pick a drive above, press F5, or scan a single folder", font(13.0), pal.text3);
                let br = Rect::from_center_size(pos2(c.x, c.y + 74.0), vec2(170.0, 32.0));
                if ui.put(br, |ui: &mut Ui| widgets::button(ui, &pal, Some(Icon::Folder), "Scan a folder…", 0, true)).clicked() {
                    self.acts.push(Act::ScanFolder);
                }
            }
        }
    }

    fn location_bar(&mut self, ui: &mut Ui, t: &Arc<Tree>) {
        let pal = self.pal;
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
        let mut x = rect.min.x + 10.0;
        let cy = rect.center().y;
        let vi = self.cur;
        let (can_back, can_fwd) = {
            let v = &self.vols[vi].view;
            (!v.back.is_empty(), !v.fwd.is_empty())
        };
        for (icon, tip, enabled, act) in [(Icon::ArrowLeft, "Back (Alt+Left)", can_back, 0), (Icon::ArrowRight, "Forward (Alt+Right)", can_fwd, 1)] {
            let r = Rect::from_min_size(pos2(x, cy - 15.0), vec2(30.0, 30.0));
            let resp = ui.interact(r, ui.scope_id().with(("nav", act)), if enabled { Sense::click() } else { Sense::hover() });
            if resp.hovered() && enabled {
                ui.painter().rect_filled(r, CornerRadius::same(6), pal.hover);
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            icons::paint(ui.painter(), r.shrink(8.0), icon, if enabled { pal.text2 } else { with_alpha(pal.text3, 0.5) });
            if resp.on_hover_text(tip).clicked() {
                self.acts.push(if act == 0 { Act::Back } else { Act::Forward });
            }
            x += 32.0;
        }
        x += 6.0;
        // the address: the selection, else the location; with the whole width
        // (up, colours and levels are over the map)
        let shown = address_node(t, &self.vols[vi].view);
        let avail_all = rect.max.x - 10.0 - x;
        let crumb_r = Rect::from_min_max(pos2(x, cy - 15.0), pos2(x + avail_all, cy + 15.0));
        self.addr.drawn = true;
        if self.addr.editing && self.addr.vol != vi {
            self.addr.editing = false;
        }
        if std::mem::take(&mut self.addr.start) {
            self.start_address_edit(ui, vi, t.path(shown));
        }
        ui.painter().rect(crumb_r, CornerRadius::same(7), pal.card, Stroke::new(1.0, if self.addr.editing { pal.accent } else { pal.border_soft }), StrokeKind::Inside);
        // size of the address, right-aligned inside the bar; the path gets the rest
        let (alloc, files) = loc_size(t, shown);
        let info = if avail_all > 420.0 { format!("{}  ·  {}", fmt::size(alloc), fmt::count_of(files, "file", "files")) } else { fmt::size(alloc) };
        let info_g = ui.fonts_mut(|f| f.layout_no_wrap(info, font(12.5), pal.text3));
        let info_w = info_g.size().x;
        let info_x = crumb_r.max.x - 10.0 - info_w;
        ui.painter().galley(pos2(info_x, cy - info_g.size().y / 2.0), info_g, pal.text3);
        if self.addr.editing {
            self.address_edit(ui, vi, Rect::from_min_max(pos2(crumb_r.min.x + 10.0, crumb_r.min.y + 2.0), pos2(info_x - 12.0, crumb_r.max.y - 2.0)));
            return;
        }
        let mut chain: Vec<u32> = t.ancestors(shown).collect();
        chain.reverse();
        chain.push(shown);
        let avail = (avail_all - info_w - 24.0).max(60.0);
        let mut items: Vec<(u32, String)> = chain.iter().map(|&n| (n, loc_name(t, n))).collect();
        // collapse from the left if too long
        let sep_w = 18.0;
        let widths: Vec<f32> = items.iter().map(|(_, s)| ui.fonts_mut(|f| f.layout_no_wrap(s.clone(), font(13.0), pal.text).size().x) + 12.0).collect();
        let mut total: f32 = widths.iter().sum::<f32>() + sep_w * items.len() as f32;
        let mut skip = 0;
        while total > avail - 40.0 && skip + 2 < items.len() {
            total -= widths[skip + 1] + sep_w;
            skip += 1;
        }
        let mut cx = crumb_r.min.x + 8.0;
        let last = items.len() - 1;
        let mut drawn_ellipsis = false;
        let hidden: Vec<(u32, String)> = items.iter().enumerate().filter(|(k, _)| *k > 0 && *k <= skip).map(|(_, x)| x.clone()).collect();
        for (k, (n, name)) in items.drain(..).enumerate() {
            if k > 0 && k <= skip {
                if !drawn_ellipsis {
                    let er = Rect::from_min_size(pos2(cx, cy - 12.0), vec2(22.0, 24.0));
                    let eresp = ui.interact(er, ui.scope_id().with("crumb-more"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                    if eresp.hovered() {
                        ui.painter().rect_filled(er, CornerRadius::same(5), pal.hover);
                    }
                    ui.painter().text(er.center(), Align2::CENTER_CENTER, "…", font(13.0), pal.text2);
                    egui::Popup::menu(&eresp).show(|ui| {
                        for (hn, hname) in &hidden {
                            if ui.button(hname).clicked() {
                                self.go_to(vi, *hn);
                            }
                        }
                    });
                    cx += 24.0;
                    icons::paint(ui.painter(), Rect::from_min_size(pos2(cx, cy - 6.0), vec2(12.0, 12.0)), Icon::ChevronRight, pal.text3);
                    cx += sep_w;
                    drawn_ellipsis = true;
                }
                continue;
            }
            let w = widths[k];
            let r = Rect::from_min_size(pos2(cx, cy - 12.0), vec2(w, 24.0));
            let resp = ui.interact(r, ui.scope_id().with(("crumb", n)), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(r, CornerRadius::same(5), pal.hover);
            }
            let col = if k == last { pal.text } else { pal.text2 };
            let f = if k == last { font_semi(13.0) } else { font(13.0) };
            ui.painter().text(pos2(cx + 6.0, cy), Align2::LEFT_CENTER, &name, f, col);
            if n != shown && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.go_to(vi, n);
            }
            cx += w;
            if k != last {
                icons::paint(ui.painter(), Rect::from_min_size(pos2(cx + 2.0, cy - 6.0), vec2(12.0, 12.0)), Icon::ChevronRight, pal.text3);
                cx += sep_w;
            }
        }
        // the empty space after the path turns the bar into a text field with the whole path
        let er = Rect::from_min_max(pos2(cx + 2.0, crumb_r.min.y), pos2(info_x - 4.0, crumb_r.max.y));
        if er.width() > 4.0 {
            let eresp = ui.interact(er, ui.scope_id().with("addr-edit"), Sense::click()).on_hover_cursor(egui::CursorIcon::Text).on_hover_text("Edit or copy the path (Ctrl+L)");
            if eresp.clicked() {
                self.start_address_edit(ui, vi, t.path(shown));
            }
        }
    }

    fn start_address_edit(&mut self, ui: &Ui, vi: usize, path: String) {
        let id = ui.make_persistent_id("addr-text");
        let mut st = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
        st.cursor.set_char_range(Some(egui::text::CCursorRange::select_all_str(&path)));
        st.store(ui.ctx(), id);
        ui.memory_mut(|m| m.request_focus(id));
        self.addr = AddrEdit { editing: true, vol: vi, text: path.clone(), orig: path, drawn: true, ..Default::default() };
    }

    /// The bar as a text field: Enter or leaving it goes to the path typed
    /// when it is in a scan, Esc puts the address back.
    fn address_edit(&mut self, ui: &mut Ui, vi: usize, r: Rect) {
        let id = ui.make_persistent_id("addr-text");
        let resp = ui.put(
            r,
            egui::TextEdit::singleline(&mut self.addr.text)
                .id(id)
                .frame(egui::Frame::NONE)
                .font(font(13.0))
                .text_color(self.pal.text)
                .align(Align2::LEFT_CENTER)
                .desired_width(r.width()),
        );
        if !resp.has_focus() {
            self.addr.editing = false;
            let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
            let text = std::mem::take(&mut self.addr.text);
            if cancel || text.trim() == self.addr.orig.trim() {
                return;
            }
            match resolve_address(&self.vols, vi, &text) {
                Some((v, n)) => {
                    self.go_to(v, n);
                    // a click elsewhere took the focus: it ends the edit and does nothing
                    // more, or the tree or map drawn after the bar would act on it too
                    // and leave the three showing different places
                    if ui.input(|i| i.pointer.any_click()) {
                        self.addr.swallow = Some(self.acts.len());
                    }
                }
                None => self.toast(format!("{} is not in this scan", text.trim()), false),
            }
        }
    }

    /// Makes `n` the address: the treemap shows it (a folder) or the folder it
    /// is in, and the tree selects and reveals it.
    fn go_to(&mut self, vi: usize, n: u32) {
        self.acts.push(Act::Zoom(vi, n, None));
        self.acts.push(Act::Select(vi, n, true));
    }

    /// True when the rows changed.
    fn rebuild_rows(&mut self, t: &Tree) -> bool {
        let vi = self.cur;
        let fold = crate::fold::Fold::of(&self.settings);
        let gen = self.vols[vi].gen;
        let v = &mut self.vols[vi].view;
        if v.fold != fold {
            // folding turned on or changed: what is selected stays in view
            for x in [v.selected, Some(v.location)].into_iter().flatten().filter(|&x| (x as usize) < t.nodes.len()) {
                crate::fold::open_to(t, &mut v.folds_open, fold, x);
            }
            v.fold = fold;
        }
        let key = (gen, v.expand_gen, v.sort, v.asc, fold);
        if v.rows_key == key && !v.rows.is_empty() {
            return false;
        }
        v.rows_key = key;
        (v.rows, v.fold_sums) = crate::fold::build_rows(t, &v.expanded, &v.folds_open, v.sort, v.asc, fold);
        true
    }

    fn tree_header(&mut self, ui: &mut Ui, cols: &Cols, root: u32) {
        let pal = self.pal;
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
        let p = ui.painter();
        p.hline(rect.x_range(), rect.max.y - 0.5, Stroke::new(1.0, pal.border_soft));
        // collapse all, at the right end of the name column
        let name_x1 = cols.bar_x.min(cols.size_x1 - 90.0);
        let wide = name_x1 - rect.min.x > 260.0;
        let cr = Rect::from_min_max(pos2(name_x1 - if wide { 96.0 } else { 28.0 }, rect.min.y + 2.0), pos2(name_x1 - 4.0, rect.max.y - 2.0));
        let can = self.vols[self.cur].view.expanded.len() > 1;
        let cresp = ui.interact(cr, ui.scope_id().with("collapse-all"), if can { Sense::click() } else { Sense::hover() });
        if cresp.hovered() && can {
            ui.painter().rect_filled(cr, CornerRadius::same(5), pal.hover);
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let ccol = if !can {
            with_alpha(pal.text3, 0.5)
        } else if cresp.hovered() {
            pal.text
        } else {
            pal.text3
        };
        let ic = pos2(cr.min.x + 13.0, cr.center().y);
        for dy in [-3.0, 3.0] {
            icons::paint(ui.painter(), Rect::from_center_size(ic + vec2(0.0, dy), vec2(12.0, 12.0)), Icon::ChevronUp, ccol);
        }
        if wide {
            ui.painter().text(pos2(cr.min.x + 24.0, cr.center().y), Align2::LEFT_CENTER, "Collapse all", font(12.0), ccol);
        }
        if cresp.on_hover_text("Collapse all folders").clicked() {
            self.acts.push(Act::CollapseWithin(self.cur, root));
        }
        let (sort, asc) = (self.vols[self.cur].view.sort, self.vols[self.cur].view.asc);
        let mut head = |x0: f32, x1: f32, label: &str, s: Sort, right: bool| {
            if x1 - x0 < 8.0 {
                return;
            }
            let r = Rect::from_min_max(pos2(x0, rect.min.y), pos2(x1, rect.max.y));
            let resp = ui.interact(r, ui.scope_id().with(("hdr", label)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let on = sort == s;
            let col = if on {
                pal.text
            } else if resp.hovered() {
                pal.text2
            } else {
                pal.text3
            };
            let f = font_semi(12.0);
            // the sort arrow sits after the label, inside the column
            let shift = if on && right { 14.0 } else { 0.0 };
            let tr = if right {
                ui.painter().text(pos2(x1 - 6.0 - shift, r.center().y), Align2::RIGHT_CENTER, label, f, col)
            } else {
                ui.painter().text(pos2(x0 + 6.0, r.center().y), Align2::LEFT_CENTER, label, f, col)
            };
            if on {
                // up = ascending (A→Z, smallest, oldest)
                let up = asc != matches!(s, Sort::Name);
                icons::paint(
                    ui.painter(),
                    Rect::from_min_size(pos2(tr.max.x + 3.0, r.center().y - 5.0), vec2(10.0, 10.0)),
                    if up { Icon::ChevronUp } else { Icon::ChevronDown },
                    pal.text2,
                );
            }
            if resp.clicked() {
                let v = &mut self.vols[self.cur].view;
                if v.sort == s {
                    v.asc = !v.asc;
                } else {
                    v.sort = s;
                    v.asc = false;
                }
            }
        };
        head(rect.min.x + 8.0, cr.min.x - 4.0, "Name", Sort::Name, false);
        head(cols.size_x1 - 90.0, cols.size_x1, "Size on disk", Sort::Size, true);
        head(cols.size_x1, cols.files_x1, "Files", Sort::Files, true);
        head(cols.files_x1, cols.mod_x1, "Modified", Sort::Modified, true);
    }

    pub(crate) fn tree_table(&mut self, ui: &mut Ui, t: &Arc<Tree>) {
        let rebuilt = self.rebuild_rows(t);
        let w = ui.available_width();
        let cols = Cols::new(ui.max_rect().min.x, w);
        self.tree_header(ui, &cols, t.root);
        let vi = self.cur;
        let nrows = self.vols[vi].view.rows.len();
        // scroll target; egui bounds the offset by last frame's content, so
        // after the rows changed it waits a frame
        let mut force_offset = None;
        if rebuilt && self.vols[vi].view.scroll_to.is_some() {
            ui.ctx().request_repaint();
        } else if let Some(target) = self.vols[vi].view.scroll_to.take() {
            self.vols[vi].view.keep_top = None;
            if let Some(idx) = self.vols[vi].view.row_of(target) {
                let v = &self.vols[vi].view;
                let y = idx as f32 * ROW_H;
                if y < v.tree_offset || y + ROW_H > v.tree_offset + v.tree_view_h {
                    force_offset = Some((y - v.tree_view_h * 0.4).max(0.0));
                }
            }
        } else if let Some((n, frac)) = self.vols[vi].view.keep_top {
            // the tree changed under the table: the same rows stay in view; set
            // again a frame later, as egui bounds the offset by last frame's rows
            if let Some(idx) = self.vols[vi].view.row_of(n) {
                force_offset = Some(idx as f32 * ROW_H + frac);
            }
            if rebuilt {
                ui.ctx().request_repaint();
            } else {
                self.vols[vi].view.keep_top = None;
            }
        }
        let mut sa = egui::ScrollArea::vertical().id_salt(("tree", vi)).auto_shrink([false, false]);
        if let Some(o) = force_offset {
            sa = sa.vertical_scroll_offset(o);
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let out = sa.show_rows(ui, ROW_H, nrows, |ui, range| {
            for i in range {
                let r = self.vols[vi].view.rows[i];
                if r.fold {
                    self.fold_row(ui, t, r.n, r.depth, &cols);
                } else {
                    self.tree_row(ui, t, r.n, r.depth, &cols);
                }
            }
        });
        let v = &mut self.vols[vi].view;
        v.tree_offset = out.state.clamped_offset().y;
        v.tree_view_h = out.inner_rect.height();
        v.top = v.rows.get((v.tree_offset / ROW_H) as usize).map(|r| (r.n, v.tree_offset % ROW_H));
    }

    fn tree_row(&mut self, ui: &mut Ui, t: &Arc<Tree>, n: u32, depth: u16, cols: &Cols) {
        let pal = self.pal;
        let vi = self.cur;
        let (rect, resp) = ui.allocate_exact_size(vec2(cols.w, ROW_H), Sense::click());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let nd = *t.node(n);
        let selected = lit(&self.vols[vi].view, n);
        let hovered_ext = self.hover_node == Some((vi, n));
        let p = ui.painter().clone();
        if selected {
            p.rect_filled(rect.shrink2(vec2(4.0, 1.0)), CornerRadius::same(5), pal.accent_soft);
        } else if resp.hovered() || hovered_ext {
            p.rect_filled(rect.shrink2(vec2(4.0, 1.0)), CornerRadius::same(5), pal.hover);
        }
        let x0 = rect.min.x + 10.0 + depth as f32 * 16.0;
        let cy = rect.center().y;
        let has_kids = nd.child_count > 0;
        let expanded = self.vols[vi].view.expanded.contains(&n);
        let chev = Rect::from_min_size(pos2(x0, cy - 8.0), vec2(16.0, 16.0));
        if has_kids {
            icons::paint(&p, chev.shrink(2.0), if expanded { Icon::ChevronDown } else { Icon::ChevronRight }, pal.text3);
        }
        let ir = Rect::from_min_size(pos2(x0 + 18.0, cy - 8.0), vec2(16.0, 16.0));
        self.node_icon(&p, ir, t, n);
        // name
        let name_x = x0 + 40.0;
        let name_w = (cols.bar_x - name_x - 10.0).max(20.0);
        let label = display_name(t, n);
        let dim = nd.flags & (flags::VIRTUAL | flags::LINK_DUP) != 0;
        let col = if dim { pal.text3 } else { pal.text };
        let used = widgets::text_trunc(ui, pos2(name_x, cy), Align2::LEFT_CENTER, &label, font(13.0), col, name_w);
        // badges
        let mut bx = used.max.x + 8.0;
        if let Some(badge) = node_badge(t, n) {
            if bx + 60.0 < cols.bar_x {
                let r = widgets::paint_pill(ui, pos2(bx, cy - 8.5), badge.0, badge.1(&pal));
                bx = r.max.x + 6.0;
            }
        }
        if let Some(a) = self.vols[vi].analysis.clone() {
            if let Some(s) = self.vols[vi].cleanup.get(&n) {
                if bx + 70.0 < cols.bar_x && a.known.contains_key(&n) {
                    widgets::paint_pill(ui, pos2(bx, cy - 8.5), s.label(), pal.safety(*s));
                }
            }
        }
        // size bar (relative to parent)
        let parent_alloc = t.parent(n).map(|p| t.node(p).alloc).unwrap_or(nd.alloc).max(1);
        // a hard link counted elsewhere can be bigger than the folder it sits in
        let frac = if nd.flags & flags::FREE != 0 { 0.0 } else { (nd.alloc as f32 / parent_alloc as f32).min(1.0) };
        if cols.bar_w > 0.0 {
            let br = Rect::from_min_size(pos2(cols.bar_x + 4.0, cy - 3.0), vec2(cols.bar_w - 8.0, 6.0));
            let bar_col = if nd.is_dir() { with_alpha(pal.accent, 0.85) } else { kind_color(t.kind(n)) };
            widgets::bar(&p, br, frac, bar_col, pal.bar_bg);
            let pct = format!("{:.0}%", frac * 100.0);
            p.text(pos2(cols.pct_x1 - 6.0, cy), Align2::RIGHT_CENTER, pct, font(12.0), pal.text3);
        }
        p.text(pos2(cols.size_x1 - 6.0, cy), Align2::RIGHT_CENTER, fmt::size(nd.alloc), font_semi(12.5), if dim { pal.text3 } else { pal.text });
        if cols.files_x1 > cols.size_x1 && (nd.is_dir() || nd.flags & flags::CONTAINER != 0) {
            p.text(pos2(cols.files_x1 - 6.0, cy), Align2::RIGHT_CENTER, fmt::count(nd.files as u64), font(12.0), pal.text3);
        }
        if cols.mod_x1 > cols.files_x1 {
            p.text(pos2(cols.mod_x1 - 8.0, cy), Align2::RIGHT_CENTER, fmt::age_short(nd.mtime, self.now_m()), font(12.0), pal.text3);
        }
        // interactions
        let pointer_on_chev = resp.interact_pointer_pos().map(|p| p.x < chev.max.x + 2.0 && p.x > chev.min.x - 4.0).unwrap_or(false);
        if resp.clicked() {
            let m = ui.input(|i| i.modifiers);
            if has_kids && pointer_on_chev {
                self.acts.push(Act::Toggle(vi, n));
            } else if m.command {
                self.acts.push(Act::MultiToggle(vi, n));
            } else if m.shift {
                self.acts.push(Act::MultiRange(vi, n));
            } else {
                self.acts.push(Act::Select(vi, n, false));
            }
        }
        if resp.double_clicked() {
            if has_kids {
                if !expanded {
                    self.acts.push(Act::Toggle(vi, n));
                }
                self.acts.push(Act::Zoom(vi, n, None));
            } else if nd.flags & flags::VIRTUAL == 0 {
                self.acts.push(Act::Explorer(t.path(n)));
            }
        }
        if resp.hovered() {
            self.hover_node = Some((vi, n));
        }
        resp.context_menu(|ui| self.node_menu(ui, vi, t, n));
    }

    /// The folded row of folder `p`: what Settings › Tree folds there, in one
    /// row that opens like a folder.
    fn fold_row(&mut self, ui: &mut Ui, t: &Arc<Tree>, p: u32, depth: u16, cols: &Cols) {
        let pal = self.pal;
        let vi = self.cur;
        let (rect, resp) = ui.allocate_exact_size(vec2(cols.w, ROW_H), Sense::click());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let v = &self.vols[vi].view;
        let Some(s) = v.fold_sums.get(&p).copied() else { return };
        let open = v.folds_open.contains(&p);
        let fold = v.fold;
        let painter = ui.painter().clone();
        if resp.hovered() {
            painter.rect_filled(rect.shrink2(vec2(4.0, 1.0)), CornerRadius::same(5), pal.hover);
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let x0 = rect.min.x + 10.0 + depth as f32 * 16.0;
        let cy = rect.center().y;
        icons::paint(&painter, Rect::from_min_size(pos2(x0, cy - 8.0), vec2(16.0, 16.0)).shrink(2.0), if open { Icon::ChevronDown } else { Icon::ChevronRight }, pal.text3);
        icons::paint(&painter, Rect::from_min_size(pos2(x0 + 18.0, cy - 8.0), vec2(16.0, 16.0)), Icon::Layers, pal.text3);
        let name_x = x0 + 40.0;
        let name_w = (cols.bar_x - name_x - 10.0).max(20.0);
        let label = fmt::count_of(s.items() as u64, "item", "items");
        let used = widgets::text_trunc(ui, pos2(name_x, cy), Align2::LEFT_CENTER, &label, font_semi(13.0), pal.text2, name_w);
        let what = fold_detail(&s, fold);
        if used.max.x + 40.0 < cols.bar_x {
            widgets::text_trunc(ui, pos2(used.max.x + 8.0, cy), Align2::LEFT_CENTER, &what, font(12.0), pal.text3, cols.bar_x - used.max.x - 18.0);
        }
        let parent_alloc = t.node(p).alloc.max(1);
        let frac = (s.alloc as f32 / parent_alloc as f32).min(1.0);
        if cols.bar_w > 0.0 {
            let br = Rect::from_min_size(pos2(cols.bar_x + 4.0, cy - 3.0), vec2(cols.bar_w - 8.0, 6.0));
            widgets::bar(&painter, br, frac, with_alpha(pal.text3, 0.6), pal.bar_bg);
            painter.text(pos2(cols.pct_x1 - 6.0, cy), Align2::RIGHT_CENTER, format!("{:.0}%", frac * 100.0), font(12.0), pal.text3);
        }
        painter.text(pos2(cols.size_x1 - 6.0, cy), Align2::RIGHT_CENTER, fmt::size(s.alloc), font_semi(12.5), pal.text2);
        if cols.files_x1 > cols.size_x1 {
            painter.text(pos2(cols.files_x1 - 6.0, cy), Align2::RIGHT_CENTER, fmt::count(s.file_count), font(12.0), pal.text3);
        }
        if cols.mod_x1 > cols.files_x1 && s.mtime > 0 {
            painter.text(pos2(cols.mod_x1 - 8.0, cy), Align2::RIGHT_CENTER, fmt::age_short(s.mtime, self.now_m()), font(12.0), pal.text3);
        }
        let tip = format!("{what}, {} in total. {} them; Settings › Tree sets what folds.", fmt::size(s.alloc), if open { "Click to fold" } else { "Click to list" });
        if resp.on_hover_text(tip).clicked() {
            self.acts.push(Act::ToggleFold(vi, p));
        }
    }

    pub(crate) fn node_icon(&self, p: &egui::Painter, r: Rect, t: &Tree, n: u32) {
        let pal = self.pal;
        let nd = t.node(n);
        if n == t.root && t.info.method == strata_core::tree::ScanMethod::Image {
            // a disk image looked inside, whatever file system it holds
            icons::paint(p, r, Icon::Disk, pal.accent);
        } else if nd.flags & flags::FS_ROOT != 0 && nd.flags & flags::LINUX != 0 {
            icons::paint(p, r.expand(1.0), Icon::Penguin, pal.text);
        } else if nd.flags & flags::CONTAINER != 0 || (n == t.root && !t.info.linux) {
            icons::paint(p, r, if n == t.root { Icon::Drive } else { Icon::Disk }, pal.accent);
        } else if nd.flags & flags::SLACK != 0 {
            icons::paint(p, r, Icon::Box, pal.review);
        } else if nd.flags & flags::FREE != 0 {
            icons::paint(p, r, Icon::Box, pal.text3);
        } else if nd.flags & (flags::VIRTUAL | flags::META) != 0 {
            icons::paint(p, r, Icon::Layers, pal.text3);
        } else if nd.is_dir() {
            icons::folder_filled(p, r, pal.folder, pal.folder_back);
        } else if nd.flags & flags::CLOUD != 0 {
            icons::paint(p, r, Icon::Cloud, pal.accent);
        } else {
            icons::file_filled(p, r, kind_color(t.kind(n)), if pal.dark { Color32::from_rgb(0x3A, 0x3B, 0x42) } else { Color32::from_rgb(0xF4, 0xF5, 0xF8) });
        }
    }

    /// Right-click menu for node `n` of volume `vi`, whose tree is `t`.
    pub(crate) fn node_menu(&mut self, ui: &mut Ui, vi: usize, t: &Arc<Tree>, n: u32) {
        self.node_menu_with(ui, vi, t, n, None);
    }

    /// `node_menu` on an insight row the user ticked: `ticked` counts the rows
    /// ticked in its card and those of them not shown. True when they are to
    /// be excluded together (the caller lists them).
    pub(crate) fn node_menu_with(&mut self, ui: &mut Ui, vi: usize, t: &Arc<Tree>, n: u32, ticked: Option<(usize, usize)>) -> bool {
        let mut exclude_ticked = false;
        let nd = *t.node(n);
        let path = t.path(n);
        let virt = nd.flags & flags::VIRTUAL != 0;
        // inside a disk image nothing is a file on this PC; the root is the image file itself
        let image = self.vols[vi].kind == VolKind::Image;
        let on_pc = !image || n == t.root;
        ui.set_min_width(220.0);
        // what the menu acts on (the treemap can pick a file deep inside a folder)
        ui.add(egui::Label::new(egui::RichText::new(format!("{}  ·  {}", display_name(t, n), fmt::size(nd.alloc))).font(font_semi(12.5)).color(self.pal.text2)).truncate());
        ui.separator();
        if !virt {
            if nd.is_dir() && ui.button("Zoom treemap here").clicked() {
                self.acts.push(Act::Zoom(vi, n, None));
                ui.close();
            }
            if nd.child_count > 0 {
                if ui.button("Expand all within").clicked() {
                    self.acts.push(Act::ExpandWithin(vi, n));
                    ui.close();
                }
                // the root row stays open, so it doesn't count
                let any = self.vols[vi].view.expanded.iter().any(|&x| x != t.root && (x as usize) < t.nodes.len() && t.is_ancestor(n, x));
                if ui.add_enabled(any, egui::Button::new("Collapse all within")).clicked() {
                    self.acts.push(Act::CollapseWithin(vi, n));
                    ui.close();
                }
            }
            self.rescan_entry(ui, vi, t, n);
            if on_pc && ui.button("Show in Explorer").clicked() {
                self.acts.push(Act::Explorer(path.clone()));
                ui.close();
            }
            if !image && !nd.is_dir() && ui.button("Open").clicked() {
                self.acts.push(Act::Open(path.clone()));
                ui.close();
            }
            // a virtual disk file Strata can read (a WSL disk with its distro inside is shown already)
            let disk = !image && !self.demo && !nd.is_dir() && nd.flags & flags::CONTAINER == 0 && t.graft_of(n).is_none() && strata_core::image::is_image_name(&path);
            if disk && ui.button("Look inside this disk image").on_hover_text("Opens a tab with the files and folders on the virtual disk. The image is only read.").clicked() {
                self.acts.push(Act::ScanPath(path.clone()));
                ui.close();
            }
            if let Some(g) = t.graft_of(n) {
                let lp = t.linux_path(n).unwrap_or_default();
                let dir = if nd.is_dir() { lp.clone() } else { lp.rsplit_once('/').map(|x| x.0.to_string()).filter(|s| !s.is_empty()).unwrap_or("/".into()) };
                if ui.button(format!("Open {} shell here", g.distro)).clicked() {
                    self.acts.push(Act::WslShell(g.distro.clone(), dir));
                    ui.close();
                }
                if ui.button("Copy Linux path").clicked() {
                    self.acts.push(Act::Copy(lp));
                    ui.close();
                }
            } else if !image && nd.is_dir() && ui.button("Open terminal here").clicked() {
                self.acts.push(Act::Terminal(path.clone()));
                ui.close();
            }
            if ui.button("Copy path").clicked() {
                self.acts.push(Act::Copy(path.clone()));
                ui.close();
            }
            if on_pc && t.graft_of(n).is_none() && ui.button("Properties").clicked() {
                self.acts.push(Act::Properties(path.clone()));
                ui.close();
            }
            ui.separator();
            // on a marked row: every marked item, as Delete below
            let k = {
                let m = &self.vols[vi].view.multi;
                if m.len() > 1 && m.contains(&n) {
                    m.len()
                } else {
                    0
                }
            };
            if k == 0 {
                if ui.button("Exclude from insights").on_hover_text("Ctrl+click or Shift+click to select several and exclude them together").clicked() {
                    self.acts.push(Act::Exclude(vec![path.clone()]));
                    ui.close();
                }
                // "selected" in a card also means its ticks (as "Clean selected" reads them)
                if let Some((k, not_shown)) = ticked.filter(|x| x.0 > 1) {
                    let label = match not_shown {
                        0 => format!("Exclude {k} ticked from insights"),
                        h => format!("Exclude {k} ticked from insights ({h} not shown)"),
                    };
                    if ui.button(label).clicked() {
                        exclude_ticked = true;
                        ui.close();
                    }
                }
            } else if ui.button(format!("Exclude {k} selected from insights")).clicked() {
                let marked: Vec<u32> = self.vols[vi].view.multi.iter().copied().collect();
                self.acts.push(Act::Exclude(exclusion_paths(t, &marked)));
                // the items leave the insights; marks on them would only linger (and Del would offer them)
                self.vols[vi].view.multi.clear();
                ui.close();
            }
            if nd.is_dir() || nd.flags & flags::CONTAINER != 0 {
                use crate::report::{self, ReportScope};
                // the root stands for the whole tab: a drive, the folder it scanned, or a disk image
                let root = n == t.root;
                let noun = if root { self.vols[vi].kind.noun() } else { "folder" };
                let scope = if root { ReportScope::Drive(vi) } else { ReportScope::Folder(vi, n) };
                if ui
                    .add_enabled(!self.report_busy, egui::Button::new(format!("Export {noun} report")))
                    .on_hover_text(report::tip(noun))
                    .on_disabled_hover_text("A report is being written")
                    .clicked()
                {
                    self.acts.push(Act::Report(scope));
                    ui.close();
                }
            }
            if !image && n != t.root && nd.flags & (flags::FS_ROOT | flags::CONTAINER) == 0 {
                ui.separator();
                let linux = t.graft_of(n).is_some();
                let multi = &self.vols[vi].view.multi;
                let nodes: Vec<u32> = if multi.contains(&n) { multi.iter().copied().collect() } else { vec![n] };
                let what = if nodes.len() > 1 { format!(" {} items", nodes.len()) } else { String::new() };
                if !linux && ui.button(format!("Move{what} to Recycle Bin…")).clicked() {
                    self.acts.push(Act::Delete(vi, nodes.clone(), false));
                    ui.close();
                }
                if ui.button(if linux { format!("Delete{what} inside WSL…") } else { format!("Delete{what} permanently…") }).clicked() {
                    self.acts.push(Act::Delete(vi, nodes, true));
                    ui.close();
                }
            }
        } else if nd.flags & flags::SLACK != 0 {
            ui.label("Trapped free space of the virtual disk");
            // compacting the disk is what frees it
            if let Some(disk) = t.parent(n).filter(|&p| t.node(p).flags & flags::CONTAINER != 0) {
                self.rescan_entry(ui, vi, t, disk);
            }
        }
        exclude_ticked
    }

    /// "Rescan" in the right-click menu of node `n` (and the items picked with it).
    fn rescan_entry(&mut self, ui: &mut Ui, vi: usize, t: &Arc<Tree>, n: u32) {
        let graft = t.grafts.iter().find(|g| g.fs_root == n);
        if n != t.root && graft.is_none() && !t.rescannable(n) {
            return;
        }
        let multi = &self.vols[vi].view.multi;
        let nodes: Vec<u32> = if multi.len() > 1 && multi.contains(&n) { multi.iter().copied().collect() } else { vec![n] };
        let (label, tip) = if nodes.len() > 1 {
            (format!("Rescan {} items", nodes.len()), "Scan only these again and show what changed".to_string())
        } else if n == t.root {
            let what = self.vols[vi].kind.noun();
            (format!("Rescan the {what}"), format!("Scan the whole {what} again"))
        } else if let Some(g) = graft {
            (format!("Look inside {} again", g.distro), format!("Scan everything inside {} again", g.distro))
        } else if t.node(n).flags & flags::CONTAINER != 0 {
            ("Rescan the disk file".to_string(), "Read the disk file's size again, e.g. after compacting it; what is inside stays as it was".to_string())
        } else {
            ("Rescan".to_string(), "Scan only this again and show what changed".to_string())
        };
        let key = if n == t.root && nodes.len() == 1 { "F5" } else { "Shift+F5" };
        if ui.add(egui::Button::new(label).shortcut_text(key)).on_hover_text(tip).clicked() {
            self.acts.push(Act::RescanItems(vi, crate::rescan::paths_of(t, &nodes)));
            ui.close();
        }
    }

    pub(crate) fn tree_keys(&mut self, ctx: &egui::Context) {
        let Some(t) = self.tree() else { return };
        let vi = self.cur;
        let (up, down, left, right, enter, del, shift, pgup, pgdn, home, end, copy, star) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::ArrowLeft) && !i.modifiers.alt,
                i.key_pressed(egui::Key::ArrowRight) && !i.modifiers.alt,
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::Delete) || shift_delete(i),
                i.modifiers.shift,
                i.key_pressed(egui::Key::PageUp),
                i.key_pressed(egui::Key::PageDown),
                i.key_pressed(egui::Key::Home),
                i.key_pressed(egui::Key::End),
                copy_pressed(i),
                // * as in Explorer (egui has no key for it, only the typed text)
                i.events.iter().any(|e| matches!(e, egui::Event::Text(t) if t == "*")),
            )
        });
        if !(up || down || left || right || enter || del || pgup || pgdn || home || end || copy || star)
            || self.search.active
            || self.plan.is_some()
            || self.show_settings
            || self.show_keys
            || egui::Popup::is_any_open(ctx)
        {
            return;
        }
        let v = &self.vols[vi].view;
        if let Some(s) = v.selected.filter(|&s| star && (s as usize) < t.nodes.len() && t.node(s).child_count > 0) {
            self.acts.push(Act::ExpandWithin(vi, s));
            return;
        }
        let rows = &v.rows;
        if rows.is_empty() {
            return;
        }
        // a selection inside a collapsed folder moves from the row that hides it
        let cur_idx = v.selected.filter(|&s| (s as usize) < t.nodes.len()).map(|s| shown_row(&t, v, s)).and_then(|s| v.row_of(s)).unwrap_or(0);
        let page = (v.tree_view_h / ROW_H).max(1.0) as usize;
        let sel = rows[cur_idx].n;
        let mut target = None;
        if up {
            target = Some(cur_idx.saturating_sub(1));
        } else if down {
            target = Some((cur_idx + 1).min(rows.len() - 1));
        } else if pgup {
            target = Some(cur_idx.saturating_sub(page));
        } else if pgdn {
            target = Some((cur_idx + page).min(rows.len() - 1));
        } else if home {
            target = Some(0);
        } else if end {
            target = Some(rows.len() - 1);
        }
        if let Some(ti) = target {
            // a folded row is no node to select: the keys step over it
            let down = ti > cur_idx;
            let ti = if !rows[ti].fold {
                Some(ti)
            } else if down {
                (ti..rows.len()).find(|&i| !rows[i].fold).or((cur_idx..ti).rev().find(|&i| !rows[i].fold))
            } else {
                (0..=ti).rev().find(|&i| !rows[i].fold).or((ti..=cur_idx).find(|&i| !rows[i].fold))
            };
            if let Some(ti) = ti {
                self.acts.push(Act::Select(vi, rows[ti].n, true));
            }
            return;
        }
        let expanded = v.expanded.contains(&sel);
        if right && t.node(sel).child_count > 0 {
            if !expanded {
                self.acts.push(Act::Toggle(vi, sel));
            } else if let Some(&c) = t.children(sel).first() {
                self.acts.push(Act::Select(vi, c, true));
            }
        } else if left {
            if expanded && sel != t.root {
                self.acts.push(Act::Toggle(vi, sel));
            } else if let Some(p) = t.parent(sel) {
                self.acts.push(Act::Select(vi, p, true));
            }
        } else if enter {
            if t.node(sel).child_count > 0 {
                self.acts.push(Act::Zoom(vi, sel, None));
            }
        } else if del {
            // nothing picked: nothing to delete (never the first row instead)
            let nodes = delete_targets(v);
            if !nodes.is_empty() {
                self.acts.push(Act::Delete(vi, nodes, shift));
            }
        } else if let Some(s) = v.selected.filter(|_| copy) {
            // the selection may sit in a collapsed folder, outside the rows
            self.acts.push(Act::Copy(t.path(s)));
        }
    }

    pub(crate) fn search_results(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let (hrect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
        let (hits, bytes, ms): (usize, u64, u64) = self.search.per_vol.iter().fold((0, 0, 0), |a, (_, r)| (a.0 + r.total_hits, a.1 + r.total_bytes, a.2.max(r.ms)));
        let head = if let Some(e) = self.search.errors.first() {
            e.clone()
        } else if self.search.running && self.search.results.is_empty() {
            "Searching…".to_string()
        } else {
            let capped = self.search.per_vol.iter().any(|(_, r)| r.hits.len() < r.total_hits);
            let top: usize = self.search.per_vol.iter().map(|(_, r)| r.top.len()).sum();
            if capped {
                format!("{}  ·  {}  ·  {} ms  ·  largest 5,000 listed", fmt::count_of(hits as u64, "match", "matches"), fmt::size(bytes), ms)
            } else if !self.search.nested && top < hits {
                // the list shows matches not inside other matches
                format!("{}  ·  {} more inside them  ·  {}  ·  {} ms", fmt::count_of(top as u64, "match", "matches"), fmt::count((hits - top) as u64), fmt::size(bytes), ms)
            } else {
                format!("{}  ·  {}  ·  {} ms", fmt::count_of(hits as u64, "match", "matches"), fmt::size(bytes), ms)
            }
        };
        let head_col = if self.search.errors.is_empty() { pal.text2 } else { pal.danger };
        widgets::text_trunc(ui, pos2(hrect.min.x + 14.0, hrect.center().y), Align2::LEFT_CENTER, &head, font_semi(12.5), head_col, hrect.width() - 220.0);
        // nested matches toggle
        let cb = Rect::from_min_size(pos2(hrect.max.x - 190.0, hrect.center().y - 9.0), vec2(18.0, 18.0));
        let cresp = ui
            .interact(Rect::from_min_max(cb.min, pos2(hrect.max.x - 10.0, cb.max.y)), ui.scope_id().with("nested"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        widgets::check(ui, &pal, self.search.nested, cb, cresp.hovered());
        ui.painter().text(pos2(cb.max.x + 6.0, hrect.center().y), Align2::LEFT_CENTER, "Include nested matches", font(12.0), pal.text3);
        if cresp.clicked() {
            self.search.nested = !self.search.nested;
            self.request_search();
        }
        ui.painter().hline(hrect.x_range(), hrect.max.y - 0.5, Stroke::new(1.0, pal.border_soft));
        let n = self.search.results.len();
        // keyboard: arrows move, Enter reveals in the tree, Ctrl+Enter opens Explorer, Del deletes
        if n > 0 && self.plan.is_none() && !self.show_settings {
            // with the search box focused, Del belongs to its text, and so does
            // Ctrl+C while some of the text is selected
            let typing = ui.ctx().memory(|m| m.focused().is_some());
            let search_id = egui::Id::unique("search-box");
            let text_selected =
                ui.ctx().memory(|m| m.has_focus(search_id)) && egui::TextEdit::load_state(ui.ctx(), search_id).and_then(|st| st.cursor.char_range()).is_some_and(|r| !r.is_empty());
            let copy_ok = !typing || (ui.ctx().memory(|m| m.has_focus(search_id)) && !text_selected);
            let (up, down, enter, ctrl, del, shift, copy) = ui.input(|i| {
                (
                    i.key_pressed(egui::Key::ArrowUp),
                    i.key_pressed(egui::Key::ArrowDown),
                    i.key_pressed(egui::Key::Enter),
                    i.modifiers.command,
                    !typing && (i.key_pressed(egui::Key::Delete) || shift_delete(i)),
                    i.modifiers.shift,
                    copy_ok && copy_pressed(i),
                )
            });
            let sel = self.search.selected.min(n - 1);
            if up {
                self.search.selected = sel.saturating_sub(1);
            }
            if down {
                self.search.selected = (sel + 1).min(n - 1);
            }
            let (svi, snode) = self.search.results[self.search.selected.min(n - 1)];
            if up || down {
                self.acts.push(Act::Select(svi, snode, false));
            }
            if enter && ctrl {
                if let Some(t) = &self.vols[svi].tree {
                    self.acts.push(Act::Explorer(t.path(snode)));
                }
            } else if enter {
                self.acts.push(Act::Select(svi, snode, true));
                self.acts.push(Act::EndSearch);
            }
            if del {
                self.acts.push(Act::Delete(svi, vec![snode], shift));
            }
            if copy {
                if let Some(t) = &self.vols[svi].tree {
                    self.acts.push(Act::Copy(t.path(snode)));
                }
            }
        }
        let w = ui.available_width();
        let now = self.now_m();
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().id_salt("search").auto_shrink([false, false]).show_rows(ui, ROW_H + 4.0, n, |ui, range| {
            for i in range {
                let (vi, node) = self.search.results[i];
                let Some(t) = self.vols[vi].tree.clone() else {
                    continue;
                };
                let (rect, resp) = ui.allocate_exact_size(vec2(w, ROW_H + 4.0), Sense::click());
                let nd = *t.node(node);
                let sel = i == self.search.selected;
                if sel {
                    ui.painter().rect_filled(rect.shrink2(vec2(4.0, 1.0)), CornerRadius::same(5), pal.accent_soft);
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect.shrink2(vec2(4.0, 1.0)), CornerRadius::same(5), pal.hover);
                }
                let cy = rect.center().y;
                let p = ui.painter().clone();
                self.node_icon(&p, Rect::from_min_size(pos2(rect.min.x + 14.0, cy - 8.0), vec2(16.0, 16.0)), &t, node);
                let name = display_name(&t, node);
                let nr = widgets::text_trunc(ui, pos2(rect.min.x + 40.0, cy), Align2::LEFT_CENTER, &name, font(13.0), pal.text, (w * 0.32).max(120.0));
                let parent = t.parent(node).map(|pp| t.path(pp)).unwrap_or_default();
                let pw = w - (nr.max.x - rect.min.x) - 220.0;
                if pw > 60.0 {
                    let short = widgets::middle_ellipsis(ui, &parent, &font(12.0), pw);
                    p.text(pos2(nr.max.x + 12.0, cy), Align2::LEFT_CENTER, short, font(12.0), pal.text3);
                }
                p.text(pos2(rect.max.x - 110.0, cy), Align2::RIGHT_CENTER, fmt::size(nd.alloc), font_semi(12.5), pal.text);
                p.text(pos2(rect.max.x - 14.0, cy), Align2::RIGHT_CENTER, fmt::age_short(nd.mtime, now), font(12.0), pal.text3);
                if resp.clicked() {
                    self.search.selected = i;
                    self.acts.push(Act::Select(vi, node, false));
                }
                if resp.double_clicked() {
                    self.acts.push(Act::Select(vi, node, true));
                    self.acts.push(Act::EndSearch);
                }
                if resp.hovered() {
                    self.hover_node = Some((vi, node));
                }
                // the result's own volume, which need not be the one on screen
                resp.context_menu(|ui| self.node_menu(ui, vi, &t, node));
            }
        });
    }

    // ------------------------------------------------------------------
    // Treemap

    /// The folders excluded from insights as nodes of volume `vi`'s tree,
    /// with a hash of their paths; resolved once per tree and list.
    fn excluded_nodes(&mut self, vi: usize, t: &Tree) -> (u64, Arc<FxHashSet<u32>>) {
        use std::hash::{Hash, Hasher};
        let gen = self.vols[vi].gen;
        let mut hs = rustc_hash::FxHasher::default();
        self.settings.excluded.hash(&mut hs);
        let hash = hs.finish();
        if let Some(e) = self.tm.excl.as_ref().filter(|e| e.0 == vi && e.1 == gen && e.2 == hash) {
            return (hash, e.3.clone());
        }
        let set = Arc::new(excluded_set(t, &self.settings.excluded));
        self.tm.excl = Some((vi, gen, hash, set.clone()));
        (hash, set)
    }

    /// The class of the current colouring shown alone (see `effective_iso`).
    fn tm_iso(&self) -> Option<u8> {
        effective_iso(self.settings.color_mode, self.tm.kind_filter, self.tm.pin, self.tm.iso_hover)
    }

    fn treemap_widget(&mut self, ui: &mut Ui, rect: Rect, t: &Arc<Tree>) {
        let pal = self.pal;
        let vi = self.cur;
        let ppp = ui.ctx().pixels_per_point();
        let w = (rect.width() * ppp).round().max(1.0) as usize;
        let h = (rect.height() * ppp).round().max(1.0) as usize;
        let loc = self.vols[vi].view.location;
        let gen = self.vols[vi].gen;
        let mode = self.settings.color_mode;
        let hl_gen = if self.search.active { self.search.hl_gen } else { 0 };
        let (excl_hash, excluded) = self.excluded_nodes(vi, t);
        let key = TmKey {
            vol: vi,
            gen,
            root: loc,
            w,
            h,
            mode,
            hl_gen,
            cleanup_gen: if mode == ColorMode::Cleanup { self.vols[vi].analysis_seq } else { 0 },
            show_free: self.settings.show_free,
            dark: self.dark,
            kind: self.tm.kind_filter.map(|k| k as u8),
            levels: self.settings.tm_levels,
            ppp: ppp.to_bits(),
            iso: self.tm_iso(),
            excl: if mode == ColorMode::Cleanup { excl_hash } else { 0 },
        };
        let cleanup_ready = mode != ColorMode::Cleanup || self.vols[vi].analysis.is_some();
        // a picture shown recently: swap it in without rendering
        if self.tm.key != Some(key) {
            if let Some((k, tex, l)) = self.tm.take_kept(&key) {
                if let (Some(ok), Some(otex), Some(ol)) = (self.tm.key, self.tm.tex.take(), self.tm.layout.take()) {
                    self.tm.keep((ok, otex, ol), &k);
                }
                if let Some((pvi, old)) = self.tm.pending_zoom_out.take() {
                    if pvi == vi && t.is_ancestor(k.root, old) {
                        if let Some(uv) = crate::app::node_uv(&l, t, old) {
                            let now = ui.input(|i| i.time);
                            self.tm.anim = Some(Anim { start: now, dur: 0.24, from_uv: uv, to_uv: Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tex: tex.clone() });
                        }
                    }
                }
                self.tm.key = Some(k);
                self.tm.tex = Some(tex);
                self.tm.layout = Some(l);
            }
        }
        if self.tm.key != Some(key) && self.tm.pending.is_none() && self.tm.broke != Some(key) && cleanup_ready {
            self.tm.pending = Some(key);
            let reuse = self.tm.layout.clone().filter(|_| self.tm.key.map(|k| k.vol == vi).unwrap_or(false));
            let now = self.now_m();
            let geo_key = (gen, self.settings.show_free, self.settings.tm_levels, ppp.to_bits());
            let day = if mode == ColorMode::Age { now / 1440 } else { 0 };
            let shade_key = (mode, key.cleanup_gen, key.excl, day);
            let params = treemap::Params {
                mode,
                now,
                cleanup: self.vols[vi].cleanup.clone(),
                excluded,
                highlight: if self.search.active { self.search.hl.clone() } else { None },
                kind_filter: self.tm.kind_filter,
                iso: key.iso,
                show_free: self.settings.show_free,
                levels: self.settings.tm_levels,
                ppp,
                pal,
            };
            let t2 = t.clone();
            let tx = self.tx.clone();
            let ctx = ui.ctx().clone();
            let dom = self.tm.dom.as_ref().filter(|d| d.0 == vi && d.1 == gen).map(|d| d.2.clone());
            let dom_age = self.tm.dom_age.as_ref().filter(|d| d.0 == vi && d.1 == gen && d.2 == day).map(|d| d.3.clone());
            let kinds = self.tm.kinds.as_ref().filter(|d| d.0 == vi && d.1 == gen).map(|d| d.2.clone());
            let totals = self.tm.totals.as_ref().filter(|d| d.0 == vi && d.1 == gen && d.2 == loc).map(|d| d.3.clone());
            crate::app::spawn_work(tx, ctx, Work::Treemap(key), move || {
                let t0 = std::time::Instant::now();
                let r = treemap::render(&t2, loc, w, h, &params, geo_key, shade_key, reuse, dom, dom_age, kinds, totals);
                let ms = t0.elapsed().as_millis() as u64;
                RENDER_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
                Some(Msg::Treemap(key, r))
            });
        }
        self.tm.render_ms = RENDER_MS.load(std::sync::atomic::Ordering::Relaxed);
        let resp = ui.interact(rect, ui.scope_id().with("treemap"), Sense::click());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, CornerRadius::same(12), pal.treemap_bg);
        let now = ui.input(|i| i.time);
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        // texture (possibly animating)
        let mut drew_anim = false;
        if let Some(a) = &self.tm.anim {
            let tt = ((now - a.start) / a.dur).clamp(0.0, 1.0) as f32;
            let e = 1.0 - (1.0 - tt).powi(3);
            let uv = Rect::from_min_max(a.from_uv.min + (a.to_uv.min - a.from_uv.min) * e, a.from_uv.max + (a.to_uv.max - a.from_uv.max) * e);
            p.image(a.tex.id(), rect, uv, Color32::WHITE);
            drew_anim = true;
            if tt >= 1.0 && self.tm.key.map(|k| k.root == loc).unwrap_or(false) {
                self.tm.anim = None;
            }
        }
        if !drew_anim {
            match &self.tm.tex {
                Some(tex) => {
                    p.image(tex.id(), rect, full, Color32::WHITE);
                }
                None => icons::spinner(&p, Rect::from_center_size(rect.center(), vec2(28.0, 28.0)), pal.accent, now),
            }
        }
        let Some(layout) = self.tm.layout.clone() else {
            return;
        };
        let current = self.tm.key.map(|k| k.vol == vi && k.root == loc && k.gen == gen).unwrap_or(false);
        if !current || drew_anim {
            return;
        }
        let mp = MapPal::new(&pal);
        let sx = rect.width() / layout.w as f32;
        let sy = rect.height() / layout.h as f32;
        let to_screen = |r: &TmRect| Rect::from_min_max(pos2(rect.min.x + r.x0 * sx, rect.min.y + r.y0 * sy), pos2(rect.min.x + r.x1 * sx, rect.min.y + r.y1 * sy));
        // mounted file systems: a frame under the names and off the ones of
        // a tile it lies in (a name it still runs through gets a backing),
        // a tag over everything; no frame where no tag fits to say what it is
        let mut mounts = mounts_in_view(t, &layout, loc, rect, sx, &to_screen);
        let frames = p.add(egui::Shape::Noop);
        let (labels, crumbs) = self.paint_labels(ui, &p, &layout, t, &to_screen);
        let label_rs: Vec<Rect> = labels.iter().map(|l| l.r).collect();
        for m in mounts.iter_mut().filter(|m| !m.inside) {
            let around: Vec<&Painted> = labels.iter().filter(|l| !m.r.expand(1.0).contains_rect(l.tile)).collect();
            m.r = frame_clear_of(m.r, &around.iter().map(|l| l.r).collect::<Vec<_>>());
            for l in around.iter().filter(|l| l.r.intersects(m.r) && !m.r.shrink(4.0).contains_rect(l.r)) {
                p.set(l.back, label_backing(l));
            }
        }
        let tags = self.mount_tags(ui, &mounts, &label_rs, rect);
        let framed: Vec<Mount> = mounts.iter().zip(&tags).filter(|(m, tg)| m.inside || tg.is_some()).map(|(m, _)| m.clone()).collect();
        p.set(frames, self.mount_frames(&framed));
        // where the selection and the node hovered elsewhere are: their tile,
        // their spot inside a folder tile, or what holds them (looked up on change)
        let spot = |slot: &mut Option<LocSlot>, node: u32| -> Option<(Rect, f32, Spot)> {
            let found = match slot {
                Some((g, n, r)) if Arc::ptr_eq(g, &layout.geo) && *n == node => *r,
                _ => {
                    let r = layout.locate(t, node);
                    *slot = Some((layout.geo.clone(), node, r));
                    r
                }
            };
            let (r, how) = found?;
            let rad = if how == Spot::Drawn { layout.find_node(node).map_or(0.0, |i| layout.items[i].rad) * sx } else { (4.0f32).min(r.min_side() * sx / 4.0) };
            let r = to_screen(&r);
            // tiny tiles still get a ring that can be seen
            Some((Rect::from_center_size(r.center(), r.size().max(vec2(8.0, 8.0))), rad, how))
        };
        let sel = self.vols[vi].view.selected.filter(|&s| s != loc);
        let sel_r = sel.and_then(|s| spot(&mut self.tm.sel_loc, s));
        // (the selection has its own marker)
        let ext_n = self.hover_node.filter(|&(hv, hn)| hv == vi && hn != loc && Some(hn) != sel && !resp.hovered()).map(|(_, hn)| hn);
        let ext = ext_n.and_then(|hn| spot(&mut self.tm.spot_loc, hn));
        // the selection: an accent ring; a fainter one around what holds it
        // when it has no rect of its own
        match sel_r {
            Some((r, rad, Spot::Within)) => {
                p.rect_stroke(r, cr(rad), Stroke::new(2.0, with_alpha(pal.accent, 0.6)), StrokeKind::Outside);
            }
            Some((r, rad, _)) => {
                p.rect_stroke(r, cr(rad), Stroke::new(4.0, pal.accent), StrokeKind::Outside);
                p.rect_stroke(r, cr(rad), Stroke::new(2.0, mp.panel), StrokeKind::Outside);
            }
            None => {}
        }
        for (tr, g) in tags.into_iter().flatten() {
            wsl_tag(&p, &pal, tr, g);
        }
        // what the pointer is on in the tree or the sidebar
        match ext {
            Some((r, rad, Spot::Within)) => {
                p.rect_stroke(r, cr(rad), Stroke::new(2.0, with_alpha(mp.ink, 0.5)), StrokeKind::Outside);
            }
            Some((r, rad, _)) => {
                p.rect_filled(r, cr(rad), with_alpha(Color32::WHITE, 0.18));
                p.rect_stroke(r, cr(rad), Stroke::new(4.0, mp.ink), StrokeKind::Outside);
                p.rect_stroke(r, cr(rad), Stroke::new(2.0, mp.panel), StrokeKind::Outside);
            }
            None => {}
        }
        let mut card = None;
        // hover
        if let Some(pos) = resp.hover_pos() {
            let px = (pos.x - rect.min.x) / sx;
            let py = (pos.y - rect.min.y) / sy;
            // a name in a shared header strip stands for its box
            let crumb = crumbs.iter().find(|c| c.r.contains(pos)).map(|c| c.item);
            if let Some(idx) = crumb.or_else(|| layout.hit(px, py)) {
                let path = layout.path_to(idx);
                let it = layout.items[idx];
                let sel = self.vols[vi].view.selected;
                // the selection is this folder tile, or inside it under the pointer:
                // a click goes on down from it (with children) or stays
                let sel_here = sel.filter(|&s| {
                    it.tile == Tile::Folder
                        && (s == it.node || matches!(&self.tm.sel_loc, Some((g, n, Some((lr, Spot::Inside)))) if Arc::ptr_eq(g, &layout.geo) && *n == s && lr.contains(px, py)))
                });
                // the gaps between the boxes are the location itself: nothing to point at
                if idx != 0 {
                    let r = to_screen(&it.r);
                    p.rect_filled(r, cr(it.rad * sx), with_alpha(Color32::WHITE, 0.10));
                    p.rect_stroke(r, cr(it.rad * sx), Stroke::new(2.0, mp.ink), StrokeKind::Inside);
                    if path.len() > 2 || it.tile == Tile::Rest {
                        // the top-level box it is in
                        let top = layout.items[path[1]];
                        if path[1] != idx {
                            let a = if pal.dark { 0.45 } else { 0.30 };
                            p.rect_stroke(to_screen(&top.r), cr(top.rad * sx), Stroke::new(1.5, with_alpha(mp.ink, a)), StrokeKind::Outside);
                        }
                    }
                    card = Some((idx, r, pos, path.clone(), sel_here.map(|s| t.node(s).child_count > 0)));
                }
                // the nodes under the pointer, also inside folder tiles (clicks only: it walks children)
                let chain = if idx != 0 && (resp.clicked() || resp.secondary_clicked()) { layout.chain_from(t, idx, px, py) } else { Vec::new() };
                if resp.clicked() {
                    // first click picks the item at this level, each further click one level deeper;
                    // a double-click picks the item right under the pointer and does not zoom
                    // (Enter, the tree and the wheel do); its first click only revealed an ancestor
                    if let Some(pick) = treemap::click_pick(&chain, sel, resp.double_clicked()) {
                        self.acts.push(Act::Select(vi, pick, true));
                    }
                }
                let scroll: f32 = ui.input(|i| {
                    i.events
                        .iter()
                        .map(|e| match e {
                            egui::Event::MouseWheel { delta, unit, .. } => match unit {
                                egui::MouseWheelUnit::Line | egui::MouseWheelUnit::Page => delta.y * 40.0,
                                egui::MouseWheelUnit::Point => delta.y,
                            },
                            _ => 0.0,
                        })
                        .sum()
                });
                let cool = now - self.tm.last_wheel > 0.25;
                if scroll.abs() > 8.0 && cool {
                    self.tm.last_wheel = now;
                }
                if scroll > 8.0 && cool && path.len() > 1 {
                    let target = layout.items[path[1]];
                    if matches!(target.tile, Tile::Panel | Tile::Folder) && t.node(target.node).child_count > 0 {
                        let uv = Rect::from_min_max(
                            pos2(target.r.x0 / layout.w as f32, target.r.y0 / layout.h as f32),
                            pos2(target.r.x1 / layout.w as f32, target.r.y1 / layout.h as f32),
                        );
                        self.acts.push(Act::Zoom(vi, target.node, Some(uv)));
                    }
                } else if scroll < -8.0 && cool {
                    self.acts.push(Act::ZoomOut);
                }
                if resp.secondary_clicked() {
                    // the tile under the pointer (a "+N more": its folder), or what a
                    // click selected inside it; the location between the boxes
                    let drawn = if idx == 0 { loc } else { it.node };
                    let depth = |n: u32| chain.iter().position(|&c| c == n);
                    let node = sel.filter(|&s| depth(s).is_some_and(|ds| depth(drawn).is_none_or(|dd| ds > dd))).unwrap_or(drawn);
                    self.tm.menu_node = Some((vi, gen, node));
                }
            }
        }
        // names of the selection and the node pointed at elsewhere, over the
        // rings, unless their own label shows the whole name already (the
        // selection's over other names if it must; the second off the first,
        // without room it goes, its ring stays)
        let named = |n: u32| layout.find_node(n).is_some_and(|i| labels.iter().any(|l| l.item == i && l.full) || crumbs.iter().any(|c| c.item == i && c.full));
        let mut taken = label_rs.clone();
        if let (Some(n), Some((r, _, _))) = (sel.filter(|&n| !named(n)), sel_r) {
            taken.extend(self.marker_pill(ui, &p, rect, r, t, n, (pal.accent, pal.accent_text), &label_rs, true));
        }
        if let (Some(n), Some((r, _, _))) = (ext_n.filter(|&n| !named(n)), ext) {
            self.marker_pill(ui, &p, rect, r, t, n, (mp.ink, pal.bg), &taken, false);
        }
        if let Some((idx, tile, pos, path, deeper)) = card.filter(|_| !egui::Popup::is_any_open(ui.ctx())) {
            if let Some(c) = self.tm_card(ui, t, &layout, idx, &path, loc, deeper) {
                self.paint_card(ui, &c, tile, rect, pos);
            }
        }
        // the menu stays open while the pointer is on it, off the treemap
        if let Some((mv, mg, node)) = self.tm.menu_node {
            if mv == vi && mg == gen {
                resp.context_menu(|ui| self.node_menu(ui, vi, t, node));
            }
        }
    }

    /// Names and sizes in the box headers and on the tiles with room for
    /// them; returns where they went, and where the names of boxes that
    /// share a header strip went in it (see `Geo::crumbs`).
    fn paint_labels(&self, ui: &Ui, p: &egui::Painter, layout: &treemap::Layout, t: &Tree, to_screen: &dyn Fn(&TmRect) -> Rect) -> (Vec<Painted>, Vec<Crumb>) {
        let pal = self.pal;
        let mp = MapPal::new(&pal);
        let mut drawn = Vec::with_capacity(layout.labels.len());
        let mut crumbs = Vec::new();
        for l in &layout.labels {
            let i = l.item as usize;
            let Some(it) = layout.items.get(i) else {
                continue;
            };
            let r = to_screen(&it.r);
            let container = t.node(it.node).flags & flags::CONTAINER != 0;
            let fill = layout.fill.get(i).copied().unwrap_or(pal.treemap_bg);
            let dimmed = layout.dim.get(i).copied().unwrap_or(false);
            // what the tile shows under its name: a dimmed one is mostly what it lies on
            let shown = if dimmed { mix(layout.fill.get(it.parent as usize).copied().unwrap_or(mp.well), fill, treemap::dim_alpha(pal.dark)) } else { fill };
            // under the text: a backing where the name crosses other colours or a frame
            let back = p.add(egui::Shape::Noop);
            if l.head {
                // header strip of a box: its name and the boxes that are all of it
                // ("Steam › steamapps › common"), then its size
                let d1 = it.depth <= 1;
                let fs = match it.depth {
                    0 | 1 => 12.5,
                    2 => 11.0,
                    _ => 10.5,
                };
                let head = to_screen(&TmRect { y1: it.r.y0 + it.head, ..it.r });
                let cy = head.center().y;
                let mut x = r.min.x + if d1 { 9.0 } else { 7.0 };
                let sg = ui.fonts_mut(|f| f.layout_no_wrap(fmt::size(it.bytes), font(fs), pal.text3));
                let icon_w = if container { 18.0 } else { 0.0 };
                let end = r.max.x - 8.0;
                let with_size = end - x - icon_w - sg.size().x - 8.0 >= 36.0;
                let names_end = if with_size { end - sg.size().x - 8.0 } else { end };
                let sep = ui.fonts_mut(|f| f.layout_no_wrap(" › ".to_string(), font(fs), pal.text3));
                let chain = std::iter::once(i).chain(layout.crumbs.get(&(i as u32)).into_iter().flatten().map(|&c| c as usize));
                let mut full = true;
                for (k, ci) in chain.enumerate() {
                    let cn = layout.items[ci].node;
                    let disk = t.node(cn).flags & flags::CONTAINER != 0;
                    let iw = if disk { 18.0 } else { 0.0 };
                    let x0 = x;
                    if k > 0 {
                        // a further name only where a few letters of it fit
                        if names_end - x - sep.size().x - iw < 30.0 {
                            break;
                        }
                        p.galley(pos2(x, cy - sep.size().y / 2.0), sep.clone(), pal.text3);
                        x += sep.size().x;
                    }
                    if disk {
                        icons::paint(p, Rect::from_min_size(pos2(x, cy - 7.0), vec2(14.0, 14.0)), Icon::Penguin, pal.text2);
                        x += 18.0;
                    }
                    let ng = widgets::galley_trunc(ui, &display_name(t, cn), font_semi(fs), pal.text, (names_end - x).max(0.0));
                    let whole = !ng.elided;
                    let nw = ng.size().x;
                    p.galley(pos2(x, cy - ng.size().y / 2.0), ng, pal.text);
                    x += nw;
                    if k == 0 {
                        full = whole;
                    } else {
                        crumbs.push(Crumb { r: Rect::from_min_max(pos2(x0, head.min.y), pos2(x + 2.0, head.max.y)), item: ci, full: whole });
                    }
                    if !whole {
                        break;
                    }
                }
                if with_size {
                    p.galley(pos2(x + 8.0, cy - sg.size().y / 2.0), sg.clone(), pal.text3);
                    x += 8.0 + sg.size().x;
                }
                drawn.push(Painted { r: Rect::from_min_max(pos2(r.min.x, head.min.y), pos2(x + 4.0, head.max.y)), item: i, tile: r, full, fill: shown, back });
                continue;
            }
            let (lx, ly) = if l.big { (9.0, 8.0) } else { (6.0, 5.0) };
            // dark ink or white, whichever reads better on the tile
            let (ink, cr_) = ink_on(fill, mp.text_dark);
            let ink = with_alpha(ink, if dimmed { 0.35 } else { 1.0 });
            let strong = l.big || matches!(it.tile, Tile::Folder | Tile::Rest);
            let name_font = match (strong, l.big) {
                (_, true) => font_semi(12.5),
                (true, false) => font_semi(11.0),
                _ => font(11.0),
            };
            let mut x = r.min.x + lx;
            let y = r.min.y + ly;
            let icon = (it.tile == Tile::Folder).then(|| Rect::from_min_size(pos2(x, y + 1.0), vec2(12.0, 12.0)));
            if icon.is_some() {
                x += 16.0;
            }
            let name = if it.tile == Tile::Rest { format!("+{} more", fmt::count(it.n as u64)) } else { display_name(t, it.node) };
            let ng = widgets::galley_trunc(ui, &name, name_font, ink, r.max.x - lx - x);
            let mut lr = Rect::from_min_size(pos2(r.min.x + lx, y), vec2(x - r.min.x - lx + ng.size().x, ng.size().y));
            let (gh, full) = (ng.size().y, !ng.elided);
            // the size is fainter only where the contrast has room for it
            let sub = l.sub.then(|| {
                let a = if cr_ >= 7.0 { 0.72 } else { 1.0 };
                let sg = widgets::galley_trunc(ui, &fmt::size(it.bytes), font(if l.big { 12.0 } else { 10.5 }), with_alpha(ink, a * ink.a() as f32 / 255.0), r.width() - 2.0 * lx);
                let sy = y + gh + if l.big { 2.0 } else { 0.0 };
                lr = lr.union(Rect::from_min_size(pos2(r.min.x + lx, sy), sg.size()));
                (sy, sg)
            });
            let painted = Painted { r: lr, item: i, tile: r, full, fill: shown, back };
            if layout.patches.get(&(i as u32)).is_some_and(|v| v.iter().any(|q| to_screen(q).intersects(lr.expand(1.0)))) {
                p.set(back, label_backing(&painted));
            }
            if let Some(ic) = icon {
                icons::paint(p, ic, if container { Icon::Disk } else { Icon::Folder }, with_alpha(ink, 0.7 * if dimmed { 0.35 } else { 1.0 }));
            }
            p.galley(pos2(x, y), ng, ink);
            if let Some((sy, sg)) = sub {
                p.galley(pos2(r.min.x + lx, sy), sg, ink);
            }
            drawn.push(painted);
        }
        (drawn, crumbs)
    }

    /// Frames of mounted file systems (see `mounts_in_view`): a dark edge,
    /// a faint rounded line and dashes on its straight edges.
    fn mount_frames(&self, mounts: &[Mount]) -> egui::Shape {
        let pal = self.pal;
        let col = mount_color(&pal);
        let mut out = Vec::new();
        for m in mounts {
            let (r, rad) = (m.r, m.rad);
            out.push(egui::Shape::rect_stroke(r, cr(rad), Stroke::new(3.0, Color32::from_black_alpha(if pal.dark { 150 } else { 70 })), StrokeKind::Inside));
            let q = r.shrink(1.5);
            let rr = rad.min(q.width() / 2.0).min(q.height() / 2.0).max(0.0);
            out.push(egui::Shape::rect_stroke(q, cr(rr), Stroke::new(1.5, with_alpha(col, 0.45)), StrokeKind::Middle));
            for e in [
                [pos2(q.min.x + rr, q.min.y), pos2(q.max.x - rr, q.min.y)],
                [pos2(q.max.x, q.min.y + rr), pos2(q.max.x, q.max.y - rr)],
                [pos2(q.max.x - rr, q.max.y), pos2(q.min.x + rr, q.max.y)],
                [pos2(q.min.x, q.max.y - rr), pos2(q.min.x, q.min.y + rr)],
            ] {
                out.extend(egui::Shape::dashed_line(&e, Stroke::new(2.0, col), 8.0, 5.0));
            }
        }
        egui::Shape::Vec(out)
    }

    /// Distro tags for the mount frames, per mount: in the box's header
    /// beside its name, else clear of the labels; the distro alone where
    /// "WSL · " does not fit, then over the frame's edge (kept on `map`)
    /// before its name would be cut; just the penguin in a frame too small
    /// for that; none inside one (the map header has it) or where not even
    /// that fits.
    fn mount_tags(&self, ui: &Ui, mounts: &[Mount], labels: &[Rect], map: Rect) -> Vec<Option<(Rect, Option<Arc<egui::Galley>>)>> {
        let pal = self.pal;
        mounts
            .iter()
            .map(|m| {
                if m.inside {
                    return None;
                }
                let h = if m.head > 0.0 { (m.head - 4.0).clamp(14.0, 22.0) } else { 22.0 };
                let fs = if h < 20.0 { 10.5 } else { 11.5 };
                let lay = |s: String| ui.fonts_mut(|f| f.layout_no_wrap(s, font_semi(fs), pal.text));
                let pill = |g: &Arc<egui::Galley>| vec2(g.size().x + 18.0 + wsl_icon(h), h);
                let (full, short) = (lay(format!("WSL · {}", m.distro)), lay(m.distro.clone()));
                for g in [&full, &short] {
                    if let Some(tr) = mount_tag_at(m.r, m.head, pill(g), labels) {
                        return Some((tr, Some(g.clone())));
                    }
                }
                if m.r.width() >= 40.0 && m.r.height() >= h + 12.0 {
                    if let Some(tr) = mount_tag_over(m.r, m.head, pill(&short), map) {
                        return Some((tr, Some(short)));
                    }
                }
                mount_tag_at(m.r, m.head, vec2(h, h), labels).map(|tr| (tr, None))
            })
            .collect()
    }

    /// The hover card of item `idx` (`path`: its items from item 0), built
    /// once per tile, picture, selection and analysis, and whether the
    /// selection is under the pointer in it (`deeper`, see `card_hint`).
    #[allow(clippy::too_many_arguments)]
    fn tm_card(&mut self, ui: &Ui, t: &Tree, layout: &treemap::Layout, idx: usize, path: &[usize], loc: u32, deeper: Option<bool>) -> Option<Arc<CardData>> {
        let vi = self.cur;
        let pic = self.tm.key?;
        let (excl_hash, excluded) = self.excluded_nodes(vi, t);
        let key = (pic, idx, self.vols[vi].view.selected, self.vols[vi].analysis_seq, excl_hash, deeper.is_some());
        if let Some(c) = self.tm.card.as_ref().filter(|c| c.0 == key) {
            return Some(c.1.clone());
        }
        let c = Arc::new(self.build_card(ui, t, layout, idx, path, loc, &excluded, deeper));
        self.tm.card = Some((key, c.clone()));
        Some(c)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_card(&self, ui: &Ui, t: &Tree, layout: &treemap::Layout, idx: usize, path: &[usize], loc: u32, excluded: &FxHashSet<u32>, deeper: Option<bool>) -> CardData {
        let pal = self.pal;
        let vi = self.cur;
        let it = layout.items[idx];
        let node = it.node;
        let nd = t.node(node);
        let mode = layout.shade_key.0;
        let now = self.now_m();
        let gen = self.vols[vi].gen;
        let rest = it.tile == Tile::Rest;
        // free, unaccounted, slack and metadata: no files of their own
        let pseudo = !rest && nd.flags & flags::VIRTUAL != 0 && nd.child_count == 0;
        let free = pseudo && nd.flags & flags::FREE != 0;
        // what the tile holds, by class of the colouring shown
        let dom = self.tm.dom.as_ref().filter(|d| d.0 == vi && d.1 == gen).map(|d| d.2.clone());
        let dom_age = self.tm.dom_age.as_ref().filter(|d| d.0 == vi && d.1 == gen).map(|d| d.3.clone());
        let flagged = self.vols[vi].cleanup.clone();
        let comp = match (&dom, mode) {
            (None, _) => Vec::new(),
            (Some(_), ColorMode::Age) if dom_age.is_none() => Vec::new(),
            (Some(d), _) => {
                let lens = match mode {
                    ColorMode::Type => Lens::Type { dom: d },
                    ColorMode::Age => Lens::Age { dom: d, dom_age: dom_age.as_deref().map_or(&[][..], |v| &v[..]) },
                    ColorMode::Cleanup => Lens::Cleanup { dom: d, flagged: &flagged, excluded },
                };
                strata_core::treemap::composition(t, &layout.geo, &layout.shade, &lens, idx, 256, 20_000)
            }
        };
        let tile_class = layout.shade.class.get(idx).copied().filter(|&c| c != strata_core::treemap::NO_CLASS);
        let total = comp.iter().map(|e| e.1).sum::<u64>().max(1);
        // in mark colours: the greys' fills would fade into the card
        let mut segs: Vec<(Color32, f32)> =
            comp.iter().filter(|e| e.1 as f64 / total as f64 >= 0.004).map(|&(c, b)| (lens_mark(mode, c, pal.dark), b as f32 / total as f32)).collect();
        let class = if it.tile == Tile::File { tile_class.or(card_class(None, &comp)) } else { card_class(tile_class, &comp) };
        let mut swatch = lens_mark(mode, class.unwrap_or(strata_core::treemap::NO_CLASS), pal.dark);
        let cat = if pseudo {
            let a = self.vols[vi].analysis.clone().unwrap_or_default();
            if free {
                "Unallocated".to_string()
            } else {
                strata_core::insights::explain(t, node, &a).map_or_else(|| display_name(t, node), |e| e.title)
            }
        } else {
            match (it.tile, class) {
                (Tile::File, Some(c)) => lens_label(mode, c).to_string(),
                (Tile::File, None) => t.kind(node).label().to_string(),
                (_, Some(c)) => mostly(mode, c),
                (_, None) => "Folder".to_string(),
            }
        };
        if it.tile == Tile::Space {
            // hatched on the map: no colour class, nothing to break down
            swatch = MapPal::new(&pal).hatch_line;
            segs.clear();
        }
        // name, and where it is
        let iw = CARD_W - 2.0 * CARD_PAD;
        let pfont = font(11.5);
        let name = if rest { fmt::count_of(it.n as u64, "smaller item", "smaller items") } else { display_name(t, node) };
        let path_s = if rest {
            format!("in {}", t.path(node))
        } else if free {
            "Not used by any file".to_string()
        } else {
            t.parent(node).map(|p| t.path(p)).unwrap_or_default()
        };
        let path_s = widgets::middle_ellipsis(ui, &path_s, &pfont, iw);
        let loc_label = if loc == t.root { t.info.label.clone() } else { loc_name(t, loc) };
        let share = (!free).then(|| format!("{} of {}", pct_text(it.bytes, t.node(loc).alloc), loc_label));
        let cols: Vec<(&'static str, String)> = if pseudo {
            Vec::new()
        } else if rest {
            vec![("Files", fmt::count(it.files as u64)), ("Modified", fmt::age(it.mtime, now))]
        } else if nd.is_dir() || nd.child_count > 0 {
            vec![("Files", fmt::count(loc_size(t, node).1)), ("Modified", fmt::age(nd.mtime, now))]
        } else {
            vec![("Type", t.kind(node).label().to_string()), ("Modified", fmt::age(nd.mtime, now))]
        };
        // excluded wins over any flag, as in the colouring and the cleanup
        let excl = std::iter::once(node).chain(t.ancestors(node)).any(|a| excluded.contains(&a));
        let pills = if excl {
            vec![("Excluded from insights".to_string(), pal.text3)]
        } else {
            self.cleanup_safety(t, node).map(|s| (s.label().to_string(), pal.safety(s))).into_iter().collect()
        };
        let extra = if rest || it.tile == Tile::Space { Vec::new() } else { self.card_extra(t, node) };
        let extra = extra.into_iter().map(|(s, f, c)| (widgets::middle_ellipsis(ui, &s, &f, iw), f, c)).collect();
        // what a click and the wheel do here
        let chain: Vec<u32> = path[1..].iter().filter(|&&j| layout.items[j].tile != Tile::Rest).map(|&j| layout.items[j].node).collect();
        let sel = self.vols[vi].view.selected;
        let zoom = path.get(1).map(|&j| layout.items[j]).filter(|z| matches!(z.tile, Tile::Panel | Tile::Folder) && t.node(z.node).child_count > 0).map(|z| z.node);
        // lines that fit the card, a long name cut in its middle rather than the line at its end
        let (hfont, hw) = (font(11.5), CARD_W - 2.0 * CARD_PAD - 19.0);
        let width = |s: &str| ui.fonts_mut(|f| f.layout_no_wrap(s.to_string(), hfont.clone(), pal.text3).size().x);
        let hint = card_hint(&chain, sel, deeper, zoom, |n| display_name(t, n), |s| width(s) <= hw);
        let hint = hint.into_iter().map(|h| if width(&h) <= hw { h } else { widgets::middle_ellipsis(ui, &h, &hfont, hw) }).collect();
        CardData { swatch, cat, name, path: path_s, size: fmt::size(it.bytes), share, segs, cols, pills, extra, hint }
    }

    /// Extra lines for the hover card of `node` (text, font, colour), under
    /// its pills; each is cut in the middle to the card's width.
    fn card_extra(&self, t: &Tree, node: u32) -> Vec<(String, egui::FontId, Color32)> {
        let pal = self.pal;
        let mut lines = Vec::new();
        // a duplicate, or inside a duplicate folder: where else it is (paths keep their distinguishing end)
        if let Some(c) = self.vol().and_then(|v| v.dupes.as_deref()).and_then(|d| strata_core::dupes::copy_lines(t, d, node, 4)) {
            lines.push((c.header, font(12.0), pal.text2));
            for p in &c.paths {
                lines.push((self.short_path(self.cur, p), font(11.5), pal.text3));
            }
            if c.more > 0 {
                lines.push((format!("+{} more", c.more), font(11.5), pal.text3));
            }
        }
        lines
    }

    /// Paints the hover card next to `tile` (both in points) inside `map`,
    /// clear of the pointer.
    fn paint_card(&self, ui: &Ui, c: &CardData, tile: Rect, map: Rect, ptr: egui::Pos2) {
        let pal = self.pal;
        let iw = CARD_W - 2.0 * CARD_PAD;
        let lay = |s: &str, f: egui::FontId, col: Color32| ui.fonts_mut(|fo| fo.layout_no_wrap(s.to_string(), f, col));
        let cat = widgets::galley_trunc(ui, &c.cat, font(11.5), pal.text3, iw - 17.0);
        let name = widgets::galley_trunc(ui, &c.name, font_semi(14.5), pal.text, iw);
        let path = (!c.path.is_empty()).then(|| lay(&c.path, font(11.5), pal.text3));
        let size = lay(&c.size, font_semi(23.0), pal.text);
        let share = c.share.as_ref().map(|s| widgets::galley_trunc(ui, s, font(12.0), pal.text3, iw - size.size().x - 8.0));
        let colw = (iw - 10.0) / 2.0;
        let cols: Vec<_> =
            c.cols.iter().map(|(l, v)| (widgets::galley_trunc(ui, l, font(11.5), pal.text3, colw), widgets::galley_trunc(ui, v, font(11.5), pal.text, colw))).collect();
        let pills: Vec<_> = c.pills.iter().map(|(s, col)| (lay(s, font_semi(11.5), *col), *col)).collect();
        let extra: Vec<_> = c.extra.iter().map(|(s, f, col)| lay(s, f.clone(), *col)).collect();
        let hint: Vec<_> = c.hint.iter().map(|s| lay(s, font(11.5), pal.text3)).collect();
        // height from the rows
        let mut h = CARD_PAD_T + cat.size().y.max(10.0) + CARD_GAP + name.size().y + path.as_ref().map_or(0.0, |g| 2.0 + g.size().y) + CARD_GAP + size.size().y;
        if !c.segs.is_empty() {
            h += CARD_GAP + 6.0;
        }
        if let Some((l, v)) = cols.first() {
            h += CARD_GAP + l.size().y + 1.0 + v.size().y;
        }
        if !pills.is_empty() {
            h += CARD_GAP + 22.0;
        }
        if !extra.is_empty() {
            h += CARD_GAP + extra.iter().map(|g| g.size().y + 2.0).sum::<f32>() - 2.0;
        }
        h += 2.0 * CARD_GAP + 1.0 + hint.iter().map(|g| g.size().y + 2.0).sum::<f32>() - 2.0 + CARD_PAD_B;
        let size_v = vec2(CARD_W, h.round());
        let r = Rect::from_min_size(card_at(tile, map, ui.ctx().content_rect(), size_v, ptr), size_v);
        let p = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("tm-card")));
        p.add(ui.style().visuals.popup_shadow.as_shape(r, CornerRadius::same(12)));
        p.rect(r, CornerRadius::same(12), pal.raised, Stroke::new(1.0, pal.border), StrokeKind::Inside);
        let x = r.min.x + CARD_PAD;
        let mut y = r.min.y + CARD_PAD_T;
        // what it mostly holds
        let ch = cat.size().y.max(10.0);
        p.rect(Rect::from_min_size(pos2(x, y + ch / 2.0 - 5.0), vec2(10.0, 10.0)), CornerRadius::same(3), c.swatch, swatch_edge(c.swatch, &pal), StrokeKind::Inside);
        p.galley(pos2(x + 17.0, y + ch / 2.0 - cat.size().y / 2.0), cat, pal.text3);
        y += ch + CARD_GAP;
        // name and place
        let nh = name.size().y;
        p.galley(pos2(x, y), name, pal.text);
        y += nh;
        if let Some(g) = path {
            let gh = g.size().y;
            p.galley(pos2(x, y + 2.0), g, pal.text3);
            y += 2.0 + gh;
        }
        y += CARD_GAP;
        // size and share of the location, on one baseline
        let (sw, sh) = (size.size().x, size.size().y);
        p.galley(pos2(x, y), size, pal.text);
        if let Some(g) = share {
            p.galley(pos2(x + sw + 8.0, y + sh - g.size().y - 3.0), g, pal.text3);
        }
        y += sh;
        // composition bar
        if !c.segs.is_empty() {
            y += CARD_GAP;
            let bar = Rect::from_min_size(pos2(x, y), vec2(iw, 6.0));
            p.rect_filled(bar, CornerRadius::same(3), pal.bar_bg);
            let segs = bar_segments(&c.segs, iw, 2.0);
            let k = segs.len();
            for (i, (sx, w, col)) in segs.into_iter().enumerate() {
                // only the bar's own ends are round
                let (l, r_) = (if i == 0 { 3 } else { 0 }, if i + 1 == k { 3 } else { 0 });
                p.rect_filled(Rect::from_min_size(pos2(x + sx, y), vec2(w, 6.0)), CornerRadius { nw: l, sw: l, ne: r_, se: r_ }, col);
            }
            y += 6.0;
        }
        // files or type, and age
        if !cols.is_empty() {
            y += CARD_GAP;
            let mut rh = 0.0f32;
            for (i, (l, v)) in cols.into_iter().enumerate() {
                let cx = x + i as f32 * (colw + 10.0);
                let lh = l.size().y;
                rh = rh.max(lh + 1.0 + v.size().y);
                p.galley(pos2(cx, y), l, pal.text3);
                p.galley(pos2(cx, y + lh + 1.0), v, pal.text);
            }
            y += rh;
        }
        // safety or exclusion
        if !pills.is_empty() {
            y += CARD_GAP;
            let mut px = x;
            for (g, col) in pills {
                let pr = Rect::from_min_size(pos2(px, y), vec2(g.size().x + 9.0 + 6.0 + 6.0 + 9.0, 22.0));
                p.rect_filled(pr, CornerRadius::same(11), with_alpha(col, if pal.dark { 0.18 } else { 0.12 }));
                p.circle_filled(pos2(pr.min.x + 12.0, pr.center().y), 3.0, col);
                p.galley(pos2(pr.min.x + 21.0, pr.center().y - g.size().y / 2.0), g, col);
                px = pr.max.x + 6.0;
            }
            y += 22.0;
        }
        if !extra.is_empty() {
            y += CARD_GAP;
            for g in extra {
                let gh = g.size().y;
                p.galley(pos2(x, y), g, pal.text);
                y += gh + 2.0;
            }
            y -= 2.0;
        }
        // what a click and the wheel do
        y += CARD_GAP;
        p.hline(x..=r.max.x - CARD_PAD, y, Stroke::new(1.0, pal.border_soft));
        y += 1.0 + CARD_GAP;
        for (i, g) in hint.into_iter().enumerate() {
            let hh = g.size().y;
            if i == 0 {
                icons::paint(&p, Rect::from_min_size(pos2(x, y + hh / 2.0 - 6.5), vec2(13.0, 13.0)), Icon::Search, pal.text3);
            }
            p.galley(pos2(x + 19.0, y), g, pal.text3);
            y += hh + 2.0;
        }
    }

    /// Name and size of a marked node in a pill by its ring `r`, inside `map`
    /// and off the names and pills painted there (see `pill_at`; over them
    /// if nothing is clear and `force`); `(bg, fg)` colours. Returns where
    /// it went.
    #[allow(clippy::too_many_arguments)]
    fn marker_pill(&self, ui: &Ui, p: &egui::Painter, map: Rect, r: Rect, t: &Tree, n: u32, (bg, fg): (Color32, Color32), labels: &[Rect], force: bool) -> Option<Rect> {
        let sg = ui.fonts_mut(|f| f.layout_no_wrap(fmt::size(t.node(n).alloc), font(11.5), with_alpha(fg, 0.8)));
        let ng = widgets::galley_trunc(ui, &display_name(t, n), font_semi(11.5), fg, (260.0 - 22.0 - sg.size().x).max(40.0));
        let size = vec2(8.0 + ng.size().x + 6.0 + sg.size().x + 8.0, 22.0);
        let at = pill_at(r, map, size, labels, force)?;
        let pr = Rect::from_min_size(at, size);
        p.add(egui::Shadow { offset: [0, 3], blur: 10, spread: 0, color: Color32::from_black_alpha(if self.pal.dark { 110 } else { 50 }) }.as_shape(pr, CornerRadius::same(6)));
        p.rect_filled(pr, CornerRadius::same(6), bg);
        let nw = ng.size().x;
        p.galley(pos2(pr.min.x + 8.0, pr.center().y - ng.size().y / 2.0), ng, fg);
        p.galley(pos2(pr.min.x + 8.0 + nw + 6.0, pr.center().y - sg.size().y / 2.0), sg, fg);
        Some(pr)
    }

    pub(crate) fn cleanup_safety(&self, t: &Tree, node: u32) -> Option<strata_core::insights::Safety> {
        let v = self.vol()?;
        let mut cur = Some(node);
        while let Some(c) = cur {
            if let Some(s) = v.cleanup.get(&c) {
                return Some(*s);
            }
            cur = t.parent(c);
        }
        None
    }
}

static RENDER_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub struct Cols {
    pub w: f32,
    pub bar_x: f32,
    pub bar_w: f32,
    pub pct_x1: f32,
    pub size_x1: f32,
    pub files_x1: f32,
    pub mod_x1: f32,
}

impl Cols {
    /// Columns drop out from the right as the table gets narrow:
    /// Modified, then Files, then the bar.
    pub fn new(x0: f32, w: f32) -> Cols {
        let mod_w = if w >= 700.0 { 64.0 } else { 0.0 };
        let files_w = if w >= 600.0 { 84.0 } else { 0.0 };
        let size_w = 84.0;
        let pct_w = if w >= 480.0 { 42.0 } else { 0.0 };
        let bar_w = if w >= 480.0 { 84.0 } else { 0.0 };
        let mod_x1 = x0 + w - 6.0;
        let files_x1 = mod_x1 - mod_w;
        let size_x1 = files_x1 - files_w;
        let pct_x1 = size_x1 - size_w;
        let bar_x = pct_x1 - pct_w - bar_w;
        Cols { w, bar_x, bar_w, pct_x1, size_x1, files_x1, mod_x1 }
    }
}

/// What a folded row holds: "12 folders under 1 MB · 340 files".
fn fold_detail(s: &crate::fold::Sum, f: crate::fold::Fold) -> String {
    let mut parts = Vec::new();
    if s.dirs > 0 {
        parts.push(format!("{} under {}", fmt::count_of(s.dirs as u64, "folder", "folders"), fmt::size(f.min_dir)));
    }
    if s.files > 0 {
        parts.push(fmt::count_of(s.files as u64, "file", "files"));
    }
    parts.join(" · ")
}

pub fn display_name(t: &Tree, n: u32) -> String {
    let nd = t.node(n);
    if n == t.root {
        if t.info.linux || t.info.fs.is_empty() {
            return t.info.label.clone();
        }
        return format!("{} ({})", t.info.label, t.info.fs);
    }
    if nd.flags & flags::FS_ROOT != 0 && nd.flags & flags::LINUX != 0 {
        if let Some(g) = t.graft_of(n) {
            return format!("{}  /", g.distro);
        }
    }
    t.name(n).to_string()
}

/// Short name of a location for the breadcrumb and the map header: the
/// drive's label, "<distro> /" for a WSL file system, else the name.
fn loc_name(t: &Tree, n: u32) -> String {
    let nd = t.node(n);
    if n == t.root {
        t.info.label.clone()
    } else if nd.flags & flags::FS_ROOT != 0 && nd.flags & flags::LINUX != 0 {
        t.graft_of(n).map(|g| format!("{} /", g.distro)).unwrap_or_else(|| "/".into())
    } else {
        t.name(n).to_string()
    }
}

/// The node the address bar shows: the location after Back, Forward, Up or
/// a zoom, else the selection, else the location.
pub(crate) fn address_node(t: &Tree, v: &View) -> u32 {
    if v.addr_loc {
        return v.location;
    }
    v.selected.filter(|&n| (n as usize) < t.nodes.len() && t.node(n).flags & flags::DELETED == 0).unwrap_or(v.location)
}

/// The node a path typed in the address bar names: in volume `cur`, else,
/// for an absolute path, in another scanned one (a relative path is taken
/// from `cur`'s root only). Quotes around it and spaces are ignored.
fn resolve_address(vols: &[Volume], cur: usize, text: &str) -> Option<(usize, u32)> {
    let p = text.trim().trim_matches('"').trim();
    if p.is_empty() {
        return None;
    }
    let others = if is_absolute(p) { vols.len() } else { 0 };
    let order = std::iter::once(cur).chain((0..others).filter(|&i| i != cur));
    order.filter_map(|i| Some((i, vols.get(i)?.tree.as_ref()?))).find_map(|(i, t)| t.resolve(p).filter(|&n| t.node(n).flags & flags::DELETED == 0).map(|n| (i, n)))
}

/// A path that names its drive or share: "C:\\…", "\\\\server\\…", "//…" or "/…".
fn is_absolute(p: &str) -> bool {
    let b = p.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || p.starts_with(['\\', '/'])
}

/// Size on disk and file count of a location; a virtual disk counts the
/// files of the file system inside it.
fn loc_size(t: &Tree, n: u32) -> (u64, u64) {
    let nd = t.node(n);
    let files = if nd.flags & flags::CONTAINER != 0 { t.children(n).iter().map(|&c| t.node(c).files as u64).sum() } else { nd.files as u64 };
    (nd.alloc, files)
}

/// The class of colouring `mode` shown alone: the one pinned in it, else
/// the one under the pointer in the legend. None in the Type colouring
/// while a type filter (its pin) is on: the picture applies that by itself.
fn effective_iso(mode: ColorMode, kind_filter: Option<Kind>, pin: Option<(ColorMode, u8)>, hover: Option<u8>) -> Option<u8> {
    if mode == ColorMode::Type && kind_filter.is_some() {
        return None;
    }
    pin.filter(|p| p.0 == mode).map(|p| p.1).or(hover)
}

/// Folders excluded from insights (`paths`) as nodes of `t`: each one in
/// it, and its root when one holds the whole scan (a folder scan inside an
/// excluded folder), matched as insights match them: case aside, at a
/// separator.
fn excluded_set(t: &Tree, paths: &[String]) -> FxHashSet<u32> {
    let rp = t.info.root_path.as_str();
    let mut set = FxHashSet::default();
    for p in paths.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        if let Some(n) = t.resolve(p) {
            set.insert(n);
            continue;
        }
        let e = p.trim_end_matches(['\\', '/']);
        let holds = !e.is_empty() && rp.get(..e.len()).is_some_and(|h| h.eq_ignore_ascii_case(e)) && rp[e.len()..].chars().next().is_none_or(|c| c == '\\' || c == '/');
        if holds {
            set.insert(t.root);
        }
    }
    set
}

/// The WSL file system the location is in (or the disk holding it).
fn graft_around(t: &Tree, loc: u32) -> Option<&strata_core::tree::Graft> {
    t.grafts.iter().find(|g| (g.container as usize) < t.nodes.len() && t.node(g.container).flags & flags::DELETED == 0 && t.is_ancestor(g.container, loc))
}

/// What fits beside the location's name in the map header's `avail`
/// points: (size, WSL tag). The name keeps its width up to 80 pt; the size
/// goes first.
fn header_fit(avail: f32, name_w: f32, info_w: f32, tag_w: f32) -> (bool, bool) {
    let name_min = name_w.min(80.0);
    if avail - info_w - tag_w >= name_min {
        (info_w > 0.0, tag_w > 0.0)
    } else {
        (false, tag_w > 0.0 && avail - tag_w >= name_min)
    }
}

/// "9.3%", "42%", "<0.1%": a share of the location.
fn pct_text(part: u64, total: u64) -> String {
    let p = part as f64 * 100.0 / total.max(1) as f64;
    if p < 0.1 {
        "<0.1%".to_string()
    } else if p < 9.95 {
        format!("{p:.1}%")
    } else {
        format!("{p:.0}%")
    }
}

/// "Mostly …" on the card of a folder: the class most of its bytes are in.
fn mostly(mode: ColorMode, class: u8) -> String {
    use strata_core::treemap::class as c;
    let s = match mode {
        ColorMode::Type if Kind::from_u8(class) == Kind::Other => "other files",
        ColorMode::Type => return format!("Mostly {}", lower_first(Kind::from_u8(class).label())),
        ColorMode::Age => match class {
            0 => "changed in the past week",
            1 => "changed in the past month",
            2 => "changed in the past 3 months",
            3 => "changed in the past year",
            4 => "1–2 years old",
            5 => "older than 2 years",
            _ => "of unknown age",
        },
        ColorMode::Cleanup => match class {
            c::SAFE => "safe to clean",
            c::REBUILD => "rebuildable",
            c::REVIEW => "to review first",
            c::INFO => "good to know",
            c::EXCLUDED => "excluded from insights",
            _ => "not flagged",
        },
    };
    format!("Mostly {s}")
}

/// Lower-cases the first letter, unless the word is an abbreviation ("ML models").
fn lower_first(s: &str) -> String {
    let mut ch = s.chars();
    match (ch.next(), ch.next()) {
        (Some(a), Some(b)) if !b.is_uppercase() => a.to_lowercase().chain(s[a.len_utf8()..].chars()).collect(),
        _ => s.to_string(),
    }
}

/// The card's last lines: what a click on the tile selects (`chain`: the
/// drawn nodes under the pointer, as `treemap::click_pick` takes them, the
/// hovered one last; when that is a step on the way, what the next click
/// selects too) and where the wheel zooms. `deeper`: the selection is the
/// hovered folder tile or inside it under the pointer, so a click goes on
/// down from it (true) or it is as deep as clicks go (false). What the next
/// click selects gets a line of its own when it does not `fit` on the first.
fn card_hint(chain: &[u32], sel: Option<u32>, deeper: Option<bool>, zoom: Option<u32>, name: impl Fn(u32) -> String, fits: impl Fn(&str) -> bool) -> Vec<String> {
    let pick = treemap::click_pick(chain, sel, false).filter(|&p| Some(p) != sel);
    let click: Vec<String> = match deeper {
        Some(true) => vec!["Click again to go one level deeper".to_string()],
        Some(false) => Vec::new(),
        None => pick.map_or_else(Vec::new, |p| match treemap::click_pick(chain, Some(p), false).filter(|&n| n != p) {
            Some(n) => {
                let one = format!("Click to select {}, again for {}", name(p), name(n));
                if fits(&one) {
                    vec![one]
                } else {
                    vec![format!("Click to select {}", name(p)), format!("Click again for {}", name(n))]
                }
            }
            None => vec![format!("Click to select {}", name(p))],
        }),
    };
    let wheel = zoom.map(|z| format!("Scroll to zoom into {}", name(z)));
    let lines: Vec<String> = click.into_iter().chain(wheel).collect();
    if lines.is_empty() {
        vec!["Right-click for actions".to_string()]
    } else {
        lines
    }
}

/// The class a card names for a folder, "+N more" or file: the tile's own
/// colour (`tile`) unless what it holds (`comp`) clearly leans elsewhere.
fn card_class(tile: Option<u8>, comp: &[(u8, u64)]) -> Option<u8> {
    let top = comp.iter().max_by_key(|e| e.1).copied();
    match (tile, top) {
        (Some(c), Some((tc, tb))) => {
            let own = comp.iter().find(|e| e.0 == c).map_or(0, |e| e.1);
            Some(if own as f64 >= tb as f64 * 0.9 { c } else { tc })
        }
        (c, top) => c.or(top.map(|e| e.0)),
    }
}

/// Where the hover card goes (top left): beside the tile on the map, inside
/// a tile that takes most of the map, else wherever it fits on the screen;
/// never over the pointer.
fn card_at(tile: Rect, map: Rect, screen: Rect, size: egui::Vec2, ptr: egui::Pos2) -> egui::Pos2 {
    let big = tile.width() > map.width() * 0.5 && tile.height() > map.height() * 0.5;
    // the tile's top, kept on the map when the card fits its height
    let vb = if size.y + 12.0 <= map.height() { map } else { screen };
    let y0 = if big { tile.min.y + 14.0 } else { tile.min.y };
    let y = y0.clamp(vb.min.y + 6.0, (vb.max.y - size.y - 6.0).max(vb.min.y + 6.0));
    let xs = if big { [tile.max.x - size.x - 14.0, tile.min.x + 14.0] } else { [tile.max.x + 10.0, tile.min.x - size.x - 10.0] };
    let clear = |p: egui::Pos2| !Rect::from_min_size(p, size).expand(6.0).contains(ptr);
    let on =
        |b: Rect, p: egui::Pos2| pos2(p.x.clamp(b.min.x + 6.0, (b.max.x - size.x - 6.0).max(b.min.x + 6.0)), p.y.clamp(b.min.y + 6.0, (b.max.y - size.y - 6.0).max(b.min.y + 6.0)));
    // beside the tile and on the map; then on the screen; then by the pointer
    let fits = |x: f32| x >= map.min.x + 6.0 - 0.5 && x + size.x <= map.max.x - 6.0 + 0.5;
    let near = [
        pos2(ptr.x + 16.0, ptr.y + 18.0),
        pos2(ptr.x - size.x - 16.0, ptr.y + 18.0),
        pos2(ptr.x + 16.0, ptr.y - size.y - 12.0),
        pos2(ptr.x - size.x - 16.0, ptr.y - size.y - 12.0),
    ];
    let cands = xs.iter().filter(|&&x| fits(x)).map(|&x| on(screen, pos2(x, y))).chain(xs.iter().map(|&x| on(screen, pos2(x, y)))).chain(near.iter().map(|&p| on(screen, p)));
    let mut last = None;
    for p in cands {
        if clear(p) {
            return p;
        }
        last = Some(p);
    }
    last.unwrap_or(ptr)
}

/// Where a marker's name pill goes (top left), on the map and clear of the
/// names painted there (`labels`): over its ring, else under it, slid right
/// past names while it still starts over the ring; else inside the ring at
/// its bottom left. When no such spot is clear: over the ring all the same
/// if `force` (the pill has a shadow; the ring's own name stays clear),
/// else None, and the ring alone marks the node.
fn pill_at(r: Rect, map: Rect, size: egui::Vec2, labels: &[Rect], force: bool) -> Option<egui::Pos2> {
    let cx = |x: f32| x.clamp(map.min.x + 4.0, (map.max.x - size.x - 4.0).max(map.min.x + 4.0));
    let on_map = |y: f32| y >= map.min.y && y + size.y <= map.max.y;
    // the right end of the names a pill at `p` would cover
    let covers = |p: egui::Pos2| {
        let q = Rect::from_min_size(p, size).expand(2.0);
        labels.iter().filter(|l| l.intersects(q)).map(|l| l.max.x).reduce(f32::max)
    };
    for y in [r.min.y - size.y - 6.0, r.max.y + 6.0].into_iter().filter(|&y| on_map(y)) {
        let mut x = cx(r.min.x);
        loop {
            let Some(end) = covers(pos2(x, y)) else {
                return Some(pos2(x, y));
            };
            let nx = cx(end + 6.0);
            if nx <= x || nx > r.max.x - 12.0 {
                break;
            }
            x = nx;
        }
    }
    let inside = pos2(cx(r.min.x + 6.0), r.max.y - size.y - 6.0);
    if r.width() >= size.x + 12.0 && r.height() >= size.y + 12.0 && on_map(inside.y) && covers(inside).is_none() {
        return Some(inside);
    }
    if !force {
        return None;
    }
    [r.min.y - size.y - 6.0, r.max.y + 6.0]
        .into_iter()
        .find(|&y| on_map(y))
        .map(|y| pos2(cx(r.min.x), y))
        .or_else(|| on_map(r.min.y + 6.0).then(|| pos2(cx(r.min.x + 6.0), r.min.y + 6.0)))
}

/// A mount's frame `r` moved off the names of the tile it lies in
/// (`labels`): its top edge below them or its left edge past them,
/// whichever keeps more of it; as it was when either would leave less than
/// 16 points.
fn frame_clear_of(r: Rect, labels: &[Rect]) -> Rect {
    let mut out = r;
    for l in labels.iter().map(|l| l.expand(3.0)) {
        if !l.intersects(out) {
            continue;
        }
        let below = Rect::from_min_max(pos2(out.min.x, l.max.y), out.max);
        let right = Rect::from_min_max(pos2(l.max.x, out.min.y), out.max);
        let keep = |q: &Rect| if q.width() >= 16.0 && q.height() >= 16.0 { q.area() } else { 0.0 };
        let best = if keep(&below) >= keep(&right) { below } else { right };
        if keep(&best) == 0.0 {
            return r;
        }
        out = best;
    }
    out
}

/// Segments of the card's composition bar `w` points wide, `gap` apart:
/// (x, width, colour) on whole points; each at least 2 wide, the rest
/// shared by the fractions.
fn bar_segments(segs: &[(Color32, f32)], w: f32, gap: f32) -> Vec<(f32, f32, Color32)> {
    let n = segs.len();
    if n == 0 || w <= 0.0 {
        return Vec::new();
    }
    let total: f32 = segs.iter().map(|s| s.1).sum::<f32>().max(f32::EPSILON);
    let extra = (w - gap * (n - 1) as f32 - 2.0 * n as f32).max(0.0);
    let mut out = Vec::with_capacity(n);
    let mut x = 0.0f32;
    for (i, &(c, f)) in segs.iter().enumerate() {
        let x1 = x + 2.0 + extra * f / total;
        let (a, b) = (x.round(), if i + 1 == n { w } else { x1.round().min(w) });
        out.push((a, (b - a).max(0.0), c));
        x = x1 + gap;
    }
    out
}

/// "<1%", "12%": a legend share (and the Types tab's, so the two agree).
pub(crate) fn share_text(share: f64) -> String {
    if share < 0.01 {
        "<1%".to_string()
    } else {
        format!("{:.0}%", share * 100.0)
    }
}

/// Places legend chips, (width, weight), left to right in one row `w`
/// points wide: (chip, x) in their order, and the chips left for a "+N
/// more" chip `more_w(N)` wide at the end of the row. The lightest go first
/// (a pinned chip carries `u64::MAX`), and a chip wider than the row.
fn legend_fold(chips: &[(f32, u64)], w: f32, gap: f32, more_w: impl Fn(usize) -> f32) -> (Vec<(usize, f32)>, Vec<usize>) {
    let mut keep: Vec<bool> = chips.iter().map(|c| c.0 <= w).collect();
    loop {
        let (mut placed, mut x) = (Vec::new(), 0.0f32);
        for (i, &(cw, _)) in chips.iter().enumerate().filter(|(i, _)| keep[*i]) {
            placed.push((i, x));
            x += cw + gap;
        }
        let left: Vec<usize> = (0..chips.len()).filter(|&i| !keep[i]).collect();
        let end = if left.is_empty() { x - gap } else { x + more_w(left.len()) };
        // the lightest chip still shown, the last one among equals
        let drop = (0..chips.len()).filter(|&i| keep[i]).min_by(|&a, &b| chips[a].1.cmp(&chips[b].1).then(b.cmp(&a)));
        match drop {
            Some(d) if end > w => keep[d] = false,
            _ => return (placed, left),
        }
    }
}

/// Size of the penguin in a WSL tag `h` points high.
fn wsl_icon(h: f32) -> f32 {
    (h - 6.0).clamp(10.0, 16.0)
}

/// The "WSL · <distro>" tag in `r` (`wsl_icon` + text + 18 pt wide), or
/// just the penguin in a circle.
fn wsl_tag(p: &egui::Painter, pal: &crate::theme::Pal, r: Rect, text: Option<Arc<egui::Galley>>) {
    let s = wsl_icon(r.height());
    p.rect(r, CornerRadius::same((r.height() / 2.0) as u8), with_alpha(pal.raised, 0.94), Stroke::new(1.0, mount_color(pal)), StrokeKind::Inside);
    let Some(text) = text else {
        icons::paint(p, Rect::from_center_size(r.center(), vec2(s, s)), Icon::Penguin, pal.text);
        return;
    };
    icons::paint(p, Rect::from_min_size(pos2(r.min.x + 7.0, r.center().y - s / 2.0), vec2(s, s)), Icon::Penguin, pal.text);
    p.galley(pos2(r.min.x + 11.0 + s, r.center().y - text.size().y / 2.0), text, pal.text);
}

/// Where a mount's distro tag of `size` goes in its frame `r`: right in
/// the header strip (`head` points high) when it is clear of the labels,
/// else top right, else bottom right; None when the frame is too small.
fn mount_tag_at(r: Rect, head: f32, size: egui::Vec2, labels: &[Rect]) -> Option<Rect> {
    if r.width() < size.x + 12.0 || r.height() < size.y + 12.0 {
        return None;
    }
    let clear = |q: Rect| !labels.iter().any(|l| l.intersects(q.expand(2.0)));
    let x = r.max.x - 6.0 - size.x;
    let first = if head > 0.0 { Rect::from_min_size(pos2(x, r.min.y + (head - size.y) / 2.0), size) } else { Rect::from_min_size(pos2(x, r.min.y + 6.0), size) };
    if clear(first) {
        return Some(first);
    }
    Some(Rect::from_min_size(pos2(x, r.max.y - 6.0 - size.y), size))
}

/// Where a distro tag of `size` wider than its mount's frame `r` goes: from
/// the frame's left in its header strip (`head` points high) or top, over
/// its right edge, kept on `map`; None when the map is narrower than it.
fn mount_tag_over(r: Rect, head: f32, size: egui::Vec2, map: Rect) -> Option<Rect> {
    if map.width() < size.x + 12.0 {
        return None;
    }
    let x = (r.min.x + 6.0).min(map.max.x - 6.0 - size.x);
    let y = if head > 0.0 { r.min.y + (head - size.y) / 2.0 } else { r.min.y + 6.0 };
    Some(Rect::from_min_size(pos2(x, y), size))
}

/// A name painted on the map (see `paint_labels`).
#[derive(Clone, Copy, Debug)]
struct Painted {
    /// Where the name (and size) went, in points.
    r: Rect,
    /// Its item, and the item's tile in points.
    item: usize,
    tile: Rect,
    /// The whole name, not cut short.
    full: bool,
    /// The colour the tile shows under the name (dimmed or not), and a slot
    /// under the text for a backing.
    fill: Color32,
    back: egui::layers::ShapeIdx,
}

/// The name of a box in the header strip of the box around it (see
/// `Geo::crumbs`): where it went, in points, its item, and whether it is whole.
#[derive(Clone, Copy, Debug)]
struct Crumb {
    r: Rect,
    item: usize,
    full: bool,
}

/// A plate of the tile's own colour, as shown, under a name that crosses
/// other colours or a frame.
fn label_backing(l: &Painted) -> egui::Shape {
    egui::Shape::rect_filled(l.r.expand2(vec2(4.0, 2.0)).intersect(l.tile), CornerRadius::same(4), with_alpha(l.fill, 0.92))
}

/// A mounted file system framed on the map (see `mounts_in_view`).
#[derive(Clone, Debug, PartialEq)]
struct Mount {
    /// Frame, in points.
    r: Rect,
    /// The map is inside it: the frame goes around the whole picture.
    inside: bool,
    distro: String,
    /// Corner radius and header strip height, in points (0: no header).
    rad: f32,
    head: f32,
}

/// Mounted file systems (WSL disks grafted under their .vhdx) to frame in a
/// treemap of `loc`. A disk inside a folder tile is framed where it is in
/// there; inside one, the frame goes around the whole picture. `scale` is
/// points per pixel.
fn mounts_in_view(t: &Tree, geo: &treemap::Geo, loc: u32, rect: Rect, scale: f32, to_screen: &dyn Fn(&TmRect) -> Rect) -> Vec<Mount> {
    let mut out = Vec::new();
    for g in &t.grafts {
        let c = g.container;
        if c as usize >= t.nodes.len() || t.node(c).flags & flags::DELETED != 0 {
            continue;
        }
        let (r, inside, rad, head) = if t.is_ancestor(c, loc) {
            (rect, true, geo.items.first().map_or(12.0, |it| it.rad * scale), 0.0)
        } else if let Some(&(_, r, drawn)) = geo.mounts.iter().find(|m| m.0 == c) {
            let it = geo.find_node(c).filter(|_| drawn).map(|i| geo.items[i]);
            (to_screen(&r), false, it.map_or(4.0, |it| it.rad * scale), it.filter(|it| it.tile == Tile::Panel).map_or(0.0, |it| it.head * scale))
        } else {
            continue;
        };
        if r.width() >= 8.0 && r.height() >= 8.0 {
            out.push(Mount { r, inside, distro: g.distro.clone(), rad, head });
        }
    }
    out
}

/// Corner radius in points for painting.
fn cr(rad: f32) -> CornerRadius {
    CornerRadius::same(rad.round().clamp(0.0, 255.0) as u8)
}

/// Tux yellow for mounted file systems: their treemap frame and "WSL disk" badge.
pub(crate) fn mount_color(pal: &crate::theme::Pal) -> Color32 {
    if pal.dark {
        Color32::from_rgb(0xFF, 0xC2, 0x3D)
    } else {
        Color32::from_rgb(0xE0, 0x96, 0x00)
    }
}

/// Folders to open for "Expand all within" `n`: `n` and the folders below
/// it, breadth-first so the nearest levels come first, skipping free space,
/// virtual and deleted nodes; `n` itself always opens. A folder whose items
/// would take the list past about `max_rows` rows stays closed (counted in
/// the second value) and the rest go on; at `max_dirs` folders it stops
/// (the third value).
pub(crate) fn expand_within(t: &Tree, n: u32, max_dirs: usize, max_rows: usize) -> (Vec<u32>, usize, bool) {
    let mut out = Vec::new();
    let mut skipped = 0;
    let mut rows = 0usize;
    let mut queue = std::collections::VecDeque::from([n]);
    while let Some(d) = queue.pop_front() {
        let kids = t.children(d);
        if !out.is_empty() {
            if out.len() >= max_dirs {
                return (out, skipped, true);
            }
            if rows + kids.len() > max_rows {
                skipped += 1;
                continue;
            }
        }
        out.push(d);
        rows += kids.len();
        queue.extend(kids.iter().copied().filter(|&c| t.node(c).child_count > 0 && t.node(c).flags & (flags::VIRTUAL | flags::FREE | flags::DELETED) == 0));
    }
    (out, skipped, false)
}

/// The row showing `n` in view `v`: `n`, its highest collapsed ancestor, or
/// the folder whose closed folded row holds it.
pub(crate) fn shown_row(t: &Tree, v: &View, n: u32) -> u32 {
    crate::fold::shown_row(t, &v.expanded, &v.folds_open, &mut crate::fold::Memo::new(t, v.fold), n)
}

/// Collapses every folder within `n`; the top level stays open. From the root
/// ("Collapse all") the way to the selection and to the treemap's location
/// stays open too, so neither moves and the sidebar keeps its scope; within a
/// folder, a selection inside goes to that folder (`unhide_selection`).
/// Returns whether anything changed.
pub(crate) fn collapse_within(t: &Tree, v: &mut View, n: u32) -> bool {
    let keep: rustc_hash::FxHashSet<u32> = if n == t.root {
        [v.selected, Some(v.location)].into_iter().flatten().filter(|&x| (x as usize) < t.nodes.len()).flat_map(|x| t.ancestors(x)).collect()
    } else {
        Default::default()
    };
    let before = v.expanded.len();
    v.expanded.retain(|&x| x == t.root || (x as usize) >= t.nodes.len() || !t.is_ancestor(n, x) || keep.contains(&x));
    // folded rows within close too, but those around what is kept
    let folds = v.folds_open.len();
    let mut kept_open = FxHashSet::default();
    for &x in [v.selected, Some(v.location)].iter().flatten().filter(|_| n == t.root) {
        if (x as usize) < t.nodes.len() {
            crate::fold::open_to(t, &mut kept_open, v.fold, x);
        }
    }
    v.folds_open.retain(|&x| (x as usize) >= t.nodes.len() || !t.is_ancestor(n, x) || kept_open.contains(&x));
    v.expanded.insert(t.root) || v.expanded.len() != before || v.folds_open.len() != folds
}

/// After a collapse, as in Explorer: a selection now hidden moves to the
/// row that hides it, and extra picks now hidden are dropped. Returns the
/// new selection when it moved.
pub(crate) fn unhide_selection(t: &Tree, v: &mut View) -> Option<u32> {
    let View { expanded, folds_open, fold, selected, multi, anchor, .. } = v;
    let mut memo = crate::fold::Memo::new(t, *fold);
    let mut row = |x: u32| crate::fold::shown_row(t, expanded, folds_open, &mut memo, x);
    let mut shown = |x: u32| (x as usize) < t.nodes.len() && row(x) == x;
    multi.retain(|&x| shown(x));
    let Some(s) = selected.filter(|&s| (s as usize) < t.nodes.len() && !shown(s)) else {
        if anchor.is_some_and(|a| !shown(a)) {
            *anchor = *selected;
        }
        return None;
    };
    let row = row(s);
    *selected = Some(row);
    *anchor = Some(row);
    multi.clear();
    Some(row)
}

type BadgeColor = fn(&crate::theme::Pal) -> Color32;

pub fn node_badge(t: &Tree, n: u32) -> Option<(&'static str, BadgeColor)> {
    let nd = t.node(n);
    if nd.flags & flags::CONTAINER != 0 {
        // matches the treemap frame; darker on light backgrounds to stay legible
        return Some(("WSL disk", |p| if p.dark { mount_color(p) } else { crate::theme::mix(mount_color(p), Color32::BLACK, 0.3) }));
    }
    if nd.flags & flags::SLACK != 0 {
        return Some(("reclaimable", |p| p.safe));
    }
    if nd.flags & flags::LINK_DUP != 0 {
        return Some(("hard link", |p| p.text3));
    }
    if nd.flags & flags::HARDLINK != 0 && !nd.is_dir() {
        return Some(("linked", |p| p.text3));
    }
    if nd.flags & flags::CLOUD != 0 {
        return Some(("cloud", |p| p.accent));
    }
    if nd.flags & flags::WOF != 0 {
        return Some(("compact", |p| p.text3));
    }
    if nd.flags & flags::COMPRESSED != 0 && !nd.is_dir() {
        return Some(("compressed", |p| p.text3));
    }
    if nd.flags & flags::ERROR != 0 {
        return Some(("no access", |p| p.review));
    }
    let _ = Kind::Other;
    None
}

/// Ctrl+C. egui turns it into a Copy event rather than a key press.
fn copy_pressed(i: &egui::InputState) -> bool {
    i.events.iter().any(|e| matches!(e, egui::Event::Copy)) || (i.modifiers.command && i.key_pressed(egui::Key::C))
}

/// Shift+Del, which egui reports as Cut on Windows (Ctrl+X is Cut too, so the
/// modifiers decide).
fn shift_delete(i: &egui::InputState) -> bool {
    i.modifiers.shift && !i.modifiers.command && i.events.iter().any(|e| matches!(e, egui::Event::Cut))
}

/// Whether row `n` shows as selected: the marked rows when there are any, else
/// the selection (a Ctrl+click that unmarks a row leaves it unlit, as in Explorer).
pub(crate) fn lit(v: &View, n: u32) -> bool {
    if v.multi.is_empty() {
        v.selected == Some(n)
    } else {
        v.multi.contains(&n)
    }
}

/// What Del deletes: the rows lit (see `lit`), so a row unmarked with
/// Ctrl+click is not among them although it holds the selection.
pub(crate) fn delete_targets(v: &View) -> Vec<u32> {
    let mut nodes: Vec<u32> = if v.multi.is_empty() { v.selected.into_iter().collect() } else { v.multi.iter().copied().collect() };
    nodes.sort_unstable();
    nodes
}

/// What excluding the marked `nodes` stores: their paths, leaving out virtual rows and items
/// inside another marked folder (it covers them), sorted.
pub(crate) fn exclusion_paths(t: &Tree, nodes: &[u32]) -> Vec<String> {
    let set: FxHashSet<u32> = nodes.iter().copied().collect();
    // by path: a distro's files are not inside the .vhdx (or a folder) holding its disk
    let covered = |n: u32| {
        let disk = t.graft_of(n).map(|g| g.container);
        t.ancestors(n).take_while(|&a| Some(a) != disk).any(|a| set.contains(&a))
    };
    let mut v: Vec<String> = nodes.iter().copied().filter(|&n| (n as usize) < t.nodes.len() && t.node(n).flags & flags::VIRTUAL == 0 && !covered(n)).map(|n| t.path(n)).collect();
    v.sort_by_cached_key(|p| p.to_ascii_lowercase());
    v.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use strata_core::tree::{TreeBuilder, TreeInfo, NONE};

    /// C:\ with a (a1 (a1x), a2 file), b (b1), a file, and a virtual node with a child.
    fn tree() -> Tree {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let a = b.push(root, "a", flags::DIR, 0, 0, 0);
        let a1 = b.push(a, "a1", flags::DIR, 0, 0, 0);
        let a1x = b.push(a1, "a1x", flags::DIR, 0, 0, 0);
        b.push(a1x, "f", 0, 1 << 20, 1 << 20, 0);
        b.push(a, "a2", 0, 1 << 20, 1 << 20, 0);
        let bb = b.push(root, "b", flags::DIR, 0, 0, 0);
        let b1 = b.push(bb, "b1", flags::DIR, 0, 0, 0);
        b.push(b1, "f", 0, 4096, 4096, 0);
        b.push(root, "top.bin", 0, 4096, 4096, 0);
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let v = t.add_virtual_child(t.root, "Unaccounted", 0, 0, 4096);
        t.add_pseudo_child(v, "inside", 0, 4096);
        t
    }

    fn vol_with(t: Tree, root_path: &str) -> Volume {
        let mut v = Volume::new("C:".into(), "C:".into(), None, VolKind::Drive, root_path.into());
        v.view.location = t.root;
        v.tree = Some(Arc::new(t));
        v
    }

    #[test]
    fn the_address_is_the_selection_else_the_location() {
        let t = tree();
        let a = t.find_child_ci(t.root, "a").unwrap();
        let a2 = t.find_child_ci(a, "a2").unwrap();
        let mut v = View { location: a, ..Default::default() };
        assert_eq!(address_node(&t, &v), a);
        v.selected = Some(a2);
        assert_eq!(address_node(&t, &v), a2);
        // a stale id or a deleted node falls back to the location
        v.selected = Some(t.nodes.len() as u32 + 5);
        assert_eq!(address_node(&t, &v), a);
        let mut t2 = tree();
        t2.remove_subtree(a2);
        v.selected = Some(a2);
        assert_eq!(address_node(&t2, &v), a);
    }

    #[test]
    fn absolute_paths_name_their_drive_or_share() {
        for p in ["C:\\", "c:", "D:\\x", "\\\\wsl.localhost\\Ubuntu", "//wsl$/Ubuntu", "/home/u", "\\x"] {
            assert!(is_absolute(p), "{p:?}");
        }
        for p in ["Games", "a\\b", "a/b", ".\\x", "1:", ":x", "C"] {
            assert!(!is_absolute(p), "{p:?}");
        }
    }

    #[test]
    fn a_typed_address_resolves_in_this_scan_then_the_others() {
        let t = tree();
        let a1x = t.resolve("C:\\a\\a1\\a1x").unwrap();
        let a2 = t.resolve("C:\\a\\a2").unwrap();
        let mut d = TreeBuilder::new(true);
        let root = d.push(NONE, "D:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        d.root = root;
        let games = d.push(root, "Games", flags::DIR, 0, 0, 0);
        let d = d.finalize(TreeInfo { root_path: "D:\\".into(), ..Default::default() });
        let vols = vec![vol_with(t, "C:\\"), vol_with(d, "D:\\")];
        assert_eq!(resolve_address(&vols, 0, "C:\\a\\a1\\a1x"), Some((0, a1x)));
        // case, quotes, spaces and forward slashes as Explorer takes them
        assert_eq!(resolve_address(&vols, 0, "  \"c:/A/a1/A1X/\" "), Some((0, a1x)));
        assert_eq!(resolve_address(&vols, 0, "C:\\a\\a2"), Some((0, a2)));
        assert_eq!(resolve_address(&vols, 0, "C:\\"), Some((0, vols[0].tree.as_ref().unwrap().root)));
        // another drive's path goes to that drive
        assert_eq!(resolve_address(&vols, 0, "D:\\games"), Some((1, games)));
        assert_eq!(resolve_address(&vols, 1, "C:\\a\\a2"), Some((0, a2)));
        // a relative path is looked up in this scan only, never on another drive
        assert_eq!(resolve_address(&vols, 0, "a\\a2"), Some((0, a2)));
        assert_eq!(resolve_address(&vols, 0, "Games"), None);
        assert_eq!(resolve_address(&vols, 1, "Games"), Some((1, games)));
        assert_eq!(resolve_address(&vols, 1, "a"), None);
        for bad in ["", "   ", "\"\"", "C:\\nope", "E:\\a", "C:\\a\\a2\\deeper"] {
            assert_eq!(resolve_address(&vols, 0, bad), None, "{bad:?}");
        }
    }

    #[test]
    fn expand_within_goes_level_by_level_and_stops_at_the_caps() {
        let t = tree();
        let id = |p: &str| t.resolve(p).unwrap();
        // nearest levels first; files and virtual nodes are not folders to open
        let all = vec![t.root, id("a"), id("b"), id("a\\a1"), id("b\\b1"), id("a\\a1\\a1x")];
        assert_eq!(expand_within(&t, t.root, 100, 100), (all, 0, false));
        assert_eq!(expand_within(&t, t.root, 3, 100), (vec![t.root, id("a"), id("b")], 0, true));
        // root (4 rows) + a (2) would pass 5 rows: a stays closed, the smaller b still opens
        assert_eq!(expand_within(&t, t.root, 100, 5), (vec![t.root, id("b")], 2, false));
        // the folder itself always opens
        assert_eq!(expand_within(&t, id("a"), 100, 0), (vec![id("a")], 1, false));
        assert_eq!(expand_within(&t, id("b"), 100, 100), (vec![id("b"), id("b\\b1")], 0, false));
    }

    #[test]
    fn a_collapse_moves_a_hidden_selection_onto_its_row() {
        let t = tree();
        let id = |p: &str| t.resolve(p).unwrap();
        let set = |v: &[u32]| v.iter().copied().collect::<FxHashSet<u32>>();
        let mut v = View { expanded: set(&[t.root]), selected: Some(id("a\\a1\\a1x")), anchor: Some(id("b")), multi: set(&[id("a\\a1\\a1x"), id("b")]), ..Default::default() };
        assert_eq!(unhide_selection(&t, &mut v), Some(id("a")));
        assert_eq!((v.selected, v.anchor), (Some(id("a")), Some(id("a"))));
        assert!(v.multi.is_empty());
        // a visible selection stays; hidden extra picks and a hidden anchor go
        v.expanded.insert(id("a"));
        v.selected = Some(id("b"));
        v.anchor = Some(id("a\\a1\\a1x"));
        v.multi = set(&[id("b"), id("a\\a1"), id("a\\a1\\a1x")]);
        assert_eq!(unhide_selection(&t, &mut v), None);
        assert_eq!((v.selected, v.anchor), (Some(id("b")), Some(id("b"))));
        assert_eq!(v.multi, set(&[id("b"), id("a\\a1")]));
    }

    #[test]
    fn collapse_all_keeps_the_way_to_the_selection_and_location() {
        let t = tree();
        let id = |p: &str| t.resolve(p).unwrap();
        let set = |v: &[u32]| v.iter().copied().collect::<FxHashSet<u32>>();
        let all = set(&[t.root, id("a"), id("a\\a1"), id("b"), id("b\\b1")]);
        // from the root: only the way to the selection (and the treemap's location) stays open
        let mut v = View { expanded: all.clone(), selected: Some(id("a\\a1\\a1x")), location: id("b"), ..Default::default() };
        assert!(collapse_within(&t, &mut v, t.root));
        assert_eq!(v.expanded, set(&[t.root, id("a"), id("a\\a1")]));
        assert_eq!(unhide_selection(&t, &mut v), None);
        assert!(!collapse_within(&t, &mut v, t.root));
        // within a folder everything in it closes, and a selection inside goes to it
        let mut v = View { expanded: all, selected: Some(id("a\\a1\\a1x")), location: t.root, ..Default::default() };
        assert!(collapse_within(&t, &mut v, id("a")));
        assert_eq!(v.expanded, set(&[t.root, id("b"), id("b\\b1")]));
        assert_eq!(unhide_selection(&t, &mut v), Some(id("a")));
    }

    #[test]
    fn exclusions_cover_what_is_below_them_and_scans_inside_them() {
        use strata_core::tree::{TreeBuilder, TreeInfo, NONE};
        let scan = |root_path: &str, name: &str| {
            let mut b = TreeBuilder::new(true);
            let r = b.push(NONE, name, flags::DIR | flags::FS_ROOT, 0, 0, 0);
            b.root = r;
            let d = b.push(r, "api", flags::DIR, 0, 0, 0);
            b.push(d, "main.rs", 0, 10, 10, 0);
            b.finalize(TreeInfo { root_path: root_path.into(), ..Default::default() })
        };
        let v = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // a folder scan inside an excluded folder, whatever its case or trailing separator
        let t = scan("C:\\Users\\sam\\code", "code");
        for e in ["C:\\Users\\sam", "c:\\users\\SAM\\", "C:\\Users\\sam\\code"] {
            assert_eq!(excluded_set(&t, &v(&[e])), [t.root].into_iter().collect(), "{e}");
        }
        // inside the scan: that folder; a name that only starts the same, another drive: nothing
        assert_eq!(excluded_set(&t, &v(&["C:\\Users\\sam\\code\\API"])), [t.resolve("api").unwrap()].into_iter().collect());
        assert!(excluded_set(&t, &v(&["C:\\Users\\sa", "D:\\Users\\sam", "C:\\Users\\sam\\codes", "  "])).is_empty());
        // a WSL folder scan
        let w = scan("\\\\wsl.localhost\\Ubuntu\\home\\sam\\code", "code");
        assert_eq!(excluded_set(&w, &v(&["\\\\wsl.localhost\\Ubuntu\\home\\sam"])), [w.root].into_iter().collect());
        assert_eq!(excluded_set(&w, &v(&["\\\\wsl.localhost\\Ubuntu\\home\\sam\\code\\api"])), [w.resolve("api").unwrap()].into_iter().collect());
        assert!(excluded_set(&w, &v(&["\\\\wsl.localhost\\Debian\\home\\sam"])).is_empty());
        // a drive: the folders in it, WSL paths in its grafts
        let (d, _) = strata_core::demo::build(42);
        let set = excluded_set(&d, &v(&["C:\\Users\\sam\\Downloads", "\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam", "E:\\x"]));
        assert_eq!(set, [d.resolve("Users\\sam\\Downloads").unwrap(), d.resolve("\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam").unwrap()].into_iter().collect());
    }

    #[test]
    fn excluding_marked_items_keeps_the_outermost_paths() {
        let t = tree();
        let id = |p: &str| t.resolve(p).unwrap();
        let virt = t.children(t.root).iter().copied().find(|&c| t.node(c).flags & flags::VIRTUAL != 0).unwrap();
        let marked = [id("b\\b1\\f"), id("a"), id("a\\a1"), id("a\\a1\\a1x"), virt];
        assert_eq!(exclusion_paths(&t, &marked), ["C:\\a", "C:\\b\\b1\\f"]);
        // the same node twice, or ids from another tree, store nothing extra
        assert_eq!(exclusion_paths(&t, &[id("b"), id("b"), id("b\\b1"), u32::MAX]), ["C:\\b"]);
        assert!(exclusion_paths(&t, &[virt]).is_empty());
    }

    #[test]
    fn lit_rows_are_the_marked_ones_or_the_selection() {
        let set = |v: &[u32]| v.iter().copied().collect::<FxHashSet<u32>>();
        let mut v = View { selected: Some(3), ..Default::default() };
        assert!(lit(&v, 3) && !lit(&v, 4));
        assert_eq!(delete_targets(&v), [3]);
        // a Ctrl+click that unmarked the selected row leaves it unlit, and Del leaves it alone
        v.multi = set(&[4, 5]);
        assert!(!lit(&v, 3) && lit(&v, 4) && lit(&v, 5));
        assert_eq!(delete_targets(&v), [4, 5]);
        // nothing picked: nothing to delete
        assert!(delete_targets(&View::default()).is_empty());
    }

    #[test]
    fn shown_row_is_the_highest_collapsed_ancestor() {
        let t = tree();
        let id = |p: &str| t.resolve(p).unwrap();
        let mut v = View { expanded: [t.root].into_iter().collect(), ..Default::default() };
        assert_eq!(shown_row(&t, &v, id("a\\a1\\a1x")), id("a"));
        assert_eq!(shown_row(&t, &v, id("b")), id("b"));
        v.expanded.insert(id("a"));
        assert_eq!(shown_row(&t, &v, id("a\\a1\\a1x")), id("a\\a1"));
        v.expanded.insert(id("a\\a1"));
        assert_eq!(shown_row(&t, &v, id("a\\a1\\a1x")), id("a\\a1\\a1x"));
        // a and b, folders under 4 MB, fold into one row of the root: it shows them until it opens
        v.fold = crate::fold::Fold { min_dir: 4 << 20, max_files: 0 };
        v.expanded.insert(id("b"));
        assert_eq!(shown_row(&t, &v, id("b\\b1")), t.root);
        v.folds_open.insert(t.root);
        assert_eq!(shown_row(&t, &v, id("b\\b1")), id("b\\b1"));
        assert_eq!(shown_row(&t, &v, id("a\\a1\\a1x")), id("a\\a1\\a1x"));
        v.expanded.clear();
        assert_eq!(shown_row(&t, &v, id("b\\b1")), t.root);
    }

    #[test]
    fn legend_chips_fit_one_row_and_fold_the_lightest() {
        let fold = |c: &[(f32, u64)]| legend_fold(c, 400.0, 6.0, |_| 60.0);
        let at = |v: Vec<(usize, f32)>| v.into_iter().map(|(i, x)| (i, x as i32)).collect::<Vec<_>>();
        // all in a row
        let (placed, left) = fold(&[(100.0, 3), (100.0, 2), (100.0, 1)]);
        assert_eq!((at(placed), left), (vec![(0, 0), (1, 106), (2, 212)], vec![]));
        // the lightest goes into "+1 more"
        let (placed, left) = fold(&[(150.0, 3), (150.0, 2), (150.0, 1)]);
        assert_eq!((at(placed), left), (vec![(0, 0), (1, 156)], vec![2]));
        // more go when "+N more" needs the room too; the order stays
        let (placed, left) = fold(&[(150.0, 5), (150.0, 4), (60.0, 3), (60.0, 2)]);
        assert_eq!((at(placed), left), (vec![(0, 0), (1, 156)], vec![2, 3]));
        // a pinned chip stays whatever its share
        let (placed, left) = fold(&[(150.0, u64::MAX), (150.0, 10), (150.0, 50)]);
        assert_eq!((at(placed), left), (vec![(0, 0), (2, 156)], vec![1]));
        // among equals the last goes
        assert_eq!(fold(&[(150.0, 5), (150.0, 5), (150.0, 5)]).1, vec![2]);
        // wider than the row on its own: listed under "+N more"; nothing: nothing
        let (placed, left) = fold(&[(500.0, 9), (100.0, 1)]);
        assert_eq!((at(placed), left), (vec![(1, 0)], vec![0]));
        assert_eq!(fold(&[]), (vec![], vec![]));
        assert_eq!(legend_fold(&[(100.0, 1)], 0.0, 6.0, |_| 60.0), (vec![], vec![0]));
    }

    #[test]
    fn legend_shares_and_the_isolated_colour() {
        assert_eq!(share_text(0.0), "<1%");
        assert_eq!(share_text(0.0049), "<1%");
        assert_eq!(share_text(0.01), "1%");
        assert_eq!(share_text(0.256), "26%");
        assert_eq!(share_text(1.0), "100%");
        let (age, cleanup) = (ColorMode::Age, ColorMode::Cleanup);
        // hovering isolates; a pin wins over it; a pin of another colouring does nothing
        assert_eq!(effective_iso(age, None, None, Some(2)), Some(2));
        assert_eq!(effective_iso(age, None, Some((age, 5)), Some(2)), Some(5));
        assert_eq!(effective_iso(cleanup, None, Some((age, 5)), Some(2)), Some(2));
        assert_eq!(effective_iso(cleanup, None, Some((age, 5)), None), None);
        // the type filter is the Type colouring's pin, applied by the picture itself
        assert_eq!(effective_iso(ColorMode::Type, None, None, Some(3)), Some(3));
        assert_eq!(effective_iso(ColorMode::Type, Some(Kind::Video), None, Some(3)), None);
        assert_eq!(effective_iso(age, Some(Kind::Video), None, Some(3)), Some(3));
    }

    #[test]
    fn map_header_names_the_location_and_fits_its_extras() {
        let (t, _) = strata_core::demo::build(42);
        let g = &t.grafts[0];
        assert_eq!(loc_name(&t, t.root), t.info.label);
        assert_eq!(loc_name(&t, g.fs_root), "Ubuntu-24.04 /");
        let users = t.resolve("C:\\Users").unwrap();
        assert_eq!(loc_name(&t, users), "Users");
        // a virtual disk counts the files inside it
        assert_eq!(loc_size(&t, g.container), (t.node(g.container).alloc, t.node(g.fs_root).files as u64));
        assert_eq!(loc_size(&t, users), (t.node(users).alloc, t.node(users).files as u64));
        // the distro tag: on the disk and anywhere inside it, not around it
        for loc in [g.container, g.fs_root, t.children(g.fs_root)[0]] {
            assert_eq!(graft_around(&t, loc).map(|g| g.distro.as_str()), Some("Ubuntu-24.04"));
        }
        assert!(graft_around(&t, t.root).is_none());
        assert!(graft_around(&t, t.parent(g.container).unwrap()).is_none());
        // the size goes before the tag; a short name keeps its width, a long one 80 pt
        assert_eq!(header_fit(500.0, 100.0, 150.0, 120.0), (true, true));
        assert_eq!(header_fit(300.0, 100.0, 150.0, 120.0), (false, true));
        assert_eq!(header_fit(150.0, 100.0, 150.0, 120.0), (false, false));
        assert_eq!(header_fit(200.0, 30.0, 150.0, 0.0), (true, false));
        assert_eq!(header_fit(150.0, 30.0, 150.0, 0.0), (false, false));
        assert_eq!(header_fit(80.0, 400.0, 0.0, 0.0), (false, false));
    }

    #[test]
    fn mounts_are_framed_where_they_show() {
        let (t, _) = strata_core::demo::build(42);
        let g = &t.grafts[0];
        let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(800.0, 600.0));
        let tr = |x0, y0, x1, y1| TmRect { x0, y0, x1, y1 };
        let full = strata_core::treemap::Item { r: tr(0.0, 0.0, 800.0, 600.0), node: t.root, rad: 12.0, ..Default::default() };
        // a picture of the root with just the disk in it, at (100, 50)–(300, 250)
        let geo = |items: Vec<strata_core::treemap::Item>, mounts: Vec<(u32, TmRect, bool)>| {
            let index = items.iter().enumerate().map(|(i, it)| (it.node, i)).collect();
            treemap::Geo { items, index, mounts, w: 800, h: 600, root_node: t.root, ..Default::default() }
        };
        let to_screen = |r: &TmRect| Rect::from_min_max(pos2(rect.min.x + r.x0, rect.min.y + r.y0), pos2(rect.min.x + r.x1, rect.min.y + r.y1));
        let disk = tr(100.0, 50.0, 300.0, 250.0);
        let m = |r: Rect, inside: bool, rad: f32, head: f32| Mount { r, inside, distro: "Ubuntu-24.04".to_string(), rad, head };
        let item = strata_core::treemap::Item { r: disk, node: g.container, rad: 6.0, tile: Tile::Folder, ..Default::default() };
        let shown = geo(vec![full, item], vec![(g.container, disk, true)]);
        let at = Rect::from_min_max(pos2(110.0, 70.0), pos2(310.0, 270.0));
        assert_eq!(mounts_in_view(&t, &shown, t.root, rect, 1.0, &to_screen), vec![m(at, false, 6.0, 0.0)]);
        // an open box: its header strip is where the tag goes
        let panel = strata_core::treemap::Item { tile: Tile::Panel, head: 26.0, rad: 10.0, ..item };
        let boxed = geo(vec![full, panel], vec![(g.container, disk, true)]);
        assert_eq!(mounts_in_view(&t, &boxed, t.root, rect, 1.0, &to_screen), vec![m(at, false, 10.0, 26.0)]);
        // inside a folder tile: framed where it is in there, with small corners
        let located = geo(vec![full], vec![(g.container, disk, false)]);
        assert_eq!(mounts_in_view(&t, &located, t.root, rect, 1.0, &to_screen), vec![m(at, false, 4.0, 0.0)]);
        // too small to frame, or not in the picture at all
        assert!(mounts_in_view(&t, &geo(vec![full], vec![(g.container, tr(0.0, 0.0, 5.0, 300.0), false)]), t.root, rect, 1.0, &to_screen).is_empty());
        assert!(mounts_in_view(&t, &geo(vec![full], vec![]), t.root, rect, 1.0, &to_screen).is_empty());
        // zoomed onto the disk or inside it: the whole picture, with the field's corners
        for loc in [g.container, g.fs_root, t.children(g.fs_root)[0]] {
            assert_eq!(mounts_in_view(&t, &geo(vec![full], vec![]), loc, rect, 1.0, &to_screen), vec![m(rect, true, 12.0, 0.0)]);
        }
        // its parent folder is outside
        let parent = t.parent(g.container).unwrap();
        assert!(mounts_in_view(&t, &geo(vec![full], vec![]), parent, rect, 1.0, &to_screen).is_empty());
        // a real picture of C: at the default levels: the disk sits deep inside a folder tile
        let real = strata_core::treemap::layout(&t, t.root, 800, 600, &Default::default());
        assert!(real.find_node(g.container).is_none());
        let ms = mounts_in_view(&t, &real, t.root, rect, 1.0, &to_screen);
        assert_eq!(ms.len(), 1);
        assert!(rect.contains_rect(ms[0].r) && !ms[0].inside);
    }

    #[test]
    fn mount_frames_keep_off_the_names_of_their_tile() {
        // a disk filling most of a folder tile whose name and size are at its top left
        let frame = Rect::from_min_max(pos2(104.0, 104.0), pos2(400.0, 500.0));
        let name = Rect::from_min_max(pos2(109.0, 108.0), pos2(190.0, 140.0));
        assert_eq!(frame_clear_of(frame, &[name]), Rect::from_min_max(pos2(104.0, 143.0), pos2(400.0, 500.0)));
        // a wide, low frame keeps more by starting right of the name
        let wide = Rect::from_min_max(pos2(104.0, 104.0), pos2(600.0, 160.0));
        assert_eq!(frame_clear_of(wide, &[name]), Rect::from_min_max(pos2(193.0, 104.0), pos2(600.0, 160.0)));
        // names elsewhere leave it be; so does a cut that would leave too little
        let away = Rect::from_min_max(pos2(420.0, 108.0), pos2(500.0, 140.0));
        assert_eq!(frame_clear_of(frame, &[away]), frame);
        let small = Rect::from_min_max(pos2(104.0, 104.0), pos2(200.0, 150.0));
        assert_eq!(frame_clear_of(small, &[name]), small);
    }

    #[test]
    fn distro_tags_go_into_the_header_when_it_has_room() {
        let r = Rect::from_min_max(pos2(100.0, 100.0), pos2(500.0, 400.0));
        let size = vec2(120.0, 22.0);
        // header strip, right-aligned and centred in it
        let name = Rect::from_min_max(pos2(100.0, 100.0), pos2(250.0, 126.0));
        assert_eq!(mount_tag_at(r, 26.0, size, &[name]), Some(Rect::from_min_size(pos2(374.0, 102.0), size)));
        // a long name fills the header: bottom right
        let long = Rect::from_min_max(pos2(100.0, 100.0), pos2(492.0, 126.0));
        assert_eq!(mount_tag_at(r, 26.0, size, &[long]), Some(Rect::from_min_size(pos2(374.0, 372.0), size)));
        // no header: top right unless a label is there
        assert_eq!(mount_tag_at(r, 0.0, size, &[]), Some(Rect::from_min_size(pos2(374.0, 106.0), size)));
        let label = Rect::from_min_max(pos2(380.0, 104.0), pos2(420.0, 118.0));
        assert_eq!(mount_tag_at(r, 0.0, size, &[label]), Some(Rect::from_min_size(pos2(374.0, 372.0), size)));
        // too small for it
        assert_eq!(mount_tag_at(Rect::from_min_size(r.min, vec2(130.0, 300.0)), 26.0, size, &[]), None);
        assert_eq!(mount_tag_at(Rect::from_min_size(r.min, vec2(300.0, 30.0)), 0.0, size, &[]), None);
        // then over the frame's right edge, from its left, on the map
        let map = Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 800.0));
        let narrow = Rect::from_min_size(r.min, vec2(80.0, 300.0));
        assert_eq!(mount_tag_over(narrow, 26.0, size, map), Some(Rect::from_min_size(pos2(106.0, 102.0), size)));
        let edge = Rect::from_min_max(pos2(940.0, 100.0), pos2(1000.0, 400.0));
        assert_eq!(mount_tag_over(edge, 0.0, size, map), Some(Rect::from_min_size(pos2(1000.0 - 6.0 - 120.0, 106.0), size)));
        assert_eq!(mount_tag_over(edge, 0.0, size, Rect::from_min_size(map.min, vec2(100.0, 800.0))), None);
    }

    #[test]
    fn card_text_says_what_a_tile_holds() {
        assert_eq!(pct_text(0, 100), "<0.1%");
        assert_eq!(pct_text(9, 10_000), "<0.1%");
        assert_eq!(pct_text(93, 1000), "9.3%");
        assert_eq!(pct_text(996, 10_000), "10%");
        assert_eq!(pct_text(42, 100), "42%");
        assert_eq!(pct_text(5, 0), "500%");
        assert_eq!(mostly(ColorMode::Type, Kind::Code as u8), "Mostly source code");
        assert_eq!(mostly(ColorMode::Type, Kind::Model as u8), "Mostly ML models");
        assert_eq!(mostly(ColorMode::Type, Kind::DiskImage as u8), "Mostly disk & VM images");
        assert_eq!(mostly(ColorMode::Type, Kind::Other as u8), "Mostly other files");
        assert_eq!(mostly(ColorMode::Age, 0), "Mostly changed in the past week");
        assert_eq!(mostly(ColorMode::Age, 5), "Mostly older than 2 years");
        assert_eq!(mostly(ColorMode::Age, strata_core::tree::AGE_UNKNOWN), "Mostly of unknown age");
        assert_eq!(mostly(ColorMode::Cleanup, strata_core::treemap::class::SAFE), "Mostly safe to clean");
        assert_eq!(mostly(ColorMode::Cleanup, strata_core::treemap::class::EXCLUDED), "Mostly excluded from insights");
        assert_eq!(mostly(ColorMode::Cleanup, strata_core::treemap::class::NOT_FLAGGED), "Mostly not flagged");
        assert_eq!(lower_first("Éclair"), "éclair");
        assert_eq!(lower_first("A"), "A");
        assert_eq!(lower_first(""), "");
    }

    #[test]
    fn card_hint_follows_what_a_click_and_the_wheel_do() {
        let name = |n: u32| format!("n{n}");
        // nothing selected: the top box, which the wheel zooms into too; the next click's after it
        assert_eq!(card_hint(&[1, 2, 3], None, None, Some(1), name, |_| true), ["Click to select n1, again for n2", "Scroll to zoom into n1"]);
        // one level deeper each click; the wheel still goes into the top box
        assert_eq!(card_hint(&[1, 2, 3], Some(1), None, Some(1), name, |_| true), ["Click to select n2, again for n3", "Scroll to zoom into n1"]);
        assert_eq!(card_hint(&[1, 2, 3], Some(2), None, Some(1), name, |_| true), ["Click to select n3", "Scroll to zoom into n1"]);
        // selected already: what the wheel does, or the menu
        assert_eq!(card_hint(&[1, 2, 3], Some(3), None, Some(1), name, |_| true), ["Scroll to zoom into n1"]);
        assert_eq!(card_hint(&[7], Some(7), None, None, name, |_| true), ["Right-click for actions"]);
        assert_eq!(card_hint(&[7], None, None, None, name, |_| true), ["Click to select n7"]);
        // the hovered folder tile is selected, or holds the selection under the pointer
        assert_eq!(card_hint(&[1, 2], Some(2), Some(true), Some(1), name, |_| true), ["Click again to go one level deeper", "Scroll to zoom into n1"]);
        // ... as deep as clicks go there
        assert_eq!(card_hint(&[1, 2], Some(9), Some(false), Some(1), name, |_| true), ["Scroll to zoom into n1"]);
        assert_eq!(card_hint(&[], None, None, None, name, |_| true), ["Right-click for actions"]);
        // too long for one line: what the next click selects on a line of its own
        let short = |s: &str| s.len() <= 30;
        assert_eq!(card_hint(&[1, 2, 3], None, None, Some(1), name, short), ["Click to select n1", "Click again for n2", "Scroll to zoom into n1"]);
        assert_eq!(card_hint(&[1, 2, 3], Some(2), None, None, name, short), ["Click to select n3"]);
    }

    #[test]
    fn the_card_names_the_tile_colour_unless_its_bytes_say_otherwise() {
        // a near tie: the colour the tile has
        assert_eq!(card_class(Some(1), &[(0, 136), (1, 134)]), Some(1));
        // clearly elsewhere: what it mostly holds
        assert_eq!(card_class(Some(1), &[(0, 136), (1, 60)]), Some(0));
        assert_eq!(card_class(Some(4), &[(0, 136), (1, 60)]), Some(0));
        // one side unknown
        assert_eq!(card_class(Some(2), &[]), Some(2));
        assert_eq!(card_class(None, &[(0, 10), (3, 20)]), Some(3));
        assert_eq!(card_class(None, &[]), None);
    }

    #[test]
    fn the_card_stays_beside_its_tile_and_off_the_pointer() {
        let map = Rect::from_min_max(pos2(0.0, 100.0), pos2(1000.0, 700.0));
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1600.0, 1000.0));
        let size = vec2(264.0, 230.0);
        // a small tile: to its right, at its top
        let tile = Rect::from_min_max(pos2(300.0, 200.0), pos2(400.0, 300.0));
        assert_eq!(card_at(tile, map, screen, size, tile.center()), pos2(410.0, 200.0));
        // by the right edge of the map: to its left
        let tile = Rect::from_min_max(pos2(850.0, 200.0), pos2(990.0, 300.0));
        assert_eq!(card_at(tile, map, screen, size, tile.center()), pos2(850.0 - 264.0 - 10.0, 200.0));
        // low on the map: moved up to stay on it
        let tile = Rect::from_min_max(pos2(300.0, 600.0), pos2(400.0, 690.0));
        assert_eq!(card_at(tile, map, screen, size, tile.center()), pos2(410.0, 700.0 - 230.0 - 6.0));
        // most of the map: inside it, top right, or top left with the pointer there
        let tile = Rect::from_min_max(pos2(6.0, 106.0), pos2(800.0, 694.0));
        assert_eq!(card_at(tile, map, screen, size, pos2(100.0, 600.0)), pos2(800.0 - 264.0 - 14.0, 120.0));
        assert_eq!(card_at(tile, map, screen, size, pos2(700.0, 150.0)), pos2(20.0, 120.0));
        // a map lower than the card: the screen sets the bounds
        let low = Rect::from_min_max(pos2(0.0, 600.0), pos2(1000.0, 800.0));
        let tile = Rect::from_min_max(pos2(300.0, 700.0), pos2(400.0, 790.0));
        let p = card_at(tile, low, screen, size, tile.center());
        assert_eq!(p.x, 410.0);
        assert!(p.y + size.y <= screen.max.y - 6.0);
        // whatever the case, not over the pointer
        for ptr in [pos2(10.0, 110.0), pos2(500.0, 400.0), pos2(990.0, 690.0)] {
            let tile = Rect::from_center_size(ptr, vec2(20.0, 20.0));
            assert!(!Rect::from_min_size(card_at(tile, map, screen, size, ptr), size).contains(ptr));
        }
    }

    #[test]
    fn marker_pills_and_bar_segments() {
        let map = Rect::from_min_max(pos2(0.0, 100.0), pos2(1000.0, 700.0));
        let size = vec2(120.0, 22.0);
        // above the ring when there is room, else below, else inside it; inside the map's width
        let ring = Rect::from_min_max(pos2(300.0, 300.0), pos2(400.0, 400.0));
        assert_eq!(pill_at(ring, map, size, &[], false), Some(pos2(300.0, 272.0)));
        assert_eq!(pill_at(Rect::from_min_max(pos2(300.0, 110.0), pos2(400.0, 200.0)), map, size, &[], false), Some(pos2(300.0, 206.0)));
        assert_eq!(pill_at(Rect::from_min_max(pos2(950.0, 300.0), pos2(990.0, 400.0)), map, size, &[], false), Some(pos2(1000.0 - 120.0 - 4.0, 272.0)));
        assert_eq!(pill_at(Rect::from_min_max(pos2(0.0, 110.0), pos2(1000.0, 700.0)), map, size, &[], false), Some(pos2(6.0, 700.0 - 22.0 - 6.0)));
        // off the names on the map: slid right past a short one, under the ring past a long one
        let short = Rect::from_min_max(pos2(290.0, 276.0), pos2(340.0, 292.0));
        assert_eq!(pill_at(ring, map, size, &[short], false), Some(pos2(346.0, 272.0)));
        let long = Rect::from_min_max(pos2(290.0, 276.0), pos2(420.0, 292.0));
        assert_eq!(pill_at(ring, map, size, &[long], false), Some(pos2(300.0, 406.0)));
        // names above and under a ring too small to hold it: none rather than over a name
        let under = Rect::from_min_max(pos2(250.0, 404.0), pos2(500.0, 420.0));
        assert_eq!(pill_at(ring, map, size, &[long, under], false), None);
        // ... unless it must show: over the ring, on the names
        assert_eq!(pill_at(ring, map, size, &[long, under], true), Some(pos2(300.0, 272.0)));
        let top = Rect::from_min_max(pos2(300.0, 104.0), pos2(400.0, 200.0));
        assert_eq!(pill_at(top, map, size, &[Rect::from_min_max(pos2(250.0, 204.0), pos2(500.0, 240.0))], true), Some(pos2(300.0, 206.0)));
        // a ring big enough: at its bottom left
        let (big, wide) = (Rect::from_min_max(pos2(300.0, 300.0), pos2(450.0, 460.0)), Rect::from_min_max(pos2(250.0, 276.0), pos2(800.0, 292.0)));
        assert_eq!(pill_at(big, map, size, &[wide, wide.translate(vec2(0.0, 194.0))], false), Some(pos2(306.0, 432.0)));
        // segments fill the bar with gaps, small ones keep 2 points
        let (a, b, c) = (Color32::RED, Color32::GREEN, Color32::BLUE);
        let segs = bar_segments(&[(a, 0.5), (b, 0.499), (c, 0.001)], 204.0, 2.0);
        assert_eq!(segs, vec![(0.0, 99.0, a), (101.0, 99.0, b), (202.0, 2.0, c)]);
        assert_eq!(bar_segments(&[(a, 1.0)], 236.0, 2.0), vec![(0.0, 236.0, a)]);
        assert!(bar_segments(&[], 236.0, 2.0).is_empty());
    }
}
