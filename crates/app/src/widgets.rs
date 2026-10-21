//! Small custom-painted widgets.

use crate::icons::{self, Icon};
use crate::theme::{font_semi, with_alpha, Pal};
use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{pos2, vec2, Align2, Color32, CornerRadius, FontId, Rect, Response, Sense, Stroke, StrokeKind, Ui};
use std::sync::Arc;

/// Lays out single-line text truncated with an ellipsis at `max_w`.
pub fn galley_trunc(ui: &Ui, text: &str, font: FontId, color: Color32, max_w: f32) -> Arc<egui::Galley> {
    let mut job = LayoutJob::single_section(text.to_string(), TextFormat { font_id: font, color, ..Default::default() });
    job.wrap = TextWrapping::truncate_at_width(max_w.max(8.0));
    ui.fonts_mut(|f| f.layout_job(job))
}

/// Paints text with an ellipsis if wider than `max_w`; returns used width.
pub fn text_trunc(ui: &Ui, pos: egui::Pos2, anchor: Align2, text: &str, font: FontId, color: Color32, max_w: f32) -> Rect {
    let g = galley_trunc(ui, text, font, color, max_w);
    let r = anchor.anchor_size(pos, g.size());
    ui.painter().galley(r.min, g, color);
    r
}

/// Middle ellipsis for paths: keeps the start and the tail.
pub fn middle_ellipsis(ui: &Ui, text: &str, font: &FontId, max_w: f32) -> String {
    let w = |s: &str| ui.fonts_mut(|f| f.layout_no_wrap(s.to_string(), font.clone(), Color32::WHITE).size().x);
    if w(text) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (1usize, chars.len());
    let mut best = String::from("…");
    while lo <= hi {
        let keep = (lo + hi) / 2;
        let head = keep * 2 / 5;
        let tail = keep - head;
        let s: String = chars[..head].iter().collect::<String>() + "…" + &chars[chars.len() - tail..].iter().collect::<String>();
        if w(&s) <= max_w {
            best = s;
            lo = keep + 1;
        } else {
            if keep == 0 {
                break;
            }
            hi = keep - 1;
        }
    }
    best
}

/// `head`, then " · " and as many whole `parts` as fit in `max_w` (joined by
/// ", ", at most 6 measured) and " +N" for the rest, `total` counting every
/// part (also those not passed). A part is never cut: just `head` when none fits.
pub fn fit_parts(ui: &Ui, head: &str, parts: &[&str], total: usize, font: &FontId, max_w: f32) -> String {
    fit_parts_by(head, parts, total, max_w, |s| ui.fonts_mut(|f| f.layout_no_wrap(s.to_string(), font.clone(), Color32::WHITE).size().x))
}

/// `fit_parts` measuring with `w`.
fn fit_parts_by(head: &str, parts: &[&str], total: usize, max_w: f32, w: impl Fn(&str) -> f32) -> String {
    let total = total.max(parts.len());
    let mut best = head.to_string();
    let mut s = format!("{head} · ");
    // the "+N" shrinks as parts join, so a longer line can fit where a shorter one did not
    for (k, p) in parts.iter().take(6).enumerate() {
        if k > 0 {
            s.push_str(", ");
        }
        s.push_str(p);
        let line = match total - k - 1 {
            0 => s.clone(),
            rest => format!("{s} +{rest}"),
        };
        if w(&line) <= max_w {
            best = line;
        }
    }
    best
}

pub fn icon_button(ui: &mut Ui, pal: &Pal, icon: Icon, tip: &str, size: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    let bg = if resp.is_pointer_button_down_on() {
        pal.card_hover
    } else if resp.hovered() {
        pal.hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    let col = if resp.hovered() { pal.text } else { pal.text2 };
    icons::paint(ui.painter(), rect.shrink(size * 0.24), icon, col);
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if !tip.is_empty() {
        resp.on_hover_text(tip)
    } else {
        resp
    }
}

/// Text button with optional leading icon. `kind`: 0 = secondary, 1 = primary (accent), 2 = danger, 3 = ghost.
pub fn button(ui: &mut Ui, pal: &Pal, icon: Option<Icon>, text: &str, kind: u8, enabled: bool) -> Response {
    let font = font_semi(13.0);
    let g = ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), font.clone(), Color32::PLACEHOLDER));
    let iw = if icon.is_some() { 16.0 + 6.0 } else { 0.0 };
    let w = g.size().x + iw + 24.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 30.0), if enabled { Sense::click() } else { Sense::hover() });
    let hovered = resp.hovered() && enabled;
    let (fill, fg, stroke) = match kind {
        1 => {
            let f = if hovered { crate::theme::mix(pal.accent, if pal.dark { Color32::WHITE } else { Color32::BLACK }, 0.1) } else { pal.accent };
            (f, pal.accent_text, Stroke::NONE)
        }
        2 => {
            let f = if hovered { crate::theme::mix(pal.danger, Color32::BLACK, 0.1) } else { pal.danger };
            (f, crate::theme::on_color(pal.danger), Stroke::NONE)
        }
        3 => (if hovered { pal.hover } else { Color32::TRANSPARENT }, pal.text, Stroke::NONE),
        _ => (if hovered { pal.card_hover } else { pal.card }, pal.text, Stroke::new(1.0, pal.border)),
    };
    let fill = if enabled { fill } else { with_alpha(fill, 0.45) };
    let fg = if enabled { fg } else { with_alpha(fg, 0.45) };
    ui.painter().rect(rect, CornerRadius::same(6), fill, stroke, StrokeKind::Inside);
    let mut x = rect.min.x + 12.0;
    if let Some(ic) = icon {
        icons::paint(ui.painter(), Rect::from_center_size(pos2(x + 8.0, rect.center().y), vec2(16.0, 16.0)), ic, fg);
        x += iw;
    }
    ui.painter().galley(pos2(x, rect.center().y - g.size().y / 2.0), g, fg);
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Clickable text in the accent color, like a web link: never selectable,
/// pointing-hand cursor and an underline on hover.
pub fn link(ui: &mut Ui, pal: &Pal, icon: Option<Icon>, text: &str, size: f32) -> Response {
    let g = ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), font_semi(size), Color32::PLACEHOLDER));
    let iw = if icon.is_some() { size + 4.0 } else { 0.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + iw, g.size().y + 4.0), Sense::click());
    let hov = resp.hovered() && resp.enabled();
    let col = if hov { crate::theme::mix(pal.accent, if pal.dark { Color32::WHITE } else { Color32::BLACK }, 0.18) } else { pal.accent };
    let y = rect.center().y - g.size().y / 2.0;
    if let Some(ic) = icon {
        icons::paint(ui.painter(), Rect::from_center_size(pos2(rect.min.x + size / 2.0, rect.center().y), vec2(size, size)), ic, col);
    }
    if hov {
        let base = y + g.size().y - 1.5;
        ui.painter().hline(rect.min.x + iw..=rect.max.x, base, Stroke::new(1.0, with_alpha(col, 0.7)));
    }
    ui.painter().galley(pos2(rect.min.x + iw, y), g, col);
    if resp.enabled() {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Rounded pill with tinted background.
pub fn pill(ui: &mut Ui, text: &str, color: Color32, solid: bool) -> Response {
    let font = font_semi(11.0);
    let g = ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), font, Color32::PLACEHOLDER));
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 14.0, 19.0), Sense::hover());
    let bg = if solid { color } else { with_alpha(color, 0.14) };
    ui.painter().rect_filled(rect, CornerRadius::same(10), bg);
    let fg = if solid { crate::theme::on_color(color) } else { color };
    ui.painter().galley(pos2(rect.min.x + 7.0, rect.center().y - g.size().y / 2.0), g, fg);
    resp
}

pub fn paint_pill(ui: &Ui, pos: egui::Pos2, text: &str, color: Color32) -> Rect {
    let font = font_semi(10.5);
    let g = ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), font, Color32::PLACEHOLDER));
    let rect = Rect::from_min_size(pos, vec2(g.size().x + 12.0, 17.0));
    ui.painter().rect_filled(rect, CornerRadius::same(9), with_alpha(color, 0.15));
    ui.painter().galley(pos2(rect.min.x + 6.0, rect.center().y - g.size().y / 2.0), g, color);
    rect
}

/// Horizontal bar for proportions.
pub fn bar(painter: &egui::Painter, rect: Rect, frac: f32, color: Color32, bg: Color32) {
    let r = CornerRadius::same((rect.height() / 2.0) as u8);
    painter.rect_filled(rect, r, bg);
    let f = frac.clamp(0.0, 1.0);
    if f > 0.0 {
        let w = (rect.width() * f).max(rect.height().min(rect.width()));
        painter.rect_filled(Rect::from_min_size(rect.min, vec2(w, rect.height())), r, color);
    }
}

/// Segmented control. Returns the newly selected index if changed.
pub fn segmented(ui: &mut Ui, pal: &Pal, items: &[&str], selected: usize) -> Option<usize> {
    segmented_pad(ui, pal, items, selected, 24.0, None)
}

/// `segmented` with `pad` points around each label and a tooltip on every segment.
pub fn segmented_pad(ui: &mut Ui, pal: &Pal, items: &[&str], selected: usize, pad: f32, tip: Option<&str>) -> Option<usize> {
    let font = font_semi(12.5);
    let widths: Vec<f32> = items.iter().map(|t| ui.fonts_mut(|f| f.layout_no_wrap(t.to_string(), font.clone(), pal.text).size().x) + pad).collect();
    let total: f32 = widths.iter().sum::<f32>() + 6.0;
    let (rect, _) = ui.allocate_exact_size(vec2(total, 30.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(8), pal.bar_bg);
    let mut x = rect.min.x + 3.0;
    let mut out = None;
    for (i, (t, w)) in items.iter().zip(widths.iter()).enumerate() {
        let r = Rect::from_min_size(pos2(x, rect.min.y + 3.0), vec2(*w, 24.0));
        let mut resp = ui.interact(r, ui.scope_id().with(("seg", i, *t)), Sense::click());
        if i != selected {
            resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        if let Some(t) = tip {
            resp = resp.on_hover_text(t);
        }
        if i == selected {
            // the dark theme's raised surface is too close to the track to tell
            let on = if pal.dark { crate::theme::mix(pal.card_hover, Color32::WHITE, 0.07) } else { pal.raised };
            ui.painter().rect(r, CornerRadius::same(6), on, Stroke::new(1.0, pal.border_soft), StrokeKind::Inside);
        } else if resp.hovered() {
            ui.painter().rect_filled(r, CornerRadius::same(6), pal.hover);
        }
        let col = if i == selected { pal.text } else { pal.text2 };
        ui.painter().text(r.center(), Align2::CENTER_CENTER, *t, font.clone(), col);
        if resp.clicked() && i != selected {
            out = Some(i);
        }
        x += w;
    }
    out
}

/// Checkbox drawn in Fluent style.
pub fn check(ui: &mut Ui, pal: &Pal, on: bool, rect: Rect, hovered: bool) {
    let r = Rect::from_center_size(rect.center(), vec2(16.0, 16.0));
    if on {
        ui.painter().rect_filled(r, CornerRadius::same(4), pal.accent);
        icons::paint(ui.painter(), r.shrink(1.5), Icon::Check, pal.accent_text);
    } else {
        ui.painter().rect(r, CornerRadius::same(4), if hovered { pal.hover } else { Color32::TRANSPARENT }, Stroke::new(1.2, pal.text3), StrokeKind::Inside);
    }
}

/// Checkbox with a third, mixed state (`None`) for "some of these".
pub fn check3(ui: &mut Ui, pal: &Pal, on: Option<bool>, rect: Rect, hovered: bool) {
    match on {
        Some(on) => check(ui, pal, on, rect, hovered),
        None => {
            let r = Rect::from_center_size(rect.center(), vec2(16.0, 16.0));
            ui.painter().rect_filled(r, CornerRadius::same(4), pal.accent);
            ui.painter().hline(r.min.x + 4.0..=r.max.x - 4.0, r.center().y, Stroke::new(1.8, pal.accent_text));
        }
    }
}

/// A colored dot and its label as one unit, so wrapping never separates them.
pub fn dot_label(ui: &mut Ui, dot: Color32, text: &str, size: f32, color: Color32) {
    let g = ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), crate::theme::font(size), Color32::PLACEHOLDER));
    let (r, _) = ui.allocate_exact_size(vec2(g.size().x + 16.0, g.size().y.max(14.0)), Sense::hover());
    ui.painter().circle_filled(pos2(r.min.x + 4.0, r.center().y), 4.0, dot);
    ui.painter().galley(pos2(r.min.x + 13.0, r.center().y - g.size().y / 2.0), g, color);
}

/// Checkbox with a wrapping label, same look as the list checkboxes.
pub fn check_row(ui: &mut Ui, pal: &Pal, on: &mut bool, text: &str, size: f32) -> egui::Response {
    let w = (ui.available_width() - 26.0).max(60.0);
    let galley = ui.fonts_mut(|f| f.layout(text.to_string(), crate::theme::font(size), pal.text, w));
    let line_h = ui.fonts_mut(|f| f.row_height(&crate::theme::font(size)));
    let pad = ((18.0 - line_h) / 2.0).max(0.0);
    let (r, mut resp) = ui.allocate_exact_size(vec2(galley.size().x + 26.0, (galley.size().y + 2.0 * pad).max(18.0)), Sense::click());
    check(ui, pal, *on, Rect::from_center_size(pos2(r.min.x + 8.0, r.min.y + 9.0), vec2(16.0, 16.0)), resp.hovered());
    ui.painter().galley(pos2(r.min.x + 26.0, r.min.y + pad), galley, pal.text);
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    resp
}

/// Radio button with a label.
pub fn radio(ui: &mut Ui, pal: &Pal, on: bool, text: &str, size: f32) -> egui::Response {
    let galley = ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), crate::theme::font(size), pal.text));
    let (r, resp) = ui.allocate_exact_size(vec2(galley.size().x + 26.0, galley.size().y.max(18.0)), Sense::click());
    let c = pos2(r.min.x + 8.0, r.center().y);
    if on {
        ui.painter().circle_filled(c, 8.0, pal.accent);
        ui.painter().circle_filled(c, 3.2, pal.accent_text);
    } else {
        ui.painter().circle(c, 7.4, if resp.hovered() { pal.hover } else { Color32::TRANSPARENT }, Stroke::new(1.2, pal.text3));
    }
    ui.painter().galley(pos2(r.min.x + 26.0, r.center().y - galley.size().y / 2.0), galley, pal.text);
    resp
}

/// Small treemap logo (matches the app icon).
pub fn logo(p: &egui::Painter, rect: Rect) {
    let s = rect.width() / 24.0;
    let o = rect.min;
    let r = |x0: f32, y0: f32, x1: f32, y1: f32, c: Color32| {
        p.rect_filled(Rect::from_min_max(pos2(o.x + x0 * s, o.y + y0 * s), pos2(o.x + x1 * s, o.y + y1 * s)), CornerRadius::same((1.6 * s) as u8), c);
    };
    r(1.5, 1.5, 13.5, 13.5, Color32::from_rgb(0x4C, 0xA8, 0xFF));
    r(14.5, 1.5, 22.5, 8.5, Color32::from_rgb(0x9B, 0x5D, 0xE5));
    r(14.5, 9.5, 22.5, 13.5, Color32::from_rgb(0x3D, 0xDC, 0x97));
    r(1.5, 14.5, 9.5, 22.5, Color32::from_rgb(0xFF, 0x9F, 0x1C));
    r(10.5, 14.5, 17.5, 22.5, Color32::from_rgb(0xF1, 0x5B, 0xB5));
    r(18.5, 14.5, 22.5, 22.5, Color32::from_rgb(0x2E, 0xC4, 0xB6));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_parts_keeps_whole_parts_and_counts_the_rest() {
        // one unit per char
        let w = |s: &str| s.chars().count() as f32;
        let parts = ["ISOs", "Downloads", "Ubuntu-24.04 isos"];
        let fit = |max: f32, total: usize| fit_parts_by("3 copies", &parts, total, max, w);
        assert_eq!(fit(100.0, 3), "3 copies · ISOs, Downloads, Ubuntu-24.04 isos");
        // never a cut part: the ones left out are counted
        assert_eq!(fit(40.0, 3), "3 copies · ISOs, Downloads +1");
        assert_eq!(fit(20.0, 3), "3 copies · ISOs +2");
        assert_eq!(fit(12.0, 3), "3 copies");
        // the count covers parts not passed to measure
        assert_eq!(fit(100.0, 9), "3 copies · ISOs, Downloads, Ubuntu-24.04 isos +6");
        assert_eq!(fit_parts_by("2 of 9 here", &[], 0, 100.0, w), "2 of 9 here");
        // at most 6 measured
        let many = ["a"; 8];
        assert_eq!(fit_parts_by("h", &many, 8, 100.0, w), "h · a, a, a, a, a, a +2");
    }
}
