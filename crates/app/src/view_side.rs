//! Right sidebar: insights, details, file types.

use crate::app::{Act, StrataApp};
use crate::icons::{self, Icon};
use crate::state::*;
use crate::theme::{font, font_mono, font_semi, kind_color, with_alpha, Pal};
use crate::view_center::display_name;
use crate::widgets;
use egui::{pos2, vec2, Align2, Color32, CornerRadius, Margin, Rect, Sense, Stroke, StrokeKind, Ui};
use rustc_hash::FxHashMap;
use std::sync::Arc;
use strata_core::fmt;
use strata_core::insights::{self, Category, Clean, Insight, Safety};
use strata_core::kind::Kind;
use strata_core::tree::{flags, Tree};

fn cat_icon(c: Category) -> Icon {
    match c {
        Category::DevArtifacts => Icon::Package,
        Category::PackageCaches => Icon::Layers,
        Category::AiModels => Icon::Sparkle,
        Category::AppCaches => Icon::Broom,
        Category::System => Icon::Shield,
        Category::Wsl => Icon::Penguin,
        Category::Downloads => Icon::Download,
        Category::Duplicates => Icon::Copy,
        Category::ColdData => Icon::Clock,
        Category::Growth => Icon::History,
        Category::LargeFiles => Icon::File,
        Category::VirtualMachines => Icon::Disk,
        Category::Games => Icon::Box,
    }
}

impl StrataApp {
    pub(crate) fn sidebar(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let full = ui.max_rect();
        ui.painter().vline(full.min.x + 0.5, full.y_range(), Stroke::new(1.0, pal.border_soft));
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.add_space(14.0);
            let tabs = ["Insights", "Details", "Types"];
            let sel = match self.tab {
                SideTab::Insights => 0,
                SideTab::Details => 1,
                SideTab::Types => 2,
            };
            if let Some(i) = widgets::segmented(ui, &pal, &tabs, sel) {
                self.tab = match i {
                    0 => SideTab::Insights,
                    1 => SideTab::Details,
                    _ => SideTab::Types,
                };
            }
        });
        ui.add_space(8.0);
        egui::ScrollArea::vertical().id_salt(("side", self.tab as u8)).auto_shrink([false, false]).show(ui, |ui| {
            egui::Frame::NONE.inner_margin(Margin { left: 14, right: 14, top: 2, bottom: 14 }).show(ui, |ui| {
                ui.set_width(ui.available_width());
                match self.tab {
                    SideTab::Insights => self.insights_tab(ui),
                    SideTab::Details => self.details_tab(ui),
                    SideTab::Types => self.types_tab(ui),
                }
            });
        });
    }

    /// What "Review & clean" would delete on volume `vi` (commands not included).
    pub(crate) fn ready_bytes(&self, vi: usize) -> u64 {
        let Some(a) = self.vols.get(vi).and_then(|v| v.analysis.clone()) else { return 0 };
        let mut counted: rustc_hash::FxHashSet<u32> = rustc_hash::FxHashSet::default();
        let mut sum = 0;
        for ins in a.insights.iter().filter(|i| i.category != Category::LargeFiles && matches!(i.safety, Safety::Safe | Safety::Rebuild)) {
            for (i, it) in ins.items.iter().enumerate() {
                if !matches!(it.clean, Clean::None | Clean::Command) && self.item_selected(vi, ins, i) && counted.insert(it.node) {
                    sum += it.bytes;
                }
            }
        }
        sum
    }

    fn item_selected(&self, vi: usize, ins: &Insight, i: usize) -> bool {
        let it = &ins.items[i];
        *self.item_sel.get(&sel_key(vi, ins, i)).unwrap_or(&it.selected)
    }

    fn insights_tab(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let vi = self.cur;
        let Some(v) = self.vols.get(vi) else { return };
        let Some(a) = v.analysis.clone() else {
            let msg = if v.tree.is_some() || v.analyzing { "Analyzing…" } else { "Insights appear after the scan." };
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new(msg).font(font(13.0)).color(pal.text3));
            });
            return;
        };
        let Some(tree) = v.tree.clone() else { return };
        // ---- summary: what the selection frees, and where
        let mut sel_win = 0u64;
        let mut sel_wsl = 0u64;
        let mut sel_cmd = 0u64;
        let mut by_safety: [Vec<(u32, u64)>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        let mut counted: rustc_hash::FxHashSet<(u32, bool)> = rustc_hash::FxHashSet::default();
        for ins in &a.insights {
            if ins.category == Category::LargeFiles {
                continue;
            }
            for (i, it) in ins.items.iter().enumerate() {
                let sel = self.item_selected(vi, ins, i);
                match ins.safety {
                    // the same folder in two cards counts once
                    Safety::Safe | Safety::Rebuild if sel && it.clean != Clean::None && counted.insert((it.node, it.clean == Clean::Command)) => {
                        if it.clean == Clean::Command {
                            sel_cmd += it.bytes;
                        } else if tree.node(it.node).flags & flags::LINUX != 0 {
                            sel_wsl += it.bytes;
                        } else {
                            sel_win += it.bytes;
                        }
                    }
                    _ => {}
                }
                if it.bytes > 0 {
                    match ins.safety {
                        Safety::Safe => by_safety[0].push((it.node, it.bytes)),
                        Safety::Rebuild => by_safety[1].push((it.node, it.bytes)),
                        Safety::Review => by_safety[2].push((it.node, it.bytes)),
                        Safety::Info => {}
                    }
                }
            }
        }
        // the same folder can sit in two cards (a model repo and its duplicate): count it once
        let dedup = |v: &Vec<(u32, u64)>| -> u64 {
            let set: rustc_hash::FxHashSet<u32> = v.iter().map(|x| x.0).collect();
            let mut seen = rustc_hash::FxHashSet::default();
            v.iter().filter(|(n, _)| seen.insert(*n) && !tree.ancestors(*n).any(|x| set.contains(&x))).map(|x| x.1).sum()
        };
        let totals = [dedup(&by_safety[0]), dedup(&by_safety[1]), dedup(&by_safety[2])];
        let review = totals[2];
        let safe_now = sel_win + sel_wsl + sel_cmd;
        // the headline is what deleting frees; commands only promise "up to"
        let del_now = sel_win + sel_wsl;
        if totals.iter().all(|&x| x == 0) && safe_now == 0 {
            let folder = self.vols[vi].kind == VolKind::Folder;
            egui::Frame::new().fill(pal.card).stroke(Stroke::new(1.0, pal.border_soft)).corner_radius(CornerRadius::same(12)).inner_margin(Margin::same(16)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                    icons::paint(ui.painter(), r, Icon::Check, pal.safe);
                    ui.label(egui::RichText::new("Nothing to clean here").font(font_semi(15.0)).color(pal.text));
                });
                ui.add_space(4.0);
                let what = if folder { "this folder" } else { "this drive" };
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(format!("No caches, build output, installers or leftovers in {what}. The treemap and Types tab still show where the space goes."))
                            .font(font(12.0))
                            .color(pal.text3),
                    )
                    .wrap(),
                );
            });
        } else {
            egui::Frame::new().fill(pal.card).stroke(Stroke::new(1.0, pal.border_soft)).corner_radius(CornerRadius::same(12)).inner_margin(Margin::same(16)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let cleanable = totals[0] + totals[1];
                ui.horizontal(|ui| {
                    let (big, what) = if del_now > 0 {
                        (fmt::size(del_now), "ready to clean")
                    } else if sel_cmd > 0 {
                        (format!("up to {}", fmt::size(sel_cmd)), "via commands")
                    } else if cleanable > 0 {
                        (fmt::size(cleanable), "can be cleaned")
                    } else {
                        (fmt::size(review), "worth a look")
                    };
                    ui.label(egui::RichText::new(big).font(font_semi(28.0)).color(pal.text));
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new(what).font(font(12.5)).color(pal.text2));
                    });
                });
                let mut parts = Vec::new();
                if sel_win > 0 {
                    parts.push(format!("{} on {}", fmt::size(sel_win), self.vols[vi].name));
                }
                if sel_wsl > 0 {
                    parts.push(format!("{} inside WSL (returns after compacting)", fmt::size(sel_wsl)));
                }
                if sel_cmd > 0 && del_now > 0 {
                    parts.push(format!("plus up to {} via commands", fmt::size(sel_cmd)));
                }
                if !parts.is_empty() {
                    ui.add(egui::Label::new(egui::RichText::new(parts.join("  ·  ")).font(font(12.0)).color(pal.text3)).wrap());
                }
                if safe_now == 0 {
                    let hint = if cleanable > 0 {
                        "Nothing is ticked yet; pick items in the cards below."
                    } else {
                        "Nothing here is safe to delete without a look; each card below explains its items."
                    };
                    ui.add(egui::Label::new(egui::RichText::new(hint).font(font(12.0)).color(pal.text3)).wrap());
                } else if review > 0 {
                    ui.label(egui::RichText::new(format!("{} more worth a look before deleting", fmt::size(review))).font(font(12.0)).color(pal.text3));
                }
                ui.add_space(10.0);
                // safety distribution bar
                let parts: Vec<(Safety, u64)> = vec![(Safety::Safe, totals[0]), (Safety::Rebuild, totals[1]), (Safety::Review, totals[2])];
                let sum: u64 = parts.iter().map(|x| x.1).sum::<u64>().max(1);
                let (br, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
                ui.painter().rect_filled(br, CornerRadius::same(4), pal.bar_bg);
                let mut x = br.min.x;
                for (s, b) in &parts {
                    let w = br.width() * (*b as f32 / sum as f32);
                    if w >= 1.0 {
                        ui.painter().rect_filled(Rect::from_min_size(pos2(x, br.min.y), vec2(w - 1.0, br.height())), CornerRadius::same(3), pal.safety(*s));
                    }
                    x += w;
                }
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    for (s, b) in parts.iter().filter(|p| p.1 > 0) {
                        // dot and label wrap together
                        let g = ui.fonts_mut(|f| f.layout_no_wrap(format!("{} {}", s.label(), fmt::size(*b)), font(11.5), Color32::PLACEHOLDER));
                        let (r, _) = ui.allocate_exact_size(vec2(g.size().x + 16.0, 16.0), Sense::hover());
                        ui.painter().circle_filled(pos2(r.min.x + 4.0, r.center().y), 4.0, pal.safety(*s));
                        ui.painter().galley(pos2(r.min.x + 13.0, r.center().y - g.size().y / 2.0), g, pal.text3);
                        ui.add_space(6.0);
                    }
                });
                ui.add_space(10.0);
                let enabled = safe_now > 0;
                let label = if del_now > 0 {
                    format!("Review & clean {}…", fmt::size(del_now))
                } else if sel_cmd > 0 {
                    "Review commands…".to_string()
                } else {
                    "Review & clean…".to_string()
                };
                if (enabled || cleanable > 0) && widgets::button(ui, &pal, Some(Icon::Broom), &label, 1, enabled).clicked() {
                    let plan = self.plan_from_insights(vi, &tree, &a, None);
                    if let Some(p) = plan {
                        self.acts.push(Act::Clean(p));
                    }
                }
            });
        }
        // ---- growth
        // nothing worth a card when the drive barely changed
        if let Some(g) = self.vols[vi].growth.clone().filter(|g| !g.changes.is_empty() || (g.used_after as i64 - g.used_before as i64).unsigned_abs() >= 64 << 20) {
            ui.add_space(10.0);
            self.growth_card(ui, &g, vi);
        }
        ui.add_space(12.0);
        // ---- filters, when there is more than one group to choose from
        let groups = [Safety::Safe, Safety::Rebuild, Safety::Review, Safety::Info].iter().filter(|s| a.insights.iter().any(|i| i.safety == **s)).count();
        if groups < 2 {
            self.filter = None;
        }
        if groups >= 2 {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                // click a chip to show only that kind of card, again to show all
                let opts: [(Option<Safety>, &str); 4] =
                    [(Some(Safety::Safe), "Safe to clean"), (Some(Safety::Rebuild), "Rebuildable"), (Some(Safety::Review), "Review first"), (Some(Safety::Info), "Good to know")];
                for (f, label) in opts {
                    let on = self.filter == f;
                    let g = ui.fonts_mut(|fo| fo.layout_no_wrap(label.to_string(), font_semi(11.5), Color32::PLACEHOLDER));
                    let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 16.0, 24.0), Sense::click());
                    let col = f.map(|s| pal.safety(s)).unwrap_or(pal.accent);
                    let fill = if on {
                        with_alpha(col, 0.18)
                    } else if resp.hovered() {
                        pal.hover
                    } else {
                        Color32::TRANSPARENT
                    };
                    ui.painter().rect(r, CornerRadius::same(13), fill, Stroke::new(1.0, if on { with_alpha(col, 0.6) } else { pal.border }), StrokeKind::Inside);
                    ui.painter().galley(pos2(r.min.x + 8.0, r.center().y - g.size().y / 2.0), g, if on { col } else { pal.text2 });
                    if resp.clicked() {
                        self.filter = if on { None } else { f };
                    }
                }
            });
        }
        ui.add_space(6.0);
        // ---- cards grouped by safety
        for s in [Safety::Safe, Safety::Rebuild, Safety::Review, Safety::Info] {
            if let Some(f) = self.filter {
                if f != s {
                    continue;
                }
            }
            let list: Vec<&Insight> = a.insights.iter().filter(|i| i.safety == s).collect();
            if list.is_empty() {
                continue;
            }
            let total: u64 = match s {
                Safety::Safe => totals[0],
                Safety::Rebuild => totals[1],
                Safety::Review => totals[2],
                Safety::Info => 0,
            };
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 4.0, pal.safety(s));
                ui.label(egui::RichText::new(s.label().to_uppercase()).font(font_semi(11.5)).color(pal.text2));
                if total > 0 && s != Safety::Info {
                    ui.label(egui::RichText::new(fmt::size(total)).font(font(11.5)).color(pal.text3));
                }
            });
            ui.add_space(4.0);
            let mut sorted = list.clone();
            sorted.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal)));
            for ins in sorted {
                let top = ui.cursor().min.y;
                self.insight_card(ui, vi, &tree, &a, ins);
                if self.scroll_card.as_deref() == Some(ins.id.as_str()) {
                    let r = Rect::from_min_max(pos2(ui.min_rect().left(), top), pos2(ui.min_rect().right(), ui.cursor().min.y));
                    ui.scroll_to_rect(r, Some(egui::Align::TOP));
                    self.scroll_card = None;
                }
                ui.add_space(6.0);
            }
        }
        ui.add_space(10.0);
        let n = a.insights.len();
        if n > 0 {
            ui.label(egui::RichText::new(format!("{n} insight{} in {} ms", if n == 1 { "" } else { "s" }, a.ms)).font(font(11.0)).color(pal.text3));
        }
    }

    fn growth_card(&mut self, ui: &mut Ui, g: &strata_core::history::Growth, vi: usize) {
        let pal = self.pal;
        let delta = g.used_after as i64 - g.used_before as i64;
        let age = (strata_core::fmt::now_secs() - g.since).max(0);
        // how far back the comparison goes, as it is
        let since = if age < 3600 {
            format!("in the last {} min", (age / 60).max(1))
        } else if age < 36 * 3600 {
            let h = (age as f64 / 3600.0).round() as i64;
            format!("in the last {h} hour{}", if h == 1 { "" } else { "s" })
        } else {
            format!("in the last {} days", (age as f64 / 86400.0).round() as i64)
        };
        egui::Frame::new().fill(pal.card).stroke(Stroke::new(1.0, pal.border_soft)).corner_radius(CornerRadius::same(12)).inner_margin(Margin::same(14)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                icons::paint(ui.painter(), r, Icon::History, pal.accent);
                ui.label(egui::RichText::new(format!("{} {}", fmt::delta(delta), since)).font(font_semi(13.5)).color(if delta > 0 { pal.text } else { pal.safe }));
            });
            if g.series.len() >= 3 {
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
                let mn = g.series.iter().map(|x| x.1).min().unwrap_or(0) as f64;
                let mx = g.series.iter().map(|x| x.1).max().unwrap_or(1) as f64;
                let t0 = g.series.first().unwrap().0 as f64;
                let t1 = g.series.last().unwrap().0 as f64;
                let pts: Vec<egui::Pos2> = g
                    .series
                    .iter()
                    .map(|(t, u)| {
                        let x = r.min.x + ((*t as f64 - t0) / (t1 - t0).max(1.0)) as f32 * r.width();
                        let y = r.max.y - 2.0 - ((*u as f64 - mn) / (mx - mn).max(1.0)) as f32 * (r.height() - 4.0);
                        pos2(x, y)
                    })
                    .collect();
                ui.painter().add(egui::Shape::line(pts, Stroke::new(1.6, pal.accent)));
            }
            ui.add_space(4.0);
            let Some(t) = self.vols[vi].tree.clone() else {
                return;
            };
            for c in g.changes.iter().take(5) {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(r, CornerRadius::same(4), pal.hover);
                }
                let d = c.delta();
                let col = if d > 0 { pal.review } else { pal.safe };
                ui.painter().text(pos2(r.max.x - 4.0, r.center().y), Align2::RIGHT_CENTER, fmt::delta(d), font_semi(12.0), col);
                // a recognizable name (WSL disk, Docker data, a model) or a short path
                let shown = c.label.clone().unwrap_or_else(|| self.short_path(vi, &c.path));
                let short = widgets::middle_ellipsis(ui, &shown, &font(12.0), r.width() - 90.0);
                ui.painter().text(pos2(r.min.x + 4.0, r.center().y), Align2::LEFT_CENTER, short, font(12.0), pal.text2);
                let resp = resp.on_hover_text(&c.path);
                // found by path in the tree shown now (ids of older trees mean nothing)
                if resp.clicked() {
                    if let Some(n) = t.resolve(&c.path) {
                        self.acts.push(Act::Select(vi, n, true));
                    }
                }
            }
        });
    }

    /// `C:\\Users\\<you>\\x` as `~\\x`, `\\\\wsl.localhost\\Ubuntu\\home\\<you>\\x` as `Ubuntu ~/x`.
    pub(crate) fn short_path(&self, vi: usize, p: &str) -> String {
        let user = match self.vols.get(vi) {
            Some(v) if v.kind == VolKind::Demo => v.env.user.clone(),
            _ => crate::platform::user_name(),
        };
        let low = p.to_ascii_lowercase();
        for pre in ["\\\\wsl.localhost\\", "\\\\wsl$\\"] {
            if let Some(rest) = low.strip_prefix(pre).map(|r| &p[p.len() - r.len()..]) {
                let (distro, inner) = rest.split_once('\\').unwrap_or((rest, ""));
                let lin = format!("/{}", inner.replace('\\', "/"));
                let lin = match lin.strip_prefix("/home/").and_then(|h| h.split_once('/')) {
                    Some((_, after)) => format!("~/{after}"),
                    None => lin,
                };
                return format!("{distro} {lin}");
            }
        }
        if let Some(u) = user {
            let home = format!(":\\users\\{}", u.to_ascii_lowercase());
            if low.get(1..1 + home.len()) == Some(home.as_str()) && low.as_bytes().get(1 + home.len()).is_none_or(|&b| b == b'\\') {
                return format!("~{}", &p[1 + home.len()..]);
            }
        }
        p.to_string()
    }

    fn insight_card(&mut self, ui: &mut Ui, vi: usize, t: &Arc<Tree>, a: &Arc<insights::Analysis>, ins: &Insight) {
        let pal = self.pal;
        let open = self.open_cards.contains(&ins.id);
        let col = pal.safety(ins.safety);
        let frame = egui::Frame::new()
            .fill(pal.card)
            .stroke(Stroke::new(1.0, if open { pal.border } else { pal.border_soft }))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin { left: 12, right: 12, top: 10, bottom: 10 });
        frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            let w = ui.available_width();
            let (hr, hresp) = ui.allocate_exact_size(vec2(w, 38.0), Sense::click());
            let p = ui.painter().clone();
            let ic = Rect::from_min_size(pos2(hr.min.x, hr.min.y + 2.0), vec2(30.0, 30.0));
            p.rect_filled(ic, CornerRadius::same(8), with_alpha(col, 0.15));
            icons::paint(&p, ic.shrink(7.0), cat_icon(ins.category), col);
            let size_txt = if ins.category == Category::LargeFiles {
                fmt::size(ins.items.iter().map(|i| i.size).sum())
            } else if ins.bytes > 0 {
                fmt::size(ins.bytes)
            } else {
                "—".into()
            };
            let sg = ui.fonts_mut(|f| f.layout_no_wrap(size_txt.clone(), font_semi(14.0), pal.text));
            let sw = sg.size().x;
            p.galley(pos2(hr.max.x - sw - 18.0, hr.min.y + 4.0), sg, pal.text);
            icons::paint(&p, Rect::from_min_size(pos2(hr.max.x - 14.0, hr.min.y + 6.0), vec2(14.0, 14.0)), if open { Icon::ChevronDown } else { Icon::ChevronRight }, pal.text3);
            let tw = hr.width() - 44.0 - sw - 24.0;
            widgets::text_trunc(ui, pos2(ic.max.x + 10.0, hr.min.y + 3.0), Align2::LEFT_TOP, &ins.title, font_semi(13.5), pal.text, tw);
            widgets::text_trunc(ui, pos2(ic.max.x + 10.0, hr.min.y + 22.0), Align2::LEFT_TOP, &ins.summary, font(12.0), pal.text3, hr.width() - 44.0);
            if hresp.clicked() {
                if open {
                    self.open_cards.remove(&ins.id);
                } else {
                    self.open_cards.insert(ins.id.clone());
                }
            }
            if !open {
                return;
            }
            ui.add_space(6.0);
            if !ins.what.is_empty() {
                rich(ui, &pal, &ins.what);
            }
            if !ins.how.is_empty() {
                ui.add_space(2.0);
                rich(ui, &pal, &ins.how);
            }
            ui.add_space(6.0);
            // items
            let show_all = self.show_all_items.contains(&ins.id);
            let n = ins.items.len();
            let limit = if show_all { n } else { n.min(8) };
            let selectable = ins.items.iter().any(|i| !matches!(i.clean, Clean::None));
            for i in 0..limit {
                let it = &ins.items[i];
                let sel = self.item_selected(vi, ins, i);
                let row_h = if it.note.is_empty() { 26.0 } else { 36.0 };
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(r, CornerRadius::same(5), pal.hover);
                    self.hover_node = Some((vi, it.node));
                }
                let mut x = r.min.x + 4.0;
                if selectable && it.clean != Clean::None {
                    let cb = Rect::from_min_size(pos2(x, r.center().y - 9.0), vec2(18.0, 18.0));
                    let cresp = ui.interact(cb, ui.scope_id().with(("cb", &ins.id, it.node)), Sense::click());
                    widgets::check(ui, &pal, sel, cb, cresp.hovered());
                    if cresp.clicked() {
                        self.item_sel.insert(sel_key(vi, ins, i), !sel);
                    }
                    x += 26.0;
                }
                let size_w = 74.0;
                let label_w = r.max.x - x - size_w - 6.0;
                let ty = if it.note.is_empty() { r.center().y - 8.0 } else { r.min.y + 3.0 };
                widgets::text_trunc(ui, pos2(x, ty), Align2::LEFT_TOP, &it.label, font(12.5), pal.text, label_w);
                if !it.note.is_empty() {
                    widgets::text_trunc(ui, pos2(x, r.min.y + 19.0), Align2::LEFT_TOP, &it.note, font(11.0), pal.text3, label_w);
                }
                let shown = if it.bytes > 0 || it.size == 0 { it.bytes } else { it.size };
                ui.painter().text(pos2(r.max.x - 4.0, ty), Align2::RIGHT_TOP, if shown > 0 { fmt::size(shown) } else { String::new() }, font_semi(12.0), pal.text);
                if it.shared > (64 << 20) {
                    ui.painter().text(pos2(r.max.x - 4.0, r.min.y + 19.0), Align2::RIGHT_TOP, format!("of {}", fmt::size(it.size)), font(10.5), pal.text3);
                }
                let node = it.node;
                let tt = t.clone();
                let resp = resp.on_hover_ui(move |ui| {
                    ui.label(tt.path(node));
                });
                if resp.clicked() {
                    self.acts.push(Act::Select(vi, it.node, true));
                }
                let node = it.node;
                resp.context_menu(|ui| self.node_menu(ui, t, node));
            }
            if n > limit {
                if ui.add(egui::Label::new(egui::RichText::new(format!("Show all {n}")).font(font_semi(12.0)).color(pal.accent)).sense(Sense::click())).clicked() {
                    self.show_all_items.insert(ins.id.clone());
                }
            }
            if ins.category == Category::LargeFiles
                && ui.add(egui::Label::new(egui::RichText::new("List every file over 500 MB").font(font_semi(12.0)).color(pal.accent)).sense(Sense::click())).clicked()
            {
                self.search.text = ">500mb".into();
                self.search.active = true;
                self.request_search();
            }
            ui.add_space(8.0);
            // actions
            ui.horizontal_wrapped(|ui| {
                let sel_bytes: u64 =
                    ins.items.iter().enumerate().filter(|(i, it)| self.item_selected(vi, ins, *i) && !matches!(it.clean, Clean::None)).map(|(_, it)| it.bytes).sum();
                let any_sel = ins.items.iter().enumerate().any(|(i, it)| self.item_selected(vi, ins, i) && !matches!(it.clean, Clean::None));
                if selectable {
                    let label = if sel_bytes > 0 { format!("Clean selected · {}", fmt::size(sel_bytes)) } else { "Clean selected".into() };
                    if widgets::button(ui, &pal, Some(Icon::Broom), &label, 1, any_sel).clicked() {
                        if let Some(p) = self.plan_from_insights(vi, t, a, Some(&ins.id)) {
                            self.acts.push(Act::Clean(p));
                        }
                    }
                }
                if let Some(c) = &ins.cmd {
                    if widgets::button(ui, &pal, Some(Icon::Terminal), "Run command…", 0, true).on_hover_text(&c.text).clicked() {
                        self.acts.push(Act::RunCmd(ins.title.clone(), c.clone()));
                    }
                    if widgets::icon_button(ui, &pal, Icon::Copy, "Copy command", 30.0).clicked() {
                        self.acts.push(Act::Copy(c.text.clone()));
                    }
                }
                if let Some((label, target)) = &ins.link {
                    if widgets::button(ui, &pal, Some(Icon::External), label, 0, true).clicked() {
                        self.acts.push(Act::Open(target.clone()));
                    }
                }
            });
            if let Some(c) = &ins.cmd {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(&c.text).font(font_mono(11.5)).color(pal.text3));
            }
        });
    }

    /// Builds a cleanup plan from selected insight items (one insight or all).
    pub(crate) fn plan_from_insights(&self, vi: usize, t: &Arc<Tree>, a: &insights::Analysis, only: Option<&String>) -> Option<CleanPlan> {
        let mut entries: Vec<CleanEntry> = Vec::new();
        let mut seen = rustc_hash::FxHashSet::default();
        let mut cautious = false;
        for ins in &a.insights {
            if let Some(o) = only {
                if &ins.id != o {
                    continue;
                }
            } else if !matches!(ins.safety, Safety::Safe | Safety::Rebuild) {
                continue;
            }
            if ins.category == Category::LargeFiles {
                continue;
            }
            for (i, it) in ins.items.iter().enumerate() {
                if !self.item_selected(vi, ins, i) || matches!(it.clean, Clean::None) {
                    continue;
                }
                let cmd = it.cmd.clone().or_else(|| if it.clean == Clean::Command { ins.cmd.clone() } else { None });
                if it.clean == Clean::Command && cmd.is_none() {
                    continue;
                }
                let key = (it.node, cmd.as_ref().map(|c| c.text.clone()).unwrap_or_default());
                if !seen.insert(key) {
                    continue;
                }
                if !matches!(ins.safety, Safety::Safe | Safety::Rebuild) {
                    cautious = true;
                }
                let mut e = self.entry_for(vi, t, it.node, it.bytes, it.label.clone(), it.clean.clone(), if it.clean == Clean::Command { cmd } else { None }, it.admin);
                e.group = ins.title.clone();
                entries.push(e);
            }
        }
        // nested entries stay separate: each item's size already leaves out the
        // items inside it, and the cleanup goes around unticked ones
        if entries.is_empty() {
            return None;
        }
        let title = match only {
            Some(id) => a.insights.iter().find(|i| &i.id == id).map(|i| i.title.clone()).unwrap_or_default(),
            None => "Clean selected items".into(),
        };
        // caches are regenerated, so recycling them only moves the space into the bin
        let permanent = self.settings.permanent_default || !cautious;
        let mut plan = CleanPlan::new(title, PlanKind::Insights, entries, permanent);
        plan.compact = self.compact_opts(&plan.entries);
        Some(plan)
    }

    // ------------------------------------------------------------------

    fn details_tab(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let vi = self.cur;
        let Some(t) = self.tree() else { return };
        let n = self.vols[vi].view.selected.unwrap_or(self.vols[vi].view.location);
        let nd = *t.node(n);
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
            self.node_icon(ui.painter(), r, &t, n);
            ui.vertical(|ui| {
                ui.label(egui::RichText::new(display_name(&t, n)).font(font_semi(16.0)).color(pal.text));
            });
        });
        let path = t.path(n);
        ui.add(egui::Label::new(egui::RichText::new(&path).font(font(12.0)).color(pal.text3)).wrap());
        if let Some(lp) = t.graft_of(n).and_then(|_| t.linux_path(n)) {
            ui.label(egui::RichText::new(lp).font(font_mono(12.0)).color(pal.text3));
        }
        ui.add_space(10.0);
        // stats grid
        let key = (vi, self.vols[vi].gen, n);
        let ready = self.details_cache.as_ref().map(|c| c.0) == Some(key);
        if !ready && self.details_pending != Some(key) {
            // subtree walks run off the UI thread; big folders take tens of ms
            self.details_pending = Some(key);
            let t2 = t.clone();
            let now = self.now_m();
            let tx = self.tx.clone();
            let ctx = ui.ctx().clone();
            rayon::spawn(move || {
                let nd = *t2.node(n);
                let excl = if nd.flags & flags::VIRTUAL == 0 && n != t2.root && nd.alloc < (1u64 << 42) { Some(t2.exclusive_alloc(n)) } else { None };
                let ages = if nd.is_dir() && nd.child_count > 0 { age_profile(&t2, n, now) } else { [0; 6] };
                let _ = tx.send(crate::app::Msg::DetailStats(key, excl, ages));
                ctx.request_repaint();
            });
        }
        let (excl, buckets) = if ready { self.details_cache.as_ref().map(|c| (c.1, c.2)).unwrap_or((None, [0; 6])) } else { (None, [0; 6]) };
        let parent_alloc = t.parent(n).map(|p| t.node(p).alloc).unwrap_or(0);
        let stats: Vec<(&str, String)> = vec![
            ("On disk", fmt::size(nd.alloc)),
            ("Logical size", fmt::size(nd.size)),
            ("Freed if deleted", if ready { excl.map(fmt::size).unwrap_or_else(|| "—".into()) } else { "…".into() }),
            ("Share of parent", if parent_alloc > 0 { format!("{:.1}%", nd.alloc as f64 * 100.0 / parent_alloc as f64) } else { "—".into() }),
            (if nd.is_dir() { "Files inside" } else { "Type" }, if nd.is_dir() { fmt::count(nd.files as u64) } else { t.kind(n).label().to_string() }),
            ("Modified", if nd.mtime > 0 { format!("{} ({})", fmt::date(nd.mtime), fmt::age(nd.mtime, self.now_m())) } else { "—".into() }),
        ];
        egui::Grid::new("stats").num_columns(2).spacing(vec2(16.0, 6.0)).show(ui, |ui| {
            for (k, v) in stats {
                ui.label(egui::RichText::new(k).font(font(12.5)).color(pal.text3));
                ui.label(egui::RichText::new(v).font(font_semi(12.5)).color(pal.text));
                ui.end_row();
            }
        });
        if let Some(e) = excl {
            if nd.alloc > e + (64 << 20) && nd.is_dir() {
                ui.add_space(6.0);
                note(
                    ui,
                    &pal,
                    Icon::Link,
                    &format!("{} of this is hard-linked from elsewhere (for example a package store), so deleting it frees only {}.", fmt::size(nd.alloc - e), fmt::size(e)),
                );
            }
        }
        // attributes
        let mut attrs: Vec<(&str, Color32)> = Vec::new();
        for (f, l) in [
            (flags::HIDDEN, "hidden"),
            (flags::SYSTEM, "system"),
            (flags::COMPRESSED, "compressed"),
            (flags::SPARSE, "sparse"),
            (flags::CLOUD, "cloud placeholder"),
            (flags::HARDLINK, "hard link"),
            (flags::REPARSE, "reparse point"),
            (flags::ENCRYPTED, "encrypted"),
            (flags::LINUX, "inside WSL"),
            (flags::ERROR, "not readable"),
        ] {
            if nd.flags & f != 0 {
                attrs.push((l, pal.text3));
            }
        }
        if !attrs.is_empty() {
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                for (l, c) in attrs {
                    widgets::pill(ui, l, c, false);
                }
            });
        }
        // explanation
        if let Some(a) = self.vols[vi].analysis.clone() {
            if let Some(e) = insights::explain(&t, n, &a) {
                ui.add_space(12.0);
                let col = e.safety.map(|s| pal.safety(s)).unwrap_or(pal.accent);
                egui::Frame::new()
                    .fill(with_alpha(col, 0.08))
                    .stroke(Stroke::new(1.0, with_alpha(col, 0.35)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                            icons::paint(ui.painter(), r, Icon::Info, col);
                            ui.label(egui::RichText::new(format!("What is this? {}", e.title)).font(font_semi(13.0)).color(pal.text));
                        });
                        if let Some(s) = e.safety {
                            widgets::pill(ui, s.label(), pal.safety(s), false);
                        }
                        rich(ui, &pal, &e.what);
                        if !e.how.is_empty() {
                            ui.add_space(4.0);
                            rich(ui, &pal, &e.how);
                        }
                    });
            }
        }
        // the insight this belongs to
        if let Some(a) = self.vols[vi].analysis.clone() {
            let mut best: Option<(usize, usize, usize)> = None; // (depth, insight, item)
            for (ii, ins) in a.insights.iter().enumerate() {
                if ins.category == Category::LargeFiles {
                    continue;
                }
                for (k, it) in ins.items.iter().enumerate() {
                    if it.node == n || t.is_ancestor(it.node, n) {
                        let d = t.depth(it.node);
                        if best.is_none_or(|b| d > b.0) {
                            best = Some((d, ii, k));
                        }
                    }
                }
            }
            if let Some((_, ii, k)) = best {
                let ins = &a.insights[ii];
                let it = &ins.items[k];
                let col = pal.safety(ins.safety);
                ui.add_space(10.0);
                egui::Frame::new().fill(pal.card).stroke(Stroke::new(1.0, pal.border_soft)).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(10)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                        ui.painter().circle_filled(r.center(), 4.0, col);
                        ui.label(egui::RichText::new(format!("Part of \u{201c}{}\u{201d}", ins.title)).font(font_semi(12.5)).color(pal.text));
                    });
                    let what = if it.node == n { it.label.clone() } else { format!("inside {}", it.label) };
                    ui.label(egui::RichText::new(format!("{} · {} · {}", ins.safety.label(), what, fmt::size(it.bytes))).font(font(12.0)).color(pal.text3));
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if it.clean != Clean::None && widgets::button(ui, &pal, Some(Icon::Broom), "Clean this…", 0, true).clicked() {
                            let cmd = it.cmd.clone().or_else(|| if it.clean == Clean::Command { ins.cmd.clone() } else { None });
                            let mut e =
                                self.entry_for(vi, &t, it.node, it.bytes, it.label.clone(), it.clean.clone(), if it.clean == Clean::Command { cmd } else { None }, it.admin);
                            e.group = ins.title.clone();
                            let permanent = self.settings.permanent_default || matches!(ins.safety, Safety::Safe | Safety::Rebuild);
                            let mut plan = CleanPlan::new(ins.title.clone(), PlanKind::Insights, vec![e], permanent);
                            plan.compact = self.compact_opts(&plan.entries);
                            self.acts.push(Act::Clean(plan));
                        }
                        if widgets::button(ui, &pal, None, "Show card", 3, true).clicked() {
                            self.open_cards.insert(ins.id.clone());
                            self.filter = None;
                            self.tab = SideTab::Insights;
                            self.scroll_card = Some(ins.id.clone());
                        }
                    });
                });
            }
        }
        // actions
        ui.add_space(12.0);
        ui.horizontal_wrapped(|ui| {
            if nd.flags & flags::VIRTUAL == 0 {
                if widgets::button(ui, &pal, Some(Icon::External), "Show in Explorer", 0, true).clicked() {
                    self.acts.push(Act::Explorer(path.clone()));
                }
                if widgets::button(ui, &pal, Some(Icon::Copy), "Copy path", 0, true).clicked() {
                    self.acts.push(Act::Copy(path.clone()));
                }
                if nd.is_dir() && nd.child_count > 0 && widgets::button(ui, &pal, Some(Icon::Search), "Zoom treemap", 0, true).clicked() {
                    self.acts.push(Act::Zoom(vi, n, None));
                }
            }
        });
        // largest children
        if nd.is_dir() && nd.child_count > 0 {
            ui.add_space(14.0);
            ui.label(egui::RichText::new("LARGEST INSIDE").font(font_semi(11.5)).color(pal.text2));
            ui.add_space(4.0);
            let kids: Vec<u32> = t.children(n).iter().copied().filter(|&c| t.node(c).flags & (flags::DELETED | flags::FREE) == 0).take(8).collect();
            for c in kids {
                let cn = t.node(c);
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(r, CornerRadius::same(5), pal.hover);
                    self.hover_node = Some((vi, c));
                }
                let ir = Rect::from_min_size(pos2(r.min.x + 4.0, r.center().y - 8.0), vec2(16.0, 16.0));
                self.node_icon(ui.painter(), ir, &t, c);
                widgets::text_trunc(ui, pos2(r.min.x + 28.0, r.center().y), Align2::LEFT_CENTER, &display_name(&t, c), font(12.5), pal.text, r.width() - 130.0);
                let frac = cn.alloc as f32 / nd.alloc.max(1) as f32;
                let br = Rect::from_min_size(pos2(r.max.x - 96.0, r.center().y - 2.5), vec2(30.0, 5.0));
                widgets::bar(ui.painter(), br, frac, with_alpha(pal.accent, 0.8), pal.bar_bg);
                ui.painter().text(pos2(r.max.x - 4.0, r.center().y), Align2::RIGHT_CENTER, fmt::size(cn.alloc), font_semi(12.0), pal.text);
                if resp.clicked() {
                    self.acts.push(Act::Select(vi, c, true));
                }
            }
            // age profile
            ui.add_space(14.0);
            ui.label(egui::RichText::new("AGE OF DATA").font(font_semi(11.5)).color(pal.text2));
            ui.add_space(4.0);
            let tot: u64 = buckets.iter().sum::<u64>().max(1);
            let (br, _) = ui.allocate_exact_size(vec2(ui.available_width(), 10.0), Sense::hover());
            let mut x = br.min.x;
            for (i, b) in buckets.iter().enumerate() {
                let w = br.width() * (*b as f32 / tot as f32);
                if w >= 0.5 {
                    ui.painter().rect_filled(Rect::from_min_size(pos2(x, br.min.y), vec2(w, br.height())), CornerRadius::ZERO, crate::treemap::AGE_LEGEND[i].1);
                }
                x += w;
            }
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for (i, (label, c)) in crate::treemap::AGE_LEGEND.iter().enumerate() {
                    if buckets[i] == 0 {
                        continue;
                    }
                    widgets::dot_label(ui, *c, &format!("{label} {}", fmt::size(buckets[i])), 11.5, pal.text3);
                    ui.add_space(4.0);
                }
            });
        }
    }

    fn types_tab(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let vi = self.cur;
        let Some(t) = self.tree() else { return };
        let loc = self.vols[vi].view.location;
        let key = (vi, self.vols[vi].gen, loc);
        if self.types_cache.as_ref().map(|c| c.0) != Some(key) && self.types_pending != Some(key) {
            self.types_pending = Some(key);
            let t2 = t.clone();
            let tx = self.tx.clone();
            let ctx = ui.ctx().clone();
            rayon::spawn(move || {
                let (kinds, exts) = type_stats(&t2, loc);
                let _ = tx.send(crate::app::Msg::TypeStats(key, kinds, exts));
                ctx.request_repaint();
            });
        }
        let Some((ckey, kinds, exts)) = self.types_cache.clone() else {
            ui.label(egui::RichText::new("Counting file types…").font(font(12.5)).color(pal.text3));
            return;
        };
        if ckey != key {
            ui.label(egui::RichText::new("Updating…").font(font(11.5)).color(pal.text3));
        }
        ui.label(egui::RichText::new(format!("File types in {}", display_name(&t, loc))).font(font_semi(13.5)).color(pal.text));
        ui.label(egui::RichText::new("Click a type to highlight it in the treemap.").font(font(12.0)).color(pal.text3));
        ui.add_space(8.0);
        let total: u64 = kinds.iter().map(|k| k.1).sum::<u64>().max(1);
        for (k, bytes, count) in &kinds {
            let on = self.tm.kind_filter == Some(*k);
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
            if on {
                ui.painter().rect_filled(r, CornerRadius::same(6), pal.accent_soft);
            } else if resp.hovered() {
                ui.painter().rect_filled(r, CornerRadius::same(6), pal.hover);
            }
            let sw = Rect::from_min_size(pos2(r.min.x + 6.0, r.center().y - 6.0), vec2(12.0, 12.0));
            ui.painter().rect_filled(sw, CornerRadius::same(3), kind_color(*k));
            ui.painter().text(pos2(r.min.x + 28.0, r.center().y - 1.0), Align2::LEFT_CENTER, k.label(), font(12.5), pal.text);
            let frac = *bytes as f32 / total as f32;
            let br = Rect::from_min_size(pos2(r.max.x - 190.0, r.center().y - 3.0), vec2(70.0, 6.0));
            widgets::bar(ui.painter(), br, frac, kind_color(*k), pal.bar_bg);
            ui.painter().text(pos2(r.max.x - 110.0, r.center().y), Align2::LEFT_CENTER, format!("{:.0}%", frac * 100.0), font(11.5), pal.text3);
            ui.painter().text(pos2(r.max.x - 6.0, r.center().y), Align2::RIGHT_CENTER, fmt::size(*bytes), font_semi(12.5), pal.text);
            let resp = resp.on_hover_text(fmt::count_of(*count, "file", "files"));
            if resp.clicked() {
                self.tm.kind_filter = if on { None } else { Some(*k) };
            }
        }
        ui.add_space(14.0);
        ui.label(egui::RichText::new("TOP EXTENSIONS").font(font_semi(11.5)).color(pal.text2));
        ui.add_space(4.0);
        egui::Grid::new("exts").num_columns(3).striped(false).spacing(vec2(16.0, 4.0)).show(ui, |ui| {
            for (e, bytes, count) in exts.iter().take(30) {
                ui.label(egui::RichText::new(if e.is_empty() { "(none)".to_string() } else { format!(".{e}") }).font(font_mono(12.0)).color(pal.text));
                ui.label(egui::RichText::new(fmt::size(*bytes)).font(font_semi(12.0)).color(pal.text));
                ui.label(egui::RichText::new(fmt::count_of(*count, "file", "files")).font(font(11.5)).color(pal.text3));
                ui.end_row();
            }
        });
    }
}

/// Text with `code` spans in a monospace font.
fn rich(ui: &mut Ui, pal: &Pal, text: &str) {
    use egui::text::{LayoutJob, TextFormat};
    let mut job = LayoutJob::default();
    for (i, part) in text.split('`').enumerate() {
        if part.is_empty() {
            continue;
        }
        let fmt = if i % 2 == 1 {
            TextFormat { font_id: font_mono(11.5), color: pal.text, background: with_alpha(pal.text, 0.07), ..Default::default() }
        } else {
            TextFormat { font_id: font(12.5), color: pal.text2, ..Default::default() }
        };
        job.append(part, 0.0, fmt);
    }
    job.wrap.max_width = ui.available_width();
    ui.add(egui::Label::new(job).wrap());
}

/// Selection key of an insight item: insight id, node and label (several
/// items of one insight can point at the same node, e.g. Docker prunes).
pub(crate) fn sel_key(vi: usize, ins: &Insight, i: usize) -> (usize, u64, u32, u64) {
    use std::hash::{Hash, Hasher};
    let it = &ins.items[i];
    let mut a = rustc_hash::FxHasher::default();
    ins.id.hash(&mut a);
    let mut b = rustc_hash::FxHasher::default();
    it.label.hash(&mut b);
    (vi, a.finish(), it.node, b.finish())
}

fn note(ui: &mut Ui, pal: &Pal, icon: Icon, text: &str) {
    ui.horizontal_top(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
        icons::paint(ui.painter(), r, icon, pal.accent);
        ui.add(egui::Label::new(egui::RichText::new(text).font(font(12.0)).color(pal.text2)).wrap());
    });
}

/// Whether a node counts as one file in the Types and age figures: a WSL disk
/// that was looked inside counts through its contents and its unused space.
fn counts_as_file(nd: &strata_core::tree::Node) -> bool {
    if nd.flags & flags::SLACK != 0 {
        return true;
    }
    !(nd.is_dir() || nd.flags & (flags::LINK_DUP | flags::VIRTUAL | flags::CONTAINER) != 0)
}

fn age_profile(t: &Tree, n: u32, now: u32) -> [u64; 6] {
    let mut b = [0u64; 6];
    t.for_each_in(n, |id, nd| {
        if !counts_as_file(nd) {
            return;
        }
        // unused space inside a virtual disk is as old as the disk file
        let mtime = if nd.flags & flags::SLACK != 0 { t.parent(id).map(|p| t.node(p).mtime).unwrap_or(nd.mtime) } else { nd.mtime };
        let d = now.saturating_sub(mtime) / 1440;
        let i = match d {
            0..=7 => 0,
            8..=30 => 1,
            31..=90 => 2,
            91..=365 => 3,
            366..=730 => 4,
            _ => 5,
        };
        b[i] += nd.alloc;
    });
    b
}

#[allow(clippy::type_complexity)]
fn type_stats(t: &Tree, loc: u32) -> (Vec<(Kind, u64, u64)>, Vec<(String, u64, u64)>) {
    let mut k: FxHashMap<Kind, (u64, u64)> = FxHashMap::default();
    let mut e: FxHashMap<u16, (u64, u64)> = FxHashMap::default();
    t.for_each_in(loc, |id, nd| {
        if !counts_as_file(nd) {
            return;
        }
        let kind = if nd.flags & flags::SLACK != 0 { Kind::DiskImage } else { t.kind(id) };
        let x = k.entry(kind).or_default();
        x.0 += nd.alloc;
        x.1 += 1;
        let ext = if nd.flags & flags::SLACK != 0 { t.parent(id).map(|p| t.node(p).ext).unwrap_or(nd.ext) } else { nd.ext };
        let y = e.entry(ext).or_default();
        y.0 += nd.alloc;
        y.1 += 1;
    });
    let mut kinds: Vec<(Kind, u64, u64)> = k.into_iter().map(|(a, (b, c))| (a, b, c)).collect();
    kinds.sort_by(|a, b| b.1.cmp(&a.1));
    let mut exts: Vec<(String, u64, u64)> = e.into_iter().map(|(a, (b, c))| (t.exts.get(a as usize).map(|s| s.to_string()).unwrap_or_default(), b, c)).collect();
    exts.sort_by(|a, b| b.1.cmp(&a.1));
    exts.truncate(60);
    (kinds, exts)
}
