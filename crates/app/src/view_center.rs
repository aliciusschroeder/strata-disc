//! Location bar, tree table, search results and treemap.

use crate::app::{now_min, Act, Msg, StrataApp};
use crate::icons::{self, Icon};
use crate::state::*;
use crate::theme::{font, font_semi, kind_color, with_alpha};
use crate::treemap::{self, ColorMode};
use crate::widgets;
use egui::{pos2, vec2, Align2, Color32, CornerRadius, Rect, Sense, Stroke, StrokeKind, Ui};
use rustc_hash::FxHashSet;
use std::sync::Arc;
use strata_core::fmt;
use strata_core::kind::Kind;
use strata_core::tree::{flags, Tree};

pub const ROW_H: f32 = 28.0;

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
        // the table never takes more than ~55% of the height on small windows
        let avail_h = ui.available_height();
        let tree_h = self.settings.tree_h.min(avail_h * 0.55).max(120.0);
        let resp =
            egui::Panel::top("tree-panel").resizable(true).default_size(tree_h).size_range(120.0..=(avail_h - 140.0).max(160.0)).frame(egui::Frame::new().fill(pal.bg)).show(
                ui,
                |ui| {
                    if self.search.active {
                        self.search_results(ui);
                    } else {
                        self.tree_table(ui, &tree);
                    }
                },
            );
        let h = resp.response.rect.height();
        if (h - self.settings.tree_h).abs() > 1.0 {
            self.settings.tree_h = h;
        }
        let rect = ui.available_rect_before_wrap();
        let tm_rect = Rect::from_min_max(pos2(rect.min.x + 10.0, rect.min.y + 6.0), pos2(rect.max.x - 10.0, rect.max.y - 34.0));
        self.treemap_widget(ui, tm_rect, &tree);
        let lg = Rect::from_min_max(pos2(tm_rect.min.x, tm_rect.max.y + 6.0), pos2(tm_rect.max.x, rect.max.y - 6.0));
        self.treemap_legend(ui, lg);
    }

    /// Key for the active color lens; file types can be clicked to filter.
    fn treemap_legend(&mut self, ui: &mut Ui, r: Rect) {
        let pal = self.pal;
        let mut x = r.min.x + 2.0;
        let cy = r.center().y;
        let mut entries: Vec<(String, Color32, Option<Kind>)> = Vec::new();
        if let Some(k) = self.tm.kind_filter {
            let label = format!("Showing {}", k.label());
            let g = widgets::galley_trunc(ui, &label, font_semi(12.0), pal.text, 260.0);
            let cr = Rect::from_min_size(pos2(x, cy - 11.0), vec2(g.size().x + 40.0, 22.0));
            let resp = ui.interact(cr, ui.scope_id().with("kind-chip"), Sense::click());
            ui.painter().rect(cr, CornerRadius::same(11), with_alpha(kind_color(k), 0.22), Stroke::new(1.0, with_alpha(kind_color(k), 0.7)), StrokeKind::Inside);
            ui.painter().galley(pos2(cr.min.x + 10.0, cy - g.size().y / 2.0), g, pal.text);
            icons::paint(ui.painter(), Rect::from_min_size(pos2(cr.max.x - 22.0, cy - 6.0), vec2(12.0, 12.0)), Icon::Close, pal.text2);
            if resp.on_hover_text("Show all file types (Esc)").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.tm.kind_filter = None;
            }
            x = cr.max.x + 12.0;
        }
        if self.search.active {
            // what this drive's treemap highlights: every match, or the largest ones when capped
            let (shown, total) = self.search.per_vol.iter().find(|(v, _)| *v == self.cur).map(|(_, r)| (r.hits.len(), r.total_hits)).unwrap_or((0, 0));
            let text = if shown < total {
                format!("Highlighting the {} largest of {} matches", fmt::count(shown as u64), fmt::count(total as u64))
            } else {
                format!("Highlighting {} match{}", fmt::count(total as u64), if total == 1 { "" } else { "es" })
            };
            ui.painter().text(pos2(x, cy), Align2::LEFT_CENTER, text, font(12.0), pal.text2);
            return;
        }
        match self.settings.color_mode {
            ColorMode::Type => {
                if let Some(l) = &self.tm.layout {
                    for (k, share) in l.kinds.iter().take(8) {
                        if *share < 0.01 {
                            break;
                        }
                        entries.push((format!("{} {:.0}%", k.label(), share * 100.0), kind_color(*k), Some(*k)));
                    }
                }
            }
            ColorMode::Age => {
                for (label, c) in crate::treemap::AGE_LEGEND.iter() {
                    entries.push((label.to_string(), *c, None));
                }
            }
            ColorMode::Cleanup => {
                for s in [strata_core::insights::Safety::Safe, strata_core::insights::Safety::Rebuild, strata_core::insights::Safety::Review, strata_core::insights::Safety::Info] {
                    entries.push((s.label().to_string(), pal.safety(s), None));
                }
                entries.push(("Not flagged".into(), if pal.dark { Color32::from_rgb(0x4A, 0x4C, 0x52) } else { Color32::from_rgb(0xB8, 0xBA, 0xC2) }, None));
            }
        }
        for (label, c, k) in entries {
            let g = widgets::galley_trunc(ui, &label, font(12.0), pal.text2, 200.0);
            let w = g.size().x + 22.0;
            if x + w > r.max.x {
                break;
            }
            let er = Rect::from_min_size(pos2(x, cy - 10.0), vec2(w, 20.0));
            let resp = ui.interact(er, ui.scope_id().with(("legend", &label)), if k.is_some() { Sense::click() } else { Sense::hover() });
            if resp.hovered() && k.is_some() {
                ui.painter().rect_filled(er.expand2(vec2(3.0, 1.0)), CornerRadius::same(5), pal.hover);
            }
            ui.painter().rect_filled(Rect::from_min_size(pos2(x, cy - 5.0), vec2(10.0, 10.0)), CornerRadius::same(3), c);
            ui.painter().galley(pos2(x + 16.0, cy - g.size().y / 2.0), g, pal.text2);
            if let Some(k) = k {
                if resp.on_hover_text("Click to highlight only this type").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.tm.kind_filter = if self.tm.kind_filter == Some(k) { None } else { Some(k) };
                }
            }
            x += w + 12.0;
        }
    }

    fn empty_state(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let r = ui.max_rect();
        let c = r.center();
        let vi = self.cur;
        let name = self.vol().map(|v| v.name.clone()).unwrap_or_default();
        match self.vol().map(|v| v.scan.clone()) {
            Some(ScanState::Scanning { prog, started }) => {
                use std::sync::atomic::Ordering::Relaxed;
                let total = prog.total.load(Relaxed);
                let done = prog.done.load(Relaxed);
                let secs = started.elapsed().as_secs_f64();
                icons::spinner(ui.painter(), Rect::from_center_size(pos2(c.x, c.y - 70.0), vec2(36.0, 36.0)), pal.accent, secs);
                ui.painter().text(pos2(c.x, c.y - 24.0), Align2::CENTER_CENTER, format!("Scanning {name}"), font_semi(20.0), pal.text);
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
                            if self.elevated { "" } else { " · running as administrator is about 10× faster" }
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
                ui.painter().text(c, Align2::CENTER_CENTER, format!("Could not scan {name}"), font_semi(20.0), pal.text);
                ui.painter().text(pos2(c.x, c.y + 28.0), Align2::CENTER_CENTER, e, font(13.0), pal.text3);
                let br = Rect::from_center_size(pos2(c.x, c.y + 74.0), vec2(110.0, 32.0));
                if ui.put(br, |ui: &mut Ui| widgets::button(ui, &pal, Some(Icon::Refresh), "Try again", 0, true)).clicked() {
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
        let (can_back, can_fwd, loc) = {
            let v = &self.vols[vi].view;
            (!v.back.is_empty(), !v.fwd.is_empty(), v.location)
        };
        for (icon, tip, enabled, act) in [
            (Icon::ArrowLeft, "Back (Alt+Left)", can_back, 0),
            (Icon::ArrowRight, "Forward (Alt+Right)", can_fwd, 1),
            (Icon::ArrowUp, "Up one level (Backspace)", t.parent(loc).is_some(), 2),
        ] {
            let r = Rect::from_min_size(pos2(x, cy - 15.0), vec2(30.0, 30.0));
            let resp = ui.interact(r, ui.scope_id().with(("nav", act)), if enabled { Sense::click() } else { Sense::hover() });
            if resp.hovered() && enabled {
                ui.painter().rect_filled(r, CornerRadius::same(6), pal.hover);
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            icons::paint(ui.painter(), r.shrink(8.0), icon, if enabled { pal.text2 } else { with_alpha(pal.text3, 0.5) });
            if resp.on_hover_text(tip).clicked() {
                self.acts.push(match act {
                    0 => Act::Back,
                    1 => Act::Forward,
                    _ => Act::ZoomOut,
                });
            }
            x += 32.0;
        }
        x += 6.0;
        // breadcrumb
        let mut chain: Vec<u32> = t.ancestors(loc).collect();
        chain.reverse();
        chain.push(loc);
        let right_controls = if rect.width() < 720.0 { 220.0 } else { 300.0 };
        let avail_all = rect.max.x - right_controls - x;
        let crumb_r = Rect::from_min_max(pos2(x, cy - 15.0), pos2(x + avail_all, cy + 15.0));
        ui.painter().rect(crumb_r, CornerRadius::same(7), pal.card, Stroke::new(1.0, pal.border_soft), StrokeKind::Inside);
        // size of the location, right-aligned inside the bar; the path gets the rest
        let nd = t.node(loc);
        let files: u64 = if nd.flags & flags::CONTAINER != 0 { t.children(loc).iter().map(|&c| t.node(c).files as u64).sum() } else { nd.files as u64 };
        let info = if avail_all > 420.0 { format!("{}  ·  {}", fmt::size(nd.alloc), fmt::count_of(files, "file", "files")) } else { fmt::size(nd.alloc) };
        let info_g = ui.fonts_mut(|f| f.layout_no_wrap(info, font(12.5), pal.text3));
        let info_w = info_g.size().x;
        ui.painter().galley(pos2(crumb_r.max.x - 10.0 - info_w, cy - info_g.size().y / 2.0), info_g, pal.text3);
        let avail = (avail_all - info_w - 24.0).max(60.0);
        let mut items: Vec<(u32, String)> = chain
            .iter()
            .map(|&n| {
                let nd = t.node(n);
                let name = if n == t.root {
                    t.info.label.clone()
                } else if nd.flags & flags::FS_ROOT != 0 && nd.flags & flags::LINUX != 0 {
                    t.graft_of(n).map(|g| format!("{} /", g.distro)).unwrap_or_else(|| "/".into())
                } else {
                    t.name(n).to_string()
                };
                (n, name)
            })
            .collect();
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
                                self.acts.push(Act::Zoom(vi, *hn, None));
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
            if n != loc && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.acts.push(Act::Zoom(vi, n, None));
            }
            cx += w;
            if k != last {
                icons::paint(ui.painter(), Rect::from_min_size(pos2(cx + 2.0, cy - 6.0), vec2(12.0, 12.0)), Icon::ChevronRight, pal.text3);
                cx += sep_w;
            }
        }
        // color mode
        let modes = ["Type", "Age", "Cleanup"];
        let sel = match self.settings.color_mode {
            ColorMode::Type => 0,
            ColorMode::Age => 1,
            ColorMode::Cleanup => 2,
        };
        let seg_r = Rect::from_min_size(pos2(rect.max.x - right_controls + 16.0, cy - 15.0), vec2(right_controls - 26.0, 30.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(seg_r).layout(egui::Layout::left_to_right(egui::Align::Center)));
        if right_controls > 250.0 {
            child.label(egui::RichText::new("Color").font(font(12.5)).color(pal.text3));
        }
        if let Some(i) = widgets::segmented(&mut child, &pal, &modes, sel) {
            self.settings.color_mode = match i {
                0 => ColorMode::Type,
                1 => ColorMode::Age,
                _ => ColorMode::Cleanup,
            };
        }
    }

    /// True when the rows changed.
    fn rebuild_rows(&mut self, t: &Tree) -> bool {
        let vi = self.cur;
        let gen = self.vols[vi].gen;
        let v = &mut self.vols[vi].view;
        let key = (gen, v.expand_gen, v.sort, v.asc);
        if v.rows_key == key && !v.rows.is_empty() {
            return false;
        }
        v.rows_key = key;
        v.rows.clear();
        let sort = v.sort;
        let asc = v.asc;
        let mut stack: Vec<(u32, u16)> = vec![(t.root, 0)];
        while let Some((n, d)) = stack.pop() {
            v.rows.push((n, d));
            if v.expanded.contains(&n) {
                let mut kids: Vec<u32> = t.children(n).iter().copied().filter(|&c| t.node(c).flags & flags::DELETED == 0).collect();
                match sort {
                    Sort::Size => {}
                    Sort::Name => kids.sort_by(|&a, &b| cmp_ci(t.name_bytes(a), t.name_bytes(b))),
                    Sort::Files => kids.sort_by(|&a, &b| t.node(b).files.cmp(&t.node(a).files)),
                    Sort::Modified => kids.sort_by(|&a, &b| t.node(b).mtime.cmp(&t.node(a).mtime)),
                }
                // each column starts in its natural order: A→Z, largest, most files, newest
                if asc {
                    kids.reverse();
                }
                for &c in kids.iter().rev() {
                    stack.push((c, d + 1));
                }
            }
            if v.rows.len() > 2_000_000 {
                break;
            }
        }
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
            if let Some(idx) = self.vols[vi].view.rows.iter().position(|r| r.0 == target) {
                let v = &self.vols[vi].view;
                let y = idx as f32 * ROW_H;
                if y < v.tree_offset || y + ROW_H > v.tree_offset + v.tree_view_h {
                    force_offset = Some((y - v.tree_view_h * 0.4).max(0.0));
                }
            }
        } else if let Some((n, frac)) = self.vols[vi].view.keep_top {
            // the tree changed under the table: the same rows stay in view; set
            // again a frame later, as egui bounds the offset by last frame's rows
            if let Some(idx) = self.vols[vi].view.rows.iter().position(|r| r.0 == n) {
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
                let (n, depth) = self.vols[vi].view.rows[i];
                self.tree_row(ui, t, n, depth, &cols);
            }
        });
        let v = &mut self.vols[vi].view;
        v.tree_offset = out.state.clamped_offset().y;
        v.tree_view_h = out.inner_rect.height();
        v.top = v.rows.get((v.tree_offset / ROW_H) as usize).map(|r| (r.0, v.tree_offset % ROW_H));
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

    pub(crate) fn node_icon(&self, p: &egui::Painter, r: Rect, t: &Tree, n: u32) {
        let pal = self.pal;
        let nd = t.node(n);
        if nd.flags & flags::FS_ROOT != 0 && nd.flags & flags::LINUX != 0 {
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
            if ui.button("Show in Explorer").clicked() {
                self.acts.push(Act::Explorer(path.clone()));
                ui.close();
            }
            if !nd.is_dir() && ui.button("Open").clicked() {
                self.acts.push(Act::Open(path.clone()));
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
            } else if nd.is_dir() && ui.button("Open terminal here").clicked() {
                self.acts.push(Act::Terminal(path.clone()));
                ui.close();
            }
            if ui.button("Copy path").clicked() {
                self.acts.push(Act::Copy(path.clone()));
                ui.close();
            }
            if t.graft_of(n).is_none() && ui.button("Properties").clicked() {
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
                // the root stands for the whole tab: a drive, or the folder it scanned
                let root = n == t.root;
                let drive = root && self.vols[vi].kind != VolKind::Folder;
                let scope = if root { ReportScope::Drive(vi) } else { ReportScope::Folder(vi, n) };
                let label = if drive { "Export drive report" } else { "Export folder report" };
                if ui.add_enabled(!self.report_busy, egui::Button::new(label)).on_hover_text(report::tip(drive)).on_disabled_hover_text("A report is being written").clicked() {
                    self.acts.push(Act::Report(scope));
                    ui.close();
                }
            }
            if n != t.root && nd.flags & (flags::FS_ROOT | flags::CONTAINER) == 0 {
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
            let what = if self.vols[vi].kind == VolKind::Folder { "folder" } else { "drive" };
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
        let cur_idx = v.selected.filter(|&s| (s as usize) < t.nodes.len()).map(|s| shown_row(&t, &v.expanded, s)).and_then(|s| rows.iter().position(|r| r.0 == s)).unwrap_or(0);
        let page = (v.tree_view_h / ROW_H).max(1.0) as usize;
        let sel = rows[cur_idx].0;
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
            let n = rows[ti].0;
            self.acts.push(Act::Select(vi, n, true));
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

    fn treemap_widget(&mut self, ui: &mut Ui, rect: Rect, t: &Arc<Tree>) {
        let pal = self.pal;
        let vi = self.cur;
        let ppp = ui.ctx().pixels_per_point();
        let w = (rect.width() * ppp).round().max(1.0) as usize;
        let h = (rect.height() * ppp).round().max(1.0) as usize;
        let loc = self.vols[vi].view.location;
        let hl_gen = if self.search.active { self.search.hl_gen } else { 0 };
        let key = TmKey {
            vol: vi,
            gen: self.vols[vi].gen,
            root: loc,
            w,
            h,
            mode: self.settings.color_mode,
            hl_gen,
            cleanup_gen: if self.settings.color_mode == ColorMode::Cleanup { self.vols[vi].analysis_seq } else { 0 },
            show_free: self.settings.show_free,
            dark: self.dark,
            kind: self.tm.kind_filter.map(|k| k as u8),
        };
        let cleanup_ready = self.settings.color_mode != ColorMode::Cleanup || self.vols[vi].analysis.is_some();
        // a picture shown recently: swap it in without rendering
        if self.tm.key != Some(key) {
            if let Some(pos) = self.tm.cache.iter().position(|c| c.0 == key) {
                let (k, tex, l) = self.tm.cache.remove(pos);
                if let (Some(ok), Some(otex), Some(ol)) = (self.tm.key, self.tm.tex.take(), self.tm.layout.take()) {
                    self.tm.cache.push((ok, otex, ol));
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
        if self.tm.key != Some(key) && self.tm.pending.is_none() && cleanup_ready {
            self.tm.pending = Some(key);
            let reuse = self.tm.layout.clone().filter(|_| self.tm.key.map(|k| k.vol == vi).unwrap_or(false));
            let geo_key = (self.vols[vi].gen, self.settings.show_free);
            let params = treemap::Params {
                mode: self.settings.color_mode,
                dark: self.dark,
                now: self.now_m(),
                cleanup: self.vols[vi].cleanup.clone(),
                highlight: if self.search.active { self.search.hl.clone() } else { None },
                kind_filter: self.tm.kind_filter,
                show_free: self.settings.show_free,
                pal,
            };
            let t2 = t.clone();
            let tx = self.tx.clone();
            let ctx = ui.ctx().clone();
            let dom = self.tm.dom.as_ref().filter(|d| d.0 == vi && d.1 == self.vols[vi].gen).map(|d| d.2.clone());
            rayon::spawn(move || {
                let t0 = std::time::Instant::now();
                let r = treemap::render(&t2, loc, w, h, &params, geo_key, reuse, dom);
                let ms = t0.elapsed().as_millis() as u64;
                RENDER_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
                let _ = tx.send(Msg::Treemap(key, r));
                ctx.request_repaint();
            });
        }
        self.tm.render_ms = RENDER_MS.load(std::sync::atomic::Ordering::Relaxed);
        let resp = ui.interact(rect, ui.scope_id().with("treemap"), Sense::click());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, CornerRadius::same(8), pal.treemap_bg);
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
        let current = self.tm.key.map(|k| k.vol == vi && k.root == loc && k.gen == self.vols[vi].gen).unwrap_or(false);
        if !current || drew_anim {
            return;
        }
        let sx = rect.width() / layout.w as f32;
        let sy = rect.height() / layout.h as f32;
        let to_screen = |r: &treemap::TmRect| Rect::from_min_max(pos2(rect.min.x + r.x0 * sx, rect.min.y + r.y0 * sy), pos2(rect.min.x + r.x1 * sx, rect.min.y + r.y1 * sy));
        // labels for big top-level folders
        let labels = self.treemap_labels(ui, &p, &layout, t, &to_screen);
        // selection outline: the selected item or its closest ancestor drawn
        let sel_r = self.vols[vi].view.selected.and_then(|sel| {
            let mut target = Some(sel);
            while let Some(s) = target {
                if let Some(idx) = layout.find_node(s) {
                    return Some(to_screen(&layout.items[idx].r));
                }
                target = t.parent(s).filter(|&x| x != loc && t.is_ancestor(loc, x));
            }
            None
        });
        let on_sel = |r: &Rect| sel_r.is_some_and(|s| (s.min - r.min).length() + (s.max - r.max).length() < 1.0);
        // mounted file systems: a dark edge under the selection outline, dashes and a tag over it;
        // on a selected disk the frame moves inward so the outline stays whole
        let mounts = mounts_in_view(t, &layout, loc, rect, &to_screen);
        for (r, _, _) in &mounts {
            p.rect_stroke(*r, CornerRadius::ZERO, Stroke::new(if on_sel(r) { 5.0 } else { 3.0 }, Color32::from_black_alpha(150)), StrokeKind::Inside);
        }
        if let Some(r) = sel_r {
            p.rect_stroke(r, CornerRadius::ZERO, Stroke::new(2.0, pal.accent), StrokeKind::Inside);
        }
        self.mount_marks(ui, &p, &mounts, &labels, &on_sel);
        // external hover (from tree/insights)
        if let Some((hv, hn)) = self.hover_node {
            if hv == vi && !resp.hovered() && hn != loc {
                if let Some(idx) = layout.find_node(hn).filter(|&i| i != 0) {
                    let r = to_screen(&layout.items[idx].r);
                    p.rect_filled(r, CornerRadius::ZERO, with_alpha(Color32::WHITE, 0.18));
                    p.rect_stroke(r, CornerRadius::ZERO, Stroke::new(2.0, Color32::WHITE), StrokeKind::Inside);
                }
            }
        }
        // hover
        if let Some(pos) = resp.hover_pos() {
            let px = (pos.x - rect.min.x) / sx;
            let py = (pos.y - rect.min.y) / sy;
            if let Some(idx) = layout.hit(px, py) {
                let path = layout.path_to(idx);
                let it = layout.items[idx];
                let r = to_screen(&it.r);
                p.rect_stroke(r, CornerRadius::ZERO, Stroke::new(1.5, Color32::WHITE), StrokeKind::Inside);
                if path.len() > 2 {
                    let top = layout.items[path[1]];
                    p.rect_stroke(to_screen(&top.r), CornerRadius::ZERO, Stroke::new(1.0, with_alpha(Color32::WHITE, 0.55)), StrokeKind::Inside);
                }
                self.treemap_tooltip(ui, pos, t, &layout, idx, loc);
                if resp.clicked() {
                    // first click picks the item at this level, each further click one level deeper;
                    // a double-click picks the item right under the pointer and does not zoom
                    // (Enter, the tree and the wheel do); its first click only revealed an ancestor
                    let mut chain: Vec<u32> = Vec::with_capacity(path.len());
                    for &pi in path.iter().skip(1) {
                        let n = layout.items[pi].node;
                        if chain.last() != Some(&n) {
                            chain.push(n);
                        }
                    }
                    let sel = self.vols[vi].view.selected;
                    let pick = match sel.and_then(|s| chain.iter().position(|&n| n == s)) {
                        _ if resp.double_clicked() => chain.last().copied().unwrap_or(it.node),
                        Some(k) => chain[(k + 1).min(chain.len() - 1)],
                        None => chain.first().copied().unwrap_or(it.node),
                    };
                    self.acts.push(Act::Select(vi, pick, true));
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
                    if t.node(target.node).child_count > 0 && !target.lumped {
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
                    self.tm.menu_node = Some((vi, self.vols[vi].gen, it.node));
                }
            }
        }
        // the menu stays open while the pointer is on it, off the treemap
        if let Some((mv, mg, node)) = self.tm.menu_node {
            if mv == vi && mg == self.vols[vi].gen {
                resp.context_menu(|ui| self.node_menu(ui, vi, t, node));
            }
        }
    }

    /// Names of the big folders; returns where the labels went.
    fn treemap_labels(&self, ui: &Ui, p: &egui::Painter, layout: &treemap::Layout, t: &Tree, to_screen: &dyn Fn(&treemap::TmRect) -> Rect) -> Vec<Rect> {
        let mut drawn = Vec::new();
        let root = &layout.items[0];
        if root.count == 0 {
            return drawn;
        }
        for i in root.first..root.first + root.count {
            let it = &layout.items[i as usize];
            let r = to_screen(&it.r);
            if r.width() < 64.0 || r.height() < 24.0 || it.lumped {
                continue;
            }
            let nd = t.node(it.node);
            let name = display_name(t, it.node);
            // the size always shows; the name gets what is left
            let sg = crate::widgets::galley_trunc(ui, &fmt::size(nd.alloc), font(11.5), with_alpha(Color32::WHITE, 0.85), 80.0);
            let g = crate::widgets::galley_trunc(ui, &name, font_semi(11.5), Color32::WHITE, (r.width() - 24.0 - sg.size().x).max(16.0));
            let lr = Rect::from_min_size(pos2(r.min.x + 4.0, r.min.y + 4.0), vec2(g.size().x + sg.size().x + 14.0, g.size().y.max(sg.size().y) + 4.0));
            p.rect_filled(lr, CornerRadius::same(4), Color32::from_black_alpha(130));
            p.galley(pos2(lr.min.x + 4.0, lr.min.y + 2.0), g.clone(), Color32::WHITE);
            p.galley(pos2(lr.min.x + 10.0 + g.size().x, lr.min.y + 2.0), sg, with_alpha(Color32::WHITE, 0.85));
            drawn.push(lr);
            // second level labels in large areas
            if it.count > 0 && r.width() > 220.0 && r.height() > 120.0 {
                for j in it.first..it.first + it.count {
                    let c = &layout.items[j as usize];
                    let cr = to_screen(&c.r);
                    if cr.width() < 90.0 || cr.height() < 40.0 || c.lumped || !t.node(c.node).is_dir() {
                        continue;
                    }
                    if cr.min.y < lr.max.y + 2.0 && cr.min.x < lr.max.x {
                        continue;
                    }
                    let g2 = crate::widgets::galley_trunc(ui, &display_name(t, c.node), font(11.0), Color32::WHITE, cr.width() - 12.0);
                    let lr2 = Rect::from_min_size(pos2(cr.min.x + 3.0, cr.min.y + 3.0), g2.size() + vec2(6.0, 2.0));
                    p.rect_filled(lr2, CornerRadius::same(3), Color32::from_black_alpha(90));
                    p.galley(pos2(lr2.min.x + 3.0, lr2.min.y + 1.0), g2, with_alpha(Color32::WHITE, 0.92));
                    drawn.push(lr2);
                }
            }
        }
        drawn
    }

    /// Dashes and distro tags over the mount frames (see `mounts_in_view`),
    /// drawn after the selection outline; on the selected rect (`on_sel`)
    /// the dashes sit inside the outline, so both stay whole.
    fn mount_marks(&self, ui: &Ui, p: &egui::Painter, mounts: &[(Rect, bool, String)], labels: &[Rect], on_sel: &dyn Fn(&Rect) -> bool) {
        let pal = self.pal;
        let col = mount_color(&pal);
        for (r, inside, distro) in mounts {
            let q = r.shrink(if on_sel(r) { 3.5 } else { 1.5 });
            p.extend(egui::Shape::dashed_line(&[q.left_top(), q.right_top(), q.right_bottom(), q.left_bottom(), q.left_top()], Stroke::new(2.0, col), 8.0, 5.0));
            // the tag: top right, or bottom right when a folder label is there
            let text = if *inside { format!("Inside WSL · {distro}") } else { format!("WSL · {distro}") };
            let tg = widgets::galley_trunc(ui, &text, font_semi(11.5), pal.text, (r.width() - 46.0).max(0.0));
            let size = vec2(tg.size().x + 32.0, 22.0);
            if r.width() < size.x + 12.0 || r.height() < size.y + 12.0 || tg.size().x < 40.0 {
                continue;
            }
            let top = Rect::from_min_size(pos2(r.max.x - 6.0 - size.x, r.min.y + 6.0), size);
            let tr = if labels.iter().any(|l| l.intersects(top.expand(2.0))) { top.translate(vec2(0.0, r.height() - 12.0 - size.y)) } else { top };
            p.rect(tr, CornerRadius::same(11), with_alpha(pal.raised, 0.94), Stroke::new(1.0, col), StrokeKind::Inside);
            icons::paint(p, Rect::from_min_size(pos2(tr.min.x + 7.0, tr.center().y - 8.0), vec2(16.0, 16.0)), Icon::Penguin, pal.text);
            p.galley(pos2(tr.min.x + 26.0, tr.center().y - tg.size().y / 2.0), tg, pal.text);
        }
    }

    fn treemap_tooltip(&self, ui: &Ui, pos: egui::Pos2, t: &Tree, layout: &treemap::Layout, idx: usize, loc: u32) {
        let pal = self.pal;
        let it = layout.items[idx];
        let node = it.node;
        let nd = t.node(node);
        let mut lines: Vec<(String, egui::FontId, Color32)> = Vec::new();
        let title = if it.lumped { format!("Small items in {}", display_name(t, node)) } else { display_name(t, node) };
        lines.push((title, font_semi(13.0), pal.text));
        let rel = t.rel_path(loc, node);
        if !rel.is_empty() && !it.lumped {
            lines.push((rel, font(11.5), pal.text3));
        }
        let loc_alloc = t.node(loc).alloc.max(1);
        // lumped remainders: their share of the picture, not the parent's size
        let bytes = if it.lumped {
            let root = layout.items[0].r;
            (loc_alloc as f64 * (it.r.w() * it.r.h()) as f64 / (root.w() * root.h()).max(1.0) as f64) as u64
        } else {
            nd.alloc
        };
        let kind = if it.lumped {
            "many small files and folders".to_string()
        } else if nd.is_dir() {
            "Folder".to_string()
        } else {
            t.kind(node).label().to_string()
        };
        lines.push((
            format!(
                "{}  ·  {:.1}% of view  ·  {}",
                if it.lumped { format!("about {}", fmt::size(bytes)) } else { fmt::size(bytes) },
                bytes as f64 * 100.0 / loc_alloc as f64,
                kind
            ),
            font(12.0),
            pal.text2,
        ));
        if nd.mtime > 0 {
            lines.push((format!("Modified {}", fmt::age(nd.mtime, self.now_m())), font(12.0), pal.text3));
        }
        if let Some(s) = self.cleanup_safety(t, node) {
            lines.push((format!("\u{25CF} {}", s.label()), font_semi(12.0), pal.safety(s)));
        }
        // a duplicate, or inside a duplicate folder: where else it is (paths keep their distinguishing end)
        if let Some(c) = self.vol().and_then(|v| v.dupes.as_deref()).filter(|_| !it.lumped).and_then(|d| strata_core::dupes::copy_lines(t, d, node, 4)) {
            lines.push((c.header, font(12.0), pal.text2));
            for p in &c.paths {
                lines.push((widgets::middle_ellipsis(ui, &self.short_path(self.cur, p), &font(11.5), 400.0), font(11.5), pal.text3));
            }
            if c.more > 0 {
                lines.push((format!("+{} more", c.more), font(11.5), pal.text3));
            }
        }
        let galleys: Vec<_> = lines.into_iter().map(|(s, f, c)| crate::widgets::galley_trunc(ui, &s, f, c, 420.0)).collect();
        let w = galleys.iter().map(|g| g.size().x).fold(0.0, f32::max) + 20.0;
        let h = galleys.iter().map(|g| g.size().y + 2.0).sum::<f32>() + 14.0;
        let screen = ui.ctx().content_rect();
        let mut tl = pos + vec2(16.0, 18.0);
        if tl.x + w > screen.max.x - 8.0 {
            tl.x = pos.x - w - 12.0;
        }
        if tl.y + h > screen.max.y - 8.0 {
            tl.y = pos.y - h - 12.0;
        }
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("tm-tip")));
        let r = Rect::from_min_size(tl, vec2(w, h));
        painter.rect(r, CornerRadius::same(8), pal.raised, Stroke::new(1.0, pal.border), StrokeKind::Inside);
        let mut y = r.min.y + 7.0;
        for g in galleys {
            let gh = g.size().y;
            painter.galley(pos2(r.min.x + 10.0, y), g, pal.text);
            y += gh + 2.0;
        }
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

/// Case-insensitive byte order without allocating.
fn cmp_ci(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    for (x, y) in a.iter().zip(b.iter()) {
        let o = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
        if o != std::cmp::Ordering::Equal {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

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

/// Mounted file systems (WSL disks grafted under their .vhdx) to frame in a
/// treemap of `loc`: (screen rect, zoomed inside it, distro). Inside one,
/// the frame goes around the whole picture.
fn mounts_in_view(t: &Tree, layout: &treemap::Layout, loc: u32, rect: Rect, to_screen: &dyn Fn(&treemap::TmRect) -> Rect) -> Vec<(Rect, bool, String)> {
    let mut out = Vec::new();
    for g in &t.grafts {
        let c = g.container;
        if c as usize >= t.nodes.len() || t.node(c).flags & flags::DELETED != 0 {
            continue;
        }
        let (r, inside) = if t.is_ancestor(c, loc) {
            (rect, true)
        } else if let Some(i) = layout.find_node(c) {
            (to_screen(&layout.items[i].r), false)
        } else {
            continue;
        };
        if r.width() >= 8.0 && r.height() >= 8.0 {
            out.push((r, inside, g.distro.clone()));
        }
    }
    out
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

/// The row showing `n` with the folders in `expanded` open: `n`, or its
/// highest collapsed ancestor.
pub(crate) fn shown_row(t: &Tree, expanded: &rustc_hash::FxHashSet<u32>, n: u32) -> u32 {
    let mut chain: Vec<u32> = t.ancestors(n).collect();
    chain.reverse();
    chain.into_iter().find(|a| !expanded.contains(a)).unwrap_or(n)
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
    v.expanded.insert(t.root) || v.expanded.len() != before
}

/// After a collapse, as in Explorer: a selection now hidden moves to the
/// row that hides it, and extra picks now hidden are dropped. Returns the
/// new selection when it moved.
pub(crate) fn unhide_selection(t: &Tree, v: &mut View) -> Option<u32> {
    let View { expanded, selected, multi, anchor, .. } = v;
    let shown = |x: u32| (x as usize) < t.nodes.len() && shown_row(t, expanded, x) == x;
    multi.retain(|&x| shown(x));
    let Some(s) = selected.filter(|&s| (s as usize) < t.nodes.len() && !shown(s)) else {
        if anchor.is_some_and(|a| !shown(a)) {
            *anchor = *selected;
        }
        return None;
    };
    let row = shown_row(t, expanded, s);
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
        let mut exp: FxHashSet<u32> = [t.root].into_iter().collect();
        assert_eq!(shown_row(&t, &exp, id("a\\a1\\a1x")), id("a"));
        assert_eq!(shown_row(&t, &exp, id("b")), id("b"));
        exp.insert(id("a"));
        assert_eq!(shown_row(&t, &exp, id("a\\a1\\a1x")), id("a\\a1"));
        exp.insert(id("a\\a1"));
        assert_eq!(shown_row(&t, &exp, id("a\\a1\\a1x")), id("a\\a1\\a1x"));
        assert_eq!(shown_row(&t, &FxHashSet::default(), id("b\\b1")), t.root);
    }

    #[test]
    fn mounts_are_framed_where_they_show() {
        let (t, _) = strata_core::demo::build(42);
        let g = &t.grafts[0];
        let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(800.0, 600.0));
        // a layout of the root with just the disk in it, at (100, 50)–(300, 250)
        let layout = |items: Vec<treemap::Item>| {
            let index = items.iter().enumerate().skip(1).map(|(i, it)| (it.node, i)).collect();
            treemap::Layout { items, w: 800, h: 600, root_node: t.root, surf: vec![], index, kinds: vec![], geo_key: (0, false) }
        };
        let item = |node, x0, y0, x1, y1| treemap::Item { r: treemap::TmRect { x0, y0, x1, y1 }, node, first: 0, count: 0, lumped: false, parent: 0 };
        let to_screen = |r: &treemap::TmRect| Rect::from_min_max(pos2(rect.min.x + r.x0, rect.min.y + r.y0), pos2(rect.min.x + r.x1, rect.min.y + r.y1));
        let full = item(t.root, 0.0, 0.0, 800.0, 600.0);
        let shown = layout(vec![full, item(g.container, 100.0, 50.0, 300.0, 250.0)]);
        let m = mounts_in_view(&t, &shown, t.root, rect, &to_screen);
        assert_eq!(m, vec![(Rect::from_min_max(pos2(110.0, 70.0), pos2(310.0, 270.0)), false, "Ubuntu-24.04".to_string())]);
        // too small to frame, or not drawn at all
        assert!(mounts_in_view(&t, &layout(vec![full, item(g.container, 0.0, 0.0, 5.0, 300.0)]), t.root, rect, &to_screen).is_empty());
        assert!(mounts_in_view(&t, &layout(vec![full]), t.root, rect, &to_screen).is_empty());
        // zoomed onto the disk or inside it: the whole picture
        for loc in [g.container, g.fs_root, t.children(g.fs_root)[0]] {
            assert_eq!(mounts_in_view(&t, &layout(vec![full]), loc, rect, &to_screen), vec![(rect, true, "Ubuntu-24.04".to_string())]);
        }
        // its parent folder is outside
        let parent = t.parent(g.container).unwrap();
        assert!(mounts_in_view(&t, &layout(vec![full]), parent, rect, &to_screen).is_empty());
    }
}
