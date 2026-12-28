//! Right sidebar: insights, details, file types.

use crate::app::{is_internal_distro, Act, StrataApp, Work};
use crate::icons::{self, Icon};
use crate::state::*;
use crate::theme::{age_mark, font, font_mono, font_semi, kind_fill, kind_mark, swatch_edge, with_alpha, Pal};
use crate::view_center::display_name;
use crate::widgets;
use egui::{pos2, vec2, Align2, Color32, CornerRadius, Margin, Rect, Sense, Stroke, StrokeKind, Ui};
use rustc_hash::FxHashMap;
use std::sync::Arc;
use strata_core::fmt;
use strata_core::history;
use strata_core::insights::{self, Category, Clean, Insight, Safety};
use strata_core::kind::Kind;
use strata_core::tree::{flags, Tree};

/// Items an insight card lists before "Show next".
const PAGE: usize = 8;
/// Items "Show next" adds.
const NEXT: usize = 20;

fn cat_icon(c: Category) -> Icon {
    match c {
        Category::DevArtifacts => Icon::Package,
        Category::PackageCaches => Icon::Layers,
        Category::AiModels => Icon::Sparkle,
        Category::AppCaches => Icon::Broom,
        Category::System => Icon::Shield,
        Category::Wsl => Icon::Penguin,
        Category::Downloads => Icon::Download,
        Category::Installers => Icon::Installer,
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
        // the part of the volume Insights and Types cover stays in view above their lists
        if let Some((vi, t, scope, prefix, stale)) = self.pinned_scope() {
            let mut reset = false;
            egui::Frame::NONE.inner_margin(Margin { left: 14, right: 14, top: 2, bottom: 8 }).show(ui, |ui| {
                ui.set_width(ui.available_width());
                if stale {
                    ui.disable();
                }
                reset = self.scope_bar(ui, vi, &t, scope, prefix);
            });
            if reset {
                self.unscope(vi, t.root);
            }
        }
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

    /// The scope header of the Insights or Types tab when it covers part of the
    /// volume: tree and node (those of the earlier insights while they are
    /// shown dimmed), what the header says, and whether it is dimmed.
    fn pinned_scope(&self) -> Option<(usize, Arc<Tree>, u32, &'static str, bool)> {
        let vi = self.cur;
        let v = self.vols.get(vi)?;
        let (t, scope, prefix, stale) = match (self.tab, &v.analysis, v.tree.clone(), &v.stale) {
            (SideTab::Insights, Some(_), Some(t), _) => (t, self.side_scope(vi), "In", false),
            (SideTab::Insights, None, Some(_), Some(s)) => (s.tree.clone(), s.scope, "In", true),
            (SideTab::Types, _, Some(t), _) => {
                let loc = types_loc(&t, self.side_scope(vi));
                (t, loc, "File types in", false)
            }
            _ => return None,
        };
        (scope != t.root).then_some((vi, t, scope, prefix, stale))
    }

    /// What "Review & clean" would delete on volume `vi` (commands not included).
    pub(crate) fn ready_bytes(&self, vi: usize) -> u64 {
        // the insights still shown while a rescan is analyzed
        let Some((a, t)) = self.vols.get(vi).and_then(|v| match (&v.analysis, &v.stale) {
            (Some(a), _) => Some((a.clone(), v.tree.clone()?)),
            (None, Some(s)) => Some((s.analysis.clone(), s.tree.clone())),
            _ => None,
        }) else {
            return 0;
        };
        let all: Vec<usize> = (0..a.insights.len()).collect();
        let [win, wsl, _] = ticked_split(&t, &a, &all, None, vi, &self.item_sel, &self.item_mode);
        win + wsl
    }

    fn item_selected(&self, vi: usize, ins: &Insight, i: usize) -> bool {
        ticked(&self.item_sel, vi, ins, i)
    }

    /// Clean mode picked for item `i`: an index for `Item::mode`, 0 (its own) unless the user picked another.
    fn mode_of(&self, vi: usize, ins: &Insight, i: usize) -> usize {
        mode_in(&self.item_mode, vi, ins, i)
    }

    /// Picks clean mode `k` for item `i`.
    fn set_mode(&mut self, vi: usize, ins: &Insight, i: usize, k: usize) {
        let key = sel_key(vi, ins, i);
        if k == 0 {
            self.item_mode.remove(&key);
        } else {
            self.item_mode.insert(key, k);
        }
        // card sizes and totals follow the mode
        self.scope_cache = None;
    }

    /// Chip naming the clean mode picked for item `i`, left-centered at `at`;
    /// a click lists every mode to pick another. Returns its width.
    fn mode_chip(&mut self, ui: &mut Ui, at: egui::Pos2, vi: usize, ins: &Insight, i: usize) -> f32 {
        let pal = self.pal;
        let it = &ins.items[i];
        let m = self.mode_of(vi, ins, i);
        let r = Rect::from_min_size(pos2(at.x, at.y - 8.0), vec2(mode_chip_w(ui, it.mode_name(m)), 16.0));
        let resp = ui.interact(r, ui.scope_id().with(("mode", sel_key(vi, ins, i))), Sense::click());
        let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
        ui.painter().rect_filled(r, CornerRadius::same(8), with_alpha(pal.accent, if resp.hovered() || open { 0.22 } else { 0.11 }));
        ui.painter().text(pos2(r.min.x + 7.0, r.center().y), Align2::LEFT_CENTER, it.mode_name(m), font_semi(10.5), pal.accent);
        icons::paint(ui.painter(), Rect::from_min_size(pos2(r.max.x - 16.0, r.center().y - 5.0), vec2(10.0, 10.0)), Icon::ChevronDown, pal.accent);
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("How this is cleaned; click for the other ways");
        let mut pick = None;
        egui::Popup::menu(&resp).show(|ui| pick = mode_menu(ui, &pal, it, m));
        if let Some(k) = pick.filter(|&k| k != m) {
            self.set_mode(vi, ins, i, k);
        }
        r.width()
    }

    /// The node the Insights and Types tabs are about: the selection, or the
    /// location when nothing is selected (as in Details), unless a hold applies.
    pub(crate) fn side_scope(&self, vi: usize) -> u32 {
        let v = &self.vols[vi];
        let target = v.view.selected.unwrap_or(v.view.location);
        v.view.hold.and_then(|h| h.scope_for(v.gen, target)).unwrap_or(target)
    }

    /// Selects `n` from the sidebar without moving the sidebar's scope.
    fn select_keep_scope(&mut self, vi: usize, n: u32) {
        let scope = self.side_scope(vi);
        self.vols[vi].view.hold = Some(ScopeHold { gen: self.vols[vi].gen, target: n, scope });
        self.acts.push(Act::Select(vi, n, true));
    }

    /// Back to the whole volume, keeping the selection.
    pub(crate) fn unscope(&mut self, vi: usize, root: u32) {
        let gen = self.vols[vi].gen;
        let v = &mut self.vols[vi].view;
        let target = v.selected.unwrap_or(v.location);
        v.hold = Some(ScopeHold { gen, target, scope: root });
    }

    /// Insight items in the current sidebar scope (cached per volume, tree, analysis and scope).
    fn scoped(&mut self, vi: usize, t: &Tree, a: &insights::Analysis) -> Arc<ScopeCache> {
        let v = &self.vols[vi];
        let key = match (&v.analysis, &v.stale) {
            // the earlier insights as they were shown
            (None, Some(s)) => (vi, s.gen, s.seq, s.scope),
            _ => (vi, v.gen, v.analysis_seq, self.side_scope(vi)),
        };
        if let Some(c) = self.scope_cache.as_ref().filter(|c| c.key == key) {
            return c.clone();
        }
        let c = Arc::new(scope_items(t, a, key, &self.item_mode));
        self.scope_cache = Some(c.clone());
        c
    }

    /// Header over Insights and Types when they cover part of the volume: what
    /// that part is, and a control back to the whole volume (true when clicked).
    fn scope_bar(&self, ui: &mut Ui, vi: usize, t: &Tree, scope: u32, prefix: &str) -> bool {
        let pal = self.pal;
        let whole = format!("Whole {}", self.vols[vi].kind.noun());
        let mut reset = false;
        let frame = egui::Frame::new()
            .fill(with_alpha(pal.accent, 0.07))
            .stroke(Stroke::new(1.0, with_alpha(pal.accent, 0.28)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin { left: 10, right: 10, top: 7, bottom: 7 });
        frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            let w = ui.available_width();
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                self.node_icon(ui.painter(), r, t, scope);
                ui.add_space(2.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::link(ui, &pal, Some(Icon::Close), &whole, 12.0).on_hover_text(format!("Back to the {}; the selection stays", whole.to_lowercase())).clicked() {
                        reset = true;
                    }
                    ui.add_space(8.0);
                    let tw = ui.available_width();
                    let (r, _) = ui.allocate_exact_size(vec2(tw, 18.0), Sense::hover());
                    widgets::text_trunc(ui, r.left_center(), Align2::LEFT_CENTER, &format!("{prefix} {}", display_name(t, scope)), font_semi(13.0), pal.text, tw);
                });
            });
            let full = t.path(scope);
            let path = Some(self.short_path(vi, &full)).filter(|p| p != "~").unwrap_or(full);
            let (r, resp) = ui.allocate_exact_size(vec2(w, 16.0), Sense::hover());
            let short = widgets::middle_ellipsis(ui, &path, &font(11.5), w - 24.0);
            if short != path {
                resp.on_hover_text(&path);
            }
            ui.painter().text(pos2(r.min.x + 24.0, r.center().y), Align2::LEFT_CENTER, short, font(11.5), pal.text3);
        });
        reset
    }

    fn insights_tab(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let vi = self.cur;
        let Some(v) = self.vols.get(vi) else { return };
        // after a rescan the earlier insights stay up, dimmed, until the new ones arrive
        let (a, tree, stale) = match (v.analysis.clone(), v.tree.clone(), &v.stale) {
            (Some(a), Some(t), _) => (a, t, false),
            (None, Some(_), Some(s)) => (s.analysis.clone(), s.tree.clone(), true),
            _ => {
                let msg = match &v.analysis_error {
                    Some(e) if !v.analyzing => format!("The insights broke off with an {e}\nF5 scans again."),
                    _ if v.tree.is_some() || v.analyzing => "Analyzing…".into(),
                    _ => "Insights appear after the scan.".into(),
                };
                ui.add_space(30.0);
                ui.vertical_centered(|ui| {
                    ui.label(egui::RichText::new(msg).font(font(13.0)).color(pal.text3));
                });
                return;
            }
        };
        if stale {
            // in the tab row, so nothing below moves
            let clip = ui.clip_rect();
            let p = ui.ctx().layer_painter(ui.layer_id());
            let g = p.layout_no_wrap("Updating…".into(), font(12.0), pal.text3);
            let x = clip.max.x - 14.0 - g.size().x;
            let cy = clip.min.y - 29.0;
            icons::spinner(&p, Rect::from_center_size(pos2(x - 12.0, cy), vec2(14.0, 14.0)), pal.accent, ui.input(|i| i.time));
            p.galley(pos2(x, cy - g.size().y / 2.0), g, pal.text3);
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
            ui.disable();
        }
        let sc = self.scoped(vi, &tree, &a);
        let scope = sc.key.3;
        let scoped = scope != tree.root;
        top_on_change(ui, "insights", (vi, path_key(&tree, scope)));
        // below the root, cards with nothing in scope stay out
        let cards: Vec<usize> = (0..a.insights.len()).filter(|&ii| !scoped || !sc.items[ii].is_empty()).collect();
        let inside = if tree.is_dir(scope) { "inside" } else { "for" };
        if scoped && cards.is_empty() {
            let mut reset = false;
            egui::Frame::new().fill(pal.card).stroke(Stroke::new(1.0, pal.border_soft)).corner_radius(CornerRadius::same(12)).inner_margin(Margin::same(16)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                    icons::paint(ui.painter(), r, Icon::Check, pal.safe);
                    let w = ui.available_width();
                    let (r, _) = ui.allocate_exact_size(vec2(w, 20.0), Sense::hover());
                    widgets::text_trunc(ui, r.left_center(), Align2::LEFT_CENTER, &format!("No suggestions {inside} {}", display_name(&tree, scope)), font_semi(15.0), pal.text, w);
                });
                ui.add_space(4.0);
                let msg = if tree.is_dir(scope) { "No caches, build output, installers or leftovers in this folder." } else { "Not a cache, build output, installer or leftover." };
                ui.add(egui::Label::new(egui::RichText::new(msg).font(font(12.0)).color(pal.text3)).wrap());
                ui.add_space(10.0);
                let whole = format!("Show the whole {}", self.vols[vi].kind.noun());
                reset = widgets::button(ui, &pal, None, &whole, 0, true).clicked();
            });
            if reset {
                self.unscope(vi, tree.root);
            }
            return;
        }
        // ---- summary: what the selection frees, and where
        let [sel_win, sel_wsl, sel_cmd] = ticked_split(&tree, &a, &cards, Some(&sc), vi, &self.item_sel, &self.item_mode);
        let totals = sc.totals;
        let review = totals[2];
        let safe_now = sel_win + sel_wsl + sel_cmd;
        // the headline is what deleting frees; commands only promise "up to"
        let del_now = sel_win + sel_wsl;
        if totals.iter().all(|&x| x == 0) && safe_now == 0 {
            let noun = self.vols[vi].kind.noun();
            egui::Frame::new().fill(pal.card).stroke(Stroke::new(1.0, pal.border_soft)).corner_radius(CornerRadius::same(12)).inner_margin(Margin::same(16)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                    icons::paint(ui.painter(), r, Icon::Check, pal.safe);
                    ui.label(egui::RichText::new("Nothing to clean here").font(font_semi(15.0)).color(pal.text));
                });
                ui.add_space(4.0);
                let none = if scoped && !tree.is_dir(scope) {
                    "Not a cache, build output, installer or leftover.".to_string()
                } else {
                    format!("No caches, build output, installers or leftovers in this {}.", if scoped { "folder" } else { noun })
                };
                ui.add(
                    egui::Label::new(egui::RichText::new(format!("{none} The treemap and Types tab still show where the space goes.")).font(font(12.0)).color(pal.text3)).wrap(),
                );
            });
        } else {
            egui::Frame::new().fill(pal.card).stroke(Stroke::new(1.0, pal.border_soft)).corner_radius(CornerRadius::same(12)).inner_margin(Margin::same(16)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let cleanable = totals[0] + totals[1];
                // a disk image is looked inside, not cleaned: the cards say what is there
                let image = self.vols[vi].kind == VolKind::Image;
                ui.horizontal(|ui| {
                    let (big, what) = if image {
                        (fmt::size(cleanable + review), "of caches and leftovers inside")
                    } else if del_now > 0 {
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
                    let hint = if image {
                        "Nothing in a disk image is cleaned from here. Start the machine it belongs to and clean up there; for a WSL distro, its drive's tab does it."
                    } else if cleanable > 0 {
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
                if !image && (enabled || cleanable > 0) && widgets::button(ui, &pal, Some(Icon::Broom), &label, 1, enabled).clicked() {
                    match self.plan_from_insights(vi, &tree, &a, None, &sc) {
                        Ok(p) => self.acts.push(Act::Clean(p)),
                        Err(e) => self.toast(e, false),
                    }
                }
            });
        }
        // ---- growth: the drive's, or what grew or shrank inside the scope
        // (the scope's own change comes from the snapshot compared with: the rows are only the largest ones)
        let mut exact = None;
        let growth = self.vols[vi].growth.clone().and_then(|mut g| {
            let mut delta = g.net.unwrap_or(0);
            if scoped {
                let path = tree.path(scope);
                g.changes = changes_in(&g.changes, &path);
                exact = self.vols[vi].baseline.as_ref().and_then(|b| snap_alloc(b, &path)).map(|old| tree.node(scope).alloc as i64 - old as i64);
                delta = exact.unwrap_or(0);
            }
            // nothing worth a card when it barely changed
            (!g.changes.is_empty() || delta.unsigned_abs() >= history::NET_MIN).then_some(g)
        });
        if let Some(g) = growth {
            ui.add_space(10.0);
            self.growth_card(ui, &g, vi, scoped.then(|| (display_name(&tree, scope), exact)));
        }
        ui.add_space(12.0);
        // ---- filters, when there is more than one group to choose from
        let kinds = |m: u8, ii: usize| m | 1 << a.insights[ii].safety as u8;
        let groups = cards.iter().fold(0, |m, &ii| kinds(m, ii)).count_ones();
        // the filter is about the whole drive: a part of it with one kind of card keeps it
        if (0..a.insights.len()).fold(0, kinds).count_ones() < 2 {
            self.filter = None;
        }
        let chips = groups >= 2 || self.filter.is_some();
        let any_open = cards.iter().any(|&ii| self.open_cards.contains(&a.insights[ii].id));
        if chips || !cards.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                // click a chip to show only that kind of card, again to show all
                let opts: [(Option<Safety>, &str); 4] =
                    [(Some(Safety::Safe), "Safe to clean"), (Some(Safety::Rebuild), "Rebuildable"), (Some(Safety::Review), "Review first"), (Some(Safety::Info), "Good to know")];
                for (f, label) in opts.into_iter().filter(|_| chips) {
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
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.filter = if on { None } else { f };
                    }
                }
                if !cards.is_empty() {
                    // right-aligned, on the chips' last line when it fits; always there (dimmed
                    // while no card is open), so opening the first card moves nothing
                    let w = ui.fonts_mut(|fo| fo.layout_no_wrap("Collapse all".into(), font_semi(12.0), Color32::PLACEHOLDER)).size().x + 1.0;
                    // (available_width is the whole row width in a wrapping layout)
                    if ui.available_rect_before_wrap().width() < w {
                        ui.end_row();
                    }
                    ui.add_space((ui.available_rect_before_wrap().width() - w).max(0.0));
                    if ui.add_enabled_ui(any_open, |ui| widgets::link(ui, &pal, None, "Collapse all", 12.0).on_hover_text("Close every open card")).inner.clicked() {
                        self.open_cards.clear();
                    }
                }
            });
        }
        if self.filter.is_some_and(|f| !cards.iter().any(|&ii| a.insights[ii].safety == f)) {
            ui.add_space(10.0);
            let what = if scoped { format!("Nothing of this kind {inside} {}.", display_name(&tree, scope)) } else { "Nothing of this kind here.".into() };
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new(what).font(font(12.0)).color(pal.text3));
                if widgets::link(ui, &pal, None, "Show all", 12.0).clicked() {
                    self.filter = None;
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
            let mut list: Vec<usize> = cards.iter().copied().filter(|&ii| a.insights[ii].safety == s).collect();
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
            // biggest first, by what the card shows (large files by what deleting them frees)
            let size = |ii: usize| if !scoped && a.insights[ii].category == Category::LargeFiles { a.insights[ii].bytes } else { sc.bytes[ii] };
            list.sort_by(|&x, &y| size(y).cmp(&size(x)).then_with(|| a.insights[y].score.partial_cmp(&a.insights[x].score).unwrap_or(std::cmp::Ordering::Equal)));
            for ii in list {
                let top = ui.cursor().min.y;
                self.insight_card(ui, vi, &tree, &a, ii, &sc);
                if self.scroll_card.as_deref() == Some(a.insights[ii].id.as_str()) {
                    let r = Rect::from_min_max(pos2(ui.min_rect().left(), top), pos2(ui.min_rect().right(), ui.cursor().min.y));
                    ui.scroll_to_rect(r, Some(egui::Align::TOP));
                    self.scroll_card = None;
                }
                ui.add_space(6.0);
            }
        }
        ui.add_space(10.0);
        let n = cards.len();
        // what the size threshold left out, so a suggestion that went missing has its reason
        let (hn, hb) = if scoped { (0, 0) } else { a.hidden };
        if n > 0 || hn > 0 {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let dim = |ui: &mut Ui, s: String| ui.label(egui::RichText::new(s).font(font(11.0)).color(pal.text3));
                if n > 0 {
                    dim(ui, format!("{n} insight{} in {} ms", if n == 1 { "" } else { "s" }, a.ms));
                }
                if hn > 0 {
                    if n > 0 {
                        dim(ui, "\u{b7}".into());
                    }
                    let text = format!("{} under {} MB hidden ({})", fmt::count_of(hn as u64, "item", "items"), self.settings.min_insight_mb, fmt::size(hb));
                    let tip = "Smaller than \"Hide insights smaller than\" in Settings, and too few on their side of a card (Windows, a WSL distro) to add up to it. Click to change the setting.";
                    if widgets::link(ui, &pal, None, &text, 11.0).on_hover_text(tip).clicked() {
                        self.show_settings = true;
                    }
                }
            });
        }
    }

    /// How the drive changed since the snapshot compared with; with `scope`, its
    /// name and own change (when the snapshot has it) and the rows of `g` inside it.
    fn growth_card(&mut self, ui: &mut Ui, g: &strata_core::history::Growth, vi: usize, scope: Option<(String, Option<i64>)>) {
        let pal = self.pal;
        // without the scope's own figure the rows' sum would understate it: name no total
        let net = match &scope {
            Some((_, d)) => *d,
            None => g.net,
        };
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
                let head = history::headline(net, scope.as_ref().map(|s| s.0.as_str()), &since);
                // only a shrink the headline names is good news
                let col = if net.is_some_and(|d| d < 0 && d.unsigned_abs() >= history::NET_MIN) { pal.safe } else { pal.text };
                let w = ui.available_width();
                let (r, _) = ui.allocate_exact_size(vec2(w, 18.0), Sense::hover());
                widgets::text_trunc(ui, r.left_center(), Align2::LEFT_CENTER, &head, font_semi(13.5), col, w);
            });
            // the line is the whole drive's
            if scope.is_none() && g.series.len() >= 3 {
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
                        self.select_keep_scope(vi, n);
                    }
                }
            }
            // what the comparison left out has no rows above: say so, and offer to look inside a
            // distro the drive shown now has not (a stopped one is started, as the WSL chip says)
            let unread = (scope.is_none() && !g.unreadable.is_empty()).then(|| {
                let names: Vec<String> = g.unreadable.iter().take(3).map(|p| self.short_path(vi, p)).collect();
                let more = g.unreadable.len().saturating_sub(names.len());
                let it = if g.unreadable.len() == 1 { "it" } else { "them" };
                let names = if more > 0 { format!("{} and {more} more", names.join(", ")) } else { names.join(", ") };
                format!("{names} not compared: one of the two scans could not open {it}")
            });
            if scope.is_none() && (!g.not_compared.is_empty() || unread.is_some()) {
                ui.add_space(2.0);
                egui::Frame::new().inner_margin(Margin { left: 4, right: 4, top: 0, bottom: 0 }).show(ui, |ui| {
                    let note = |ui: &mut Ui, s: String| ui.add(egui::Label::new(egui::RichText::new(s).font(font(11.0)).color(pal.text3)).wrap());
                    if !g.not_compared.is_empty() {
                        note(ui, format!("{} (WSL) not compared: looked inside in one scan only", g.not_compared.join(", ")));
                    }
                    // registered distros on this drive only, by their registered name
                    let offer: Vec<(String, bool)> = self.vols[vi]
                        .wsl
                        .iter()
                        .filter(|s| !is_internal_distro(&s.distro.name) && !s.state.busy())
                        .filter(|s| g.not_compared.iter().any(|d| d.eq_ignore_ascii_case(&s.distro.name)))
                        .filter(|s| !t.grafts.iter().any(|x| x.distro.eq_ignore_ascii_case(&s.distro.name)))
                        .map(|s| (s.distro.name.clone(), s.distro.running))
                        .collect();
                    for (d, running) in offer.into_iter().filter(|_| !self.demo) {
                        let label = if running { format!("Look inside {d}") } else { format!("Start {d} and look inside") };
                        let r = widgets::link(ui, &pal, None, &label, 11.0);
                        let r = if running { r } else { r.on_hover_text(format!("{d} is not running. Looking inside starts it (a few seconds) and leaves it running.")) };
                        if r.clicked() {
                            self.acts.push(Act::ScanWsl(d));
                        }
                    }
                    if let Some(s) = unread {
                        note(ui, s);
                    }
                });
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

    fn insight_card(&mut self, ui: &mut Ui, vi: usize, t: &Arc<Tree>, a: &Arc<insights::Analysis>, ii: usize, sc: &ScopeCache) {
        let pal = self.pal;
        let ins = &a.insights[ii];
        // the card covers only its items in the sidebar scope
        let idx = &sc.items[ii];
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
            let size_txt = if sc.bytes[ii] > 0 { fmt::size(sc.bytes[ii]) } else { "—".into() };
            let sg = ui.fonts_mut(|f| f.layout_no_wrap(size_txt.clone(), font_semi(14.0), pal.text));
            let sw = sg.size().x;
            p.galley(pos2(hr.max.x - sw - 18.0, hr.min.y + 4.0), sg, pal.text);
            icons::paint(&p, Rect::from_min_size(pos2(hr.max.x - 14.0, hr.min.y + 6.0), vec2(14.0, 14.0)), if open { Icon::ChevronDown } else { Icon::ChevronRight }, pal.text3);
            let mut tw = hr.width() - 44.0 - sw - 24.0;
            // a card about one WSL distro is tagged like its items, so a cut title still tells it from the Windows one
            if let Some(d) = ins.distro.as_deref().filter(|d| !ins.plain_title().contains(d)) {
                // the title keeps 80 px; the tag names the distro when the title fits beside it or
                // other distros have cards too (cut to the room left), else says WSL, else is a penguin
                let room = tw - 86.0;
                let title_w = ui.fonts_mut(|f| f.layout_no_wrap(ins.plain_title().to_string(), font_semi(13.5), Color32::PLACEHOLDER)).size().x;
                let several = a.insights.iter().any(|x| x.distro.as_deref().is_some_and(|x| x != d));
                let full = wsl_tag_w(ui, d);
                let text = if (several && room >= 70.0) || (title_w + full + 6.0 <= tw && full <= room) {
                    Some(d)
                } else if wsl_tag_w(ui, "WSL") <= room {
                    Some("WSL")
                } else {
                    (room >= 24.0).then_some("")
                };
                if let Some(text) = text {
                    tw -= paint_wsl_tag(ui, &pal, pos2(ic.max.x + 10.0 + tw, hr.min.y + 3.0), text, room - 26.0);
                }
            }
            widgets::text_trunc(ui, pos2(ic.max.x + 10.0, hr.min.y + 3.0), Align2::LEFT_TOP, ins.plain_title(), font_semi(13.5), pal.text, tw);
            let sum_w = hr.width() - 44.0;
            let summary = if let Some(h) = &sc.here[ii] {
                // a duplicates card in a folder: its copies there, the names of the items that fit whole
                let names: Vec<&str> = idx.iter().take(6).map(|&i| ins.items[i as usize].label.as_str()).collect();
                widgets::fit_parts(ui, &copies_here(h.copies, h.kept), &names, idx.len(), &font(12.0), sum_w)
            } else if idx.len() < ins.items.len() {
                // the card's own summary names items that are not here: the names of those here that fit whole
                let names: Vec<&str> = idx.iter().take(6).map(|&i| ins.items[i as usize].label.as_str()).collect();
                widgets::fit_parts(ui, &format!("{} of {} here", idx.len(), ins.items.len()), &names, idx.len(), &font(12.0), sum_w)
            } else {
                ins.summary.clone()
            };
            widgets::text_trunc(ui, pos2(ic.max.x + 10.0, hr.min.y + 22.0), Align2::LEFT_TOP, &summary, font(12.0), pal.text3, sum_w);
            if hresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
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
            let n = idx.len();
            let listed = self.card_shown.get(&ins.id).copied().unwrap_or(PAGE).min(n);
            let pickable: Vec<usize> = idx.iter().map(|&i| i as usize).filter(|&i| ins.items[i].clean != Clean::None).collect();
            let selectable = !pickable.is_empty();
            if pickable.len() >= 2 {
                // ticks every item of the card in scope, also the ones not listed yet
                let on = pickable.iter().filter(|&&i| self.item_selected(vi, ins, i)).count();
                let state = if on == 0 {
                    Some(false)
                } else if on == pickable.len() {
                    Some(true)
                } else {
                    None
                };
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(r, CornerRadius::same(5), pal.hover);
                }
                widgets::check3(ui, &pal, state, Rect::from_min_size(pos2(r.min.x + 4.0, r.center().y - 9.0), vec2(18.0, 18.0)), resp.hovered());
                let label = if n > listed { format!("Select all {}", pickable.len()) } else { "Select all".into() };
                ui.painter().text(pos2(r.min.x + 30.0, r.center().y), Align2::LEFT_CENTER, label, font_semi(12.5), pal.text2);
                if on > 0 {
                    ui.painter().text(pos2(r.max.x - 4.0, r.center().y), Align2::RIGHT_CENTER, format!("{on} of {} ticked", pickable.len()), font(11.5), pal.text3);
                }
                ui.painter().hline(r.min.x + 4.0..=r.max.x - 4.0, r.max.y + 1.5, Stroke::new(1.0, pal.border_soft));
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    let to = state != Some(true);
                    for &i in &pickable {
                        self.item_sel.insert(sel_key(vi, ins, i), to);
                    }
                }
                ui.add_space(4.0);
            }
            // the marking shows on rows of the live tree only (dimmed earlier insights hold another tree's ids)
            let live = self.vols[vi].tree.as_ref().is_some_and(|x| Arc::ptr_eq(x, t));
            for (pos, &i) in idx[..listed].iter().enumerate() {
                let i = i as usize;
                let it = &ins.items[i];
                let sel = self.item_selected(vi, ins, i);
                let m = self.mode_of(vi, ins, i);
                let bytes = how(it, m).1;
                // items with other clean modes show the one picked on the second line
                let modes = !it.alts.is_empty();
                let one_line = it.note.is_empty() && !modes;
                let row_h = if one_line { 26.0 } else { 36.0 };
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                // selected or marked as in the tree
                if live && crate::view_center::lit(&self.vols[vi].view, it.node) {
                    ui.painter().rect_filled(r, CornerRadius::same(5), pal.accent_soft);
                } else if resp.hovered() {
                    ui.painter().rect_filled(r, CornerRadius::same(5), pal.hover);
                }
                if resp.hovered() {
                    self.hover_node = Some((vi, it.node));
                }
                let mut x = r.min.x + 4.0;
                if selectable && it.clean != Clean::None {
                    let cb = Rect::from_min_size(pos2(x, r.center().y - 9.0), vec2(18.0, 18.0));
                    // by index: items can share a node (Docker's are all its disk)
                    let cresp = ui.interact(cb, ui.scope_id().with(("cb", &ins.id, i)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                    widgets::check(ui, &pal, sel, cb, cresp.hovered());
                    if cresp.clicked() {
                        self.item_sel.insert(sel_key(vi, ins, i), !sel);
                    }
                    x += 26.0;
                }
                let size_w = 74.0;
                let mut label_w = r.max.x - x - size_w - 6.0;
                let ty = if one_line { r.center().y - 8.0 } else { r.min.y + 3.0 };
                // items inside a WSL distro say so, whatever card they are in
                let dup = !it.copies.is_empty();
                let distro = item_distro(t, it);
                if let Some(d) = &distro {
                    label_w -= wsl_tag(ui, &pal, pos2(x + label_w, ty - 0.5), d, &it.label, label_w);
                }
                widgets::text_trunc(ui, pos2(x, ty), Align2::LEFT_TOP, &it.label, font(12.5), pal.text, label_w);
                let mut nx = x;
                if modes {
                    nx += self.mode_chip(ui, pos2(x, r.min.y + 26.0), vi, ins, i) + 6.0;
                }
                if !it.note.is_empty() {
                    // a duplicate's places take the row's width: nothing sits under its size (`shared` is 0)
                    let note_w = if dup { r.max.x - nx - 4.0 } else { r.max.x - nx - size_w - 6.0 };
                    let note = if dup {
                        // "3 copies · ISOs, Downloads +1": the places that fit whole, the hover lists every copy
                        let places: Vec<&str> = it.copies.iter().take(6).map(|c| c.place.as_str()).collect();
                        std::borrow::Cow::Owned(widgets::fit_parts(ui, dup_head(it), &places, it.copies.len(), &font(11.0), note_w))
                    } else {
                        std::borrow::Cow::Borrowed(it.note.as_str())
                    };
                    widgets::text_trunc(ui, pos2(nx, r.min.y + 19.0), Align2::LEFT_TOP, &note, font(11.0), pal.text3, note_w);
                }
                let shown = if bytes > 0 || it.size == 0 { bytes } else { it.size };
                match sc.here[ii].as_ref().map(|h| h.bytes[pos]) {
                    // a duplicate in a folder scope: what goes here, as the card's size counts it
                    Some(0) => {
                        ui.painter().text(pos2(r.max.x - 4.0, ty), Align2::RIGHT_TOP, "kept", font(12.0), pal.text3);
                    }
                    Some(b) => {
                        ui.painter().text(pos2(r.max.x - 4.0, ty), Align2::RIGHT_TOP, fmt::size(b), font_semi(12.0), pal.text);
                    }
                    None => {
                        ui.painter().text(pos2(r.max.x - 4.0, ty), Align2::RIGHT_TOP, if shown > 0 { fmt::size(shown) } else { String::new() }, font_semi(12.0), pal.text);
                    }
                }
                // hard links the deletion leaves behind: known for the item's own mode only
                // (another mode's size also leaves out the items inside)
                if m == 0 && it.shared > (64 << 20) {
                    ui.painter().text(pos2(r.max.x - 4.0, r.min.y + 19.0), Align2::RIGHT_TOP, format!("of {}", fmt::size(it.size)), font(10.5), pal.text3);
                }
                let node = it.node;
                let resp = if dup {
                    // every copy, built only while hovered
                    resp.on_hover_ui(|ui| self.dup_hover(ui, vi, t, it))
                } else {
                    let tt = t.clone();
                    resp.on_hover_ui(move |ui| {
                        ui.label(tt.path(node));
                        if let Some(d) = &distro {
                            ui.label(egui::RichText::new(format!("Inside WSL · {d}")).color(pal.text3));
                        }
                    })
                };
                if resp.clicked() {
                    let m = ui.input(|i| i.modifiers);
                    if m.command || m.shift {
                        // Ctrl/Shift-click marks rows of this card, as in the tree
                        let card: Vec<u32> = idx.iter().map(|&j| ins.items[j as usize].node).collect();
                        let (marked, anchor) = mark_rows(&card, listed, &self.vols[vi].view, it.node, !m.command);
                        self.select_keep_scope(vi, it.node);
                        self.acts.push(Act::Mark(vi, marked, anchor));
                    } else {
                        // selecting from here keeps the list as it is
                        self.select_keep_scope(vi, it.node);
                    }
                }
                let node = it.node;
                resp.context_menu(|ui| {
                    // a row the user ticked offers to exclude every ticked one, unless the analysis'
                    // own ticks are among them (one click would take the card's defaults along)
                    let ticked = user_ticks(ins, &pickable, &idx[listed..], i, |j| self.item_selected(vi, ins, j));
                    if self.node_menu_with(ui, vi, t, node, ticked) {
                        let nodes: Vec<u32> = pickable.iter().filter(|&&j| self.item_selected(vi, ins, j)).map(|&j| ins.items[j].node).collect();
                        self.acts.push(Act::Exclude(crate::view_center::exclusion_paths(t, &nodes)));
                    }
                });
            }
            // paging: next 20, all, or back to the first few
            let rest = n - listed;
            if rest > 0 || listed > PAGE {
                ui.add_space(4.0);
                ui.scope(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if rest > NEXT && widgets::link(ui, &pal, None, &format!("Show next {NEXT}"), 12.0).clicked() {
                        self.card_shown.insert(ins.id.clone(), listed + NEXT);
                    }
                    ui.horizontal(|ui| {
                        if rest > 0 && widgets::link(ui, &pal, None, &format!("Show all {n}"), 12.0).clicked() {
                            self.card_shown.insert(ins.id.clone(), usize::MAX);
                        }
                        if listed > PAGE {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if widgets::link(ui, &pal, None, "Show fewer", 12.0).clicked() {
                                    self.card_shown.remove(&ins.id);
                                    self.scroll_card = Some(ins.id.clone());
                                }
                            });
                        }
                    });
                });
            }
            if ins.category == Category::LargeFiles && widgets::link(ui, &pal, None, "List every file over 500 MB", 12.0).clicked() {
                self.search.text = ">500mb".into();
                self.search.active = true;
                self.request_search();
            }
            // the card's places scanned again, after a command or a cleanup elsewhere, with those of
            // its cards for the other sides (what a rescan really takes, the outermost places, is
            // sorted out on the click)
            let (mut places, more, side) = crate::rescan::card_places(t, a, ii, &sc.items);
            // (inside a disk image nothing is scanned again by itself)
            if !places.is_empty() && self.vols[vi].kind != VolKind::Image {
                let (label, tip) = crate::rescan::card_link(places.len(), more.len(), side);
                if widgets::link(ui, &pal, Some(Icon::Refresh), &label, 12.0).on_hover_text(tip).clicked() {
                    places.extend(more);
                    self.acts.push(Act::RescanItems(vi, crate::rescan::paths_of(t, &places)));
                }
            }
            ui.add_space(8.0);
            // actions
            ui.horizontal_wrapped(|ui| {
                // what deleting frees, and apart from it what commands may (as the summary and the dialog count)
                let (del, cmd, cmd_n, any_sel) = selected_frees(ins, idx, sc.here[ii].as_ref(), |i| self.item_selected(vi, ins, i), |i| self.mode_of(vi, ins, i));
                if selectable {
                    let label = match (del, cmd_n) {
                        (0, 0) => "Clean selected".to_string(),
                        (d, 0) => format!("Clean selected · {}", fmt::size(d)),
                        (0, _) if cmd > 0 => format!("Clean selected · up to {}", fmt::size(cmd)),
                        (0, n) => format!("Clean selected · {}", fmt::count_of(n as u64, "command", "commands")),
                        (d, n) => format!("Clean selected · {} + {}", fmt::size(d), fmt::count_of(n as u64, "command", "commands")),
                    };
                    let mut resp = widgets::button(ui, &pal, Some(Icon::Broom), &label, 1, any_sel);
                    if del > 0 && cmd > 0 {
                        resp = resp.on_hover_text(format!("The commands free up to {} more", fmt::size(cmd)));
                    }
                    if resp.clicked() {
                        match self.card_plan(vi, t, a, ii, sc) {
                            Ok(p) => self.acts.push(Act::Clean(p)),
                            Err(e) => self.toast(e, false),
                        }
                    }
                }
                // the card's command once per side, named by its side when there are several
                for c in &ins.cmds {
                    let label = match shell_side(&c.shell).filter(|_| ins.cmds.len() > 1) {
                        Some(side) => format!("Run in {side}…"),
                        None => "Run command…".into(),
                    };
                    // the button and its copy icon wrap together (as `widgets::button` and `icon_button` measure)
                    let w = ui.fonts_mut(|f| f.layout_no_wrap(label.clone(), font_semi(13.0), Color32::PLACEHOLDER)).size().x + 46.0 + ui.spacing().item_spacing.x + 30.0;
                    if ui.available_rect_before_wrap().width() < w {
                        ui.end_row();
                    }
                    if widgets::button(ui, &pal, Some(Icon::Terminal), &label, 0, true).on_hover_text(&c.text).clicked() {
                        let places = crate::rescan::cmd_places(t, idx.iter().map(|&i| ins.items[i as usize].node), &c.shell);
                        self.acts.push(Act::RunCmd(ins.title.clone(), c.clone(), places, Some((ins.id.clone(), ins.safety))));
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
            if !ins.cmds.is_empty() {
                ui.add_space(4.0);
            }
            for c in &ins.cmds {
                use egui::text::{LayoutJob, TextFormat};
                let mut job = LayoutJob::default();
                if let Some(side) = shell_side(&c.shell).filter(|_| ins.cmds.len() > 1) {
                    job.append(&format!("{side}: "), 0.0, TextFormat { font_id: font(11.5), color: pal.text3, ..Default::default() });
                }
                job.append(&c.text, 0.0, TextFormat { font_id: font_mono(11.5), color: pal.text3, ..Default::default() });
                job.wrap.max_width = ui.available_width();
                ui.label(job);
            }
        });
    }

    /// The hover of a duplicate's row: every copy where it is, the ones cleaning
    /// leaves marked (they come first, those inside a duplicate folder last).
    fn dup_hover(&self, ui: &mut Ui, vi: usize, t: &Tree, it: &insights::Item) {
        const MAX: usize = 12;
        let pal = self.pal;
        ui.label(egui::RichText::new(&it.label).font(font_semi(12.5)).color(pal.text));
        ui.label(egui::RichText::new(dup_head(it)).font(font(12.0)).color(pal.text2));
        ui.add_space(2.0);
        // rows as tall as their text (the grid's default is the button height)
        egui::Grid::new("dup-hover").num_columns(2).spacing(vec2(8.0, 3.0)).min_row_height(0.0).show(ui, |ui| {
            for c in it.copies.iter().take(MAX) {
                let keep = if c.keep { "keep" } else { "" };
                ui.label(egui::RichText::new(keep).font(font_semi(11.5)).color(pal.safe));
                let room = if c.inside { 380.0 } else { 460.0 };
                let mut job = egui::text::LayoutJob::default();
                let fmt = |color| egui::TextFormat { font_id: font(11.5), color, ..Default::default() };
                job.append(&widgets::middle_ellipsis(ui, &self.short_path(vi, &t.path(c.node)), &font(11.5), room), 0.0, fmt(pal.text));
                if c.inside {
                    job.append("(in a duplicate folder)", 6.0, fmt(pal.text3));
                }
                if t.node(c.node).flags & flags::SYNCED != 0 {
                    job.append("(synced)", 6.0, fmt(pal.text3));
                }
                ui.add(egui::Label::new(job).extend());
                ui.end_row();
            }
        });
        if it.copies.len() > MAX {
            ui.label(egui::RichText::new(format!("+{} more", it.copies.len() - MAX)).font(font(11.5)).color(pal.text3));
        }
        ui.add_space(2.0);
        for line in ["Cleaning deletes the copies not marked keep.", "Clean selected lists every copy to pick which go."] {
            ui.label(egui::RichText::new(line).font(font(11.5)).color(pal.text3));
        }
    }

    /// The cleanup entry for item `i` of `ins`, in the clean mode picked for it;
    /// Err with the reason when it is refused (None: nothing to clean that way).
    fn item_entry(&self, vi: usize, t: &Tree, ins: &Insight, i: usize) -> Result<CleanEntry, Option<String>> {
        let it = &ins.items[i];
        let m = self.mode_of(vi, ins, i);
        let (clean, cmd, bytes) = it.mode(m);
        let cmd = if clean == Clean::Command { cmd.or_else(|| ins.cmd.clone()) } else { None };
        if clean == Clean::None || (clean == Clean::Command && cmd.is_none()) {
            return Err(None);
        }
        // these finders pick by content, age or name anywhere, not in a known
        // location: deleting what they found gets the checks of a delete by hand
        let anywhere =
            clean != Clean::Command && matches!(ins.category, Category::Duplicates | Category::ColdData | Category::Downloads | Category::Installers | Category::LargeFiles);
        if anywhere {
            if let Some(why) = self.refuse_reason(t, it.node) {
                return Err(Some(why));
            }
        }
        let mut e = self.entry_for(vi, t, it.node, bytes, mode_label(it, m), clean, cmd, it.admin);
        e.group = ins.title.clone();
        e.origin = Origin { insight: ins.id.clone(), safety: Some(ins.safety), rule: it.rule.clone(), suggested: it.selected };
        if anywhere {
            e.danger = self.danger_of(t, it.node);
        }
        Ok(e)
    }

    /// The entries for duplicate item `i` of `ins` (one with copies) as set
    /// `set` of a plan: one per copy outside the duplicate folders, in the
    /// item's order, those `tick` picks ticked. Copies are found by
    /// content anywhere, so deleting one gets the checks of a delete by hand.
    /// The copies inside duplicate folders and the ones refused here go with
    /// the first entry (`DupRef::stays`), so the dialog shows every copy.
    /// Err when no copy can be listed (with why, when one was refused).
    pub(crate) fn dup_entries(&self, vi: usize, t: &Tree, ins: &Insight, i: usize, set: u32, tick: impl Fn(&insights::DupCopy) -> bool) -> Result<Vec<CleanEntry>, Option<String>> {
        let it = &ins.items[i];
        let each = it.copies.iter().map(|c| c.bytes).max().unwrap_or(0);
        let head = dup_head(it).to_string();
        let mut refused = None;
        let mut out: Vec<CleanEntry> = Vec::new();
        let mut stays: Vec<DupStay> = Vec::new();
        // the copy and the folders around it, innermost first
        let up = |n: u32| std::iter::once(n).chain(t.ancestors(n)).collect::<Vec<u32>>();
        for (k, c) in it.copies.iter().enumerate() {
            if c.node as usize >= t.nodes.len() || t.node(c.node).flags & flags::DELETED != 0 {
                continue;
            }
            let path = t.path(c.node);
            let side = match t.graft_of(c.node) {
                Some(g) => format!("WSL {}", g.distro),
                None => drive_of(&path).unwrap_or_else(|| self.vols[vi].name.clone()),
            };
            let mut detail = format!("modified {} · {side}", fmt::date(t.node(c.node).mtime));
            if t.node(c.node).flags & flags::SYNCED != 0 {
                detail.push_str(" · synced: deleting it deletes it in the cloud too");
            }
            let label = self.short_path(vi, &path);
            let linux = t.graft_of(c.node).is_some();
            if c.inside {
                stays.push(DupStay { label, detail, path: path.clone(), bytes: c.bytes, linux, why: "inside a duplicate folder", reason: None, up: up(c.node), listed: false });
                continue;
            }
            let (clean, cmd) = strata_core::dupes::clean_of(t, c.node);
            let by_hand = clean != Clean::Command;
            if by_hand {
                if let Some(why) = self.refuse_reason(t, c.node) {
                    stays.push(DupStay {
                        label,
                        detail,
                        path: path.clone(),
                        bytes: c.bytes,
                        linux,
                        why: "not deletable from here",
                        reason: Some(why.clone()),
                        up: up(c.node),
                        listed: false,
                    });
                    refused = Some(why);
                    continue;
                }
            }
            let mut e = self.entry_for(vi, t, c.node, c.bytes, label, clean, cmd, it.admin);
            e.group = ins.title.clone();
            e.origin = Origin { insight: ins.id.clone(), safety: Some(ins.safety), rule: it.rule.clone(), suggested: it.selected && !c.keep };
            e.on = tick(c);
            if by_hand {
                e.danger = self.danger_of(t, c.node);
            }
            e.dup = Some(DupRef { set, copy: k as u32, name: it.label.clone(), head: head.clone(), each, keep: c.keep, detail, up: up(c.node), stays: Vec::new() });
            out.push(e);
        }
        let Some(first) = out.first_mut().and_then(|e| e.dup.as_mut()) else {
            return Err(refused);
        };
        first.stays = stays;
        Ok(out)
    }

    /// The plan for "Clean selected" in card `ii`.
    pub(crate) fn card_plan(&self, vi: usize, t: &Arc<Tree>, a: &insights::Analysis, ii: usize, sc: &ScopeCache) -> Result<CleanPlan, String> {
        let ins = &a.insights[ii];
        if ins.category != Category::LargeFiles {
            return self.plan_from_insights(vi, t, a, Some(&ins.id), sc);
        }
        // files picked by size alone, anywhere: deleted as by hand, with all its checks
        let nodes: Vec<u32> =
            (0..ins.items.len()).filter(|&i| sc.has(ii, i) && self.item_selected(vi, ins, i) && ins.items[i].clean != Clean::None).map(|i| ins.items[i].node).collect();
        let mut plan = self.plan_for_nodes(vi, &nodes, self.settings.permanent_default)?;
        for e in &mut plan.entries {
            let it = ins.items.iter().find(|it| it.node == e.node);
            e.origin =
                Origin { insight: ins.id.clone(), safety: Some(ins.safety), rule: it.map(|it| it.rule.clone()).unwrap_or_default(), suggested: it.is_some_and(|it| it.selected) };
        }
        Ok(plan)
    }

    /// Builds a cleanup plan from selected insight items in the sidebar scope
    /// (one insight or all); Err says why there is nothing to clean. Large files
    /// are never in it (see `card_plan`).
    pub(crate) fn plan_from_insights(&self, vi: usize, t: &Arc<Tree>, a: &insights::Analysis, only: Option<&String>, sc: &ScopeCache) -> Result<CleanPlan, String> {
        let mut entries: Vec<CleanEntry> = Vec::new();
        let mut seen = rustc_hash::FxHashSet::default();
        let mut cautious = false;
        let mut refused = None;
        // duplicate sets listed so far
        let mut sets = 0u32;
        // in a folder, the copies cleaning deletes there are ticked; the others are listed to pick
        let scope = sc.key.3;
        let tick = |c: &insights::DupCopy| !c.keep && copy_in(t, scope, c);
        for (ii, ins) in a.insights.iter().enumerate() {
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
            for i in 0..ins.items.len() {
                if !self.item_selected(vi, ins, i) || !sc.has(ii, i) {
                    continue;
                }
                // a duplicate lists every copy to pick from
                let found = if ins.items[i].copies.is_empty() { self.item_entry(vi, t, ins, i).map(|e| vec![e]) } else { self.dup_entries(vi, t, ins, i, sets, tick) };
                let found = match found {
                    Ok(v) => v,
                    Err(why) => {
                        refused = why.or(refused);
                        continue;
                    }
                };
                if found.iter().any(|e| e.dup.is_some()) {
                    sets += 1;
                }
                // the copies a set lists without ticks, on its first entry listed
                let mut stays = Vec::new();
                let mut listed: Vec<CleanEntry> = Vec::new();
                for mut e in found {
                    if let Some(d) = e.dup.as_mut() {
                        stays.append(&mut d.stays);
                    }
                    // each folder once per way of cleaning it; a copy another set lists is shown
                    // here without a tick (its tick there decides, and the guard counts it)
                    if !seen.insert((e.node, e.cmd.as_ref().map(|c| c.text.clone()).unwrap_or_default())) {
                        if let Some(d) = e.dup {
                            stays.push(DupStay {
                                label: e.label,
                                detail: d.detail,
                                path: e.path,
                                bytes: e.bytes,
                                linux: e.linux.is_some(),
                                why: "listed above",
                                reason: None,
                                up: d.up,
                                listed: true,
                            });
                        }
                        continue;
                    }
                    if !matches!(ins.safety, Safety::Safe | Safety::Rebuild) {
                        cautious = true;
                    }
                    listed.push(e);
                }
                if let Some(d) = listed.first_mut().and_then(|e| e.dup.as_mut()) {
                    d.stays = stays;
                }
                entries.extend(listed);
            }
        }
        // nested entries stay separate: each item's size already leaves out the
        // items inside it, and the cleanup goes around unticked ones
        if entries.is_empty() {
            return Err(refused.unwrap_or_else(|| "Nothing ticked can be cleaned".into()));
        }
        let title = match only {
            Some(id) => a.insights.iter().find(|i| &i.id == id).map(|i| i.title.clone()).unwrap_or_default(),
            None => "Clean selected items".into(),
        };
        // caches are regenerated, so recycling them only moves the space into the bin
        let permanent = self.settings.permanent_default || !cautious;
        let mut plan = CleanPlan::new(title, PlanKind::Insights, entries, permanent);
        plan.compact = self.compact_opts(&plan.entries);
        Ok(plan)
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
            crate::app::spawn_work(tx, ctx, Work::Stats, move || {
                let nd = *t2.node(n);
                let excl = if nd.flags & flags::VIRTUAL == 0 && n != t2.root && nd.alloc < (1u64 << 42) { Some(t2.exclusive_alloc(n)) } else { None };
                let ages = if nd.is_dir() && nd.child_count > 0 { age_profile(&t2, n, now) } else { [0; 7] };
                Some(crate::app::Msg::DetailStats(key, excl, ages))
            });
        }
        let (excl, buckets) = if ready { self.details_cache.as_ref().map(|c| (c.1, c.2)).unwrap_or((None, [0; 7])) } else { (None, [0; 7]) };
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
        let mut attrs: Vec<(&str, Option<&str>)> = Vec::new();
        for (f, l, tip) in [
            (flags::HIDDEN, "hidden", None),
            (flags::SYSTEM, "system", None),
            (flags::COMPRESSED, "compressed", None),
            (flags::SPARSE, "sparse", None),
            (flags::CLOUD, "cloud placeholder", None),
            // any program can set it: it says nothing about where the data is
            (flags::OFFLINE, "offline attribute", Some("Set by a program or a storage tool; it is not a cloud placeholder. The size on disk is what this drive holds of it. Duplicate search skips it, since reading it could make such a tool fetch data from elsewhere.")),
            (flags::HARDLINK, "hard link", None),
            (flags::REPARSE, "reparse point", None),
            (flags::ENCRYPTED, "encrypted", None),
            (flags::LINUX, "inside WSL", None),
            (flags::ERROR, "not readable", None),
        ] {
            // an online-only file is offline too; the cloud pill says so
            if nd.flags & f != 0 && !(f == flags::OFFLINE && nd.flags & flags::CLOUD != 0) {
                attrs.push((l, tip));
            }
        }
        if !attrs.is_empty() {
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                for (l, tip) in attrs {
                    let r = widgets::pill(ui, l, pal.text3, false);
                    if let Some(tip) = tip {
                        r.on_hover_text(tip);
                    }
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
            let mut best: Option<(usize, usize, usize, u32)> = None; // (depth, insight, item, the node of it holding the selection)
            for (ii, ins) in a.insights.iter().enumerate() {
                if ins.category == Category::LargeFiles {
                    continue;
                }
                for (k, it) in ins.items.iter().enumerate() {
                    // a duplicate through any of its copies, except those inside a duplicate folder:
                    // that folder's item is about them
                    let at = if it.copies.is_empty() {
                        Some(it.node).filter(|&x| t.is_ancestor(x, n))
                    } else {
                        it.copies.iter().filter(|c| !c.inside).map(|c| c.node).find(|&c| t.is_ancestor(c, n))
                    };
                    if let Some(at) = at {
                        let d = t.depth(at);
                        if best.is_none_or(|b| d > b.0) {
                            best = Some((d, ii, k, at));
                        }
                    }
                }
            }
            if let Some((_, ii, k, at)) = best {
                let ins = &a.insights[ii];
                let it = &ins.items[k];
                let m = self.mode_of(vi, ins, k);
                let (clean, bytes) = how(it, m);
                let dup = !it.copies.is_empty();
                // a duplicate's copy is what "Clean this" takes
                let bytes = it.copies.iter().find(|c| c.node == at).map_or(bytes, |c| c.bytes);
                let col = pal.safety(ins.safety);
                ui.add_space(10.0);
                egui::Frame::new().fill(pal.card).stroke(Stroke::new(1.0, pal.border_soft)).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(10)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                        ui.painter().circle_filled(r.center(), 4.0, col);
                        ui.label(egui::RichText::new(format!("Part of \u{201c}{}\u{201d}", ins.plain_title())).font(font_semi(12.5)).color(pal.text));
                        if let Some(d) = ins.distro.as_deref().filter(|d| !ins.plain_title().contains(d)) {
                            let w = wsl_tag_w(ui, d).min(ui.available_width());
                            let (r, _) = ui.allocate_exact_size(vec2(w, 17.0), Sense::hover());
                            paint_wsl_tag(ui, &pal, r.right_top(), d, w - 26.0);
                        }
                    });
                    let what = match (dup, at == n) {
                        (false, true) => it.label.clone(),
                        (false, false) => format!("inside {}", it.label),
                        (true, true) => format!("{} · {}", it.label, dup_head(it)),
                        (true, false) => format!("inside {} · {}", it.label, dup_head(it)),
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(egui::RichText::new(format!("{} · {} · {}", ins.safety.label(), what, fmt::size(bytes))).font(font(12.0)).color(pal.text3));
                        if !it.alts.is_empty() {
                            let (r, _) = ui.allocate_exact_size(vec2(mode_chip_w(ui, it.mode_name(m)), 18.0), Sense::hover());
                            self.mode_chip(ui, r.left_center(), vi, ins, k);
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if *clean != Clean::None && widgets::button(ui, &pal, Some(Icon::Broom), "Clean this…", 0, true).clicked() {
                            // a duplicate's copies to pick from, as its card lists them, the one holding the selection ticked
                            let found = if dup { self.dup_entries(vi, &t, ins, k, 0, |c| c.node == at) } else { self.item_entry(vi, &t, ins, k).map(|e| vec![e]) };
                            match found {
                                Ok(entries) => {
                                    let permanent = self.settings.permanent_default || matches!(ins.safety, Safety::Safe | Safety::Rebuild);
                                    let mut plan = CleanPlan::new(ins.title.clone(), PlanKind::Insights, entries, permanent);
                                    plan.compact = self.compact_opts(&plan.entries);
                                    self.acts.push(Act::Clean(plan));
                                }
                                Err(why) => self.toast(why.unwrap_or_else(|| "Nothing to clean that way".into()), false),
                            }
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
        // a duplicate, or inside a duplicate folder: where the other copies are (whichever card it is part of)
        if let Some(c) = self.vols[vi].dupes.as_deref().and_then(|d| strata_core::dupes::copy_lines(&t, d, n, 8)) {
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                icons::paint(ui.painter(), r, Icon::Copy, pal.text2);
                ui.label(egui::RichText::new(&c.header).font(font_semi(12.5)).color(pal.text2));
            });
            for p in &c.paths {
                let short = widgets::middle_ellipsis(ui, &self.short_path(vi, p), &font(12.0), ui.available_width() - 8.0);
                ui.add(egui::Label::new(egui::RichText::new(short).font(font(12.0)).color(pal.text3)).truncate()).on_hover_text(p);
            }
            if c.more > 0 {
                ui.label(egui::RichText::new(format!("+{} more", c.more)).font(font(12.0)).color(pal.text3));
            }
        }
        // actions
        ui.add_space(12.0);
        ui.horizontal_wrapped(|ui| {
            if nd.flags & flags::VIRTUAL == 0 {
                // inside a disk image nothing is a file on this PC; its root is the image file
                let on_pc = self.vols[vi].kind != VolKind::Image || n == t.root;
                if on_pc && widgets::button(ui, &pal, Some(Icon::External), "Show in Explorer", 0, true).clicked() {
                    self.acts.push(Act::Explorer(path.clone()));
                }
                if widgets::button(ui, &pal, Some(Icon::Copy), "Copy path", 0, true).clicked() {
                    self.acts.push(Act::Copy(path.clone()));
                }
                if let Some(lp) = t.graft_of(n).and_then(|_| t.linux_path(n)) {
                    if widgets::button(ui, &pal, Some(Icon::Copy), "Copy Linux path", 0, true).clicked() {
                        self.acts.push(Act::Copy(lp));
                    }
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
                    ui.painter().rect_filled(Rect::from_min_size(pos2(x, br.min.y), vec2(w, br.height())), CornerRadius::ZERO, age_mark(i as u8, pal.dark));
                }
                x += w;
            }
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for (i, label) in crate::treemap::AGE_LABELS.iter().enumerate() {
                    if buckets[i] == 0 {
                        continue;
                    }
                    widgets::dot_label(ui, age_mark(i as u8, pal.dark), &format!("{label} {}", fmt::size(buckets[i])), 11.5, pal.text3);
                    ui.add_space(4.0);
                }
            });
        }
    }

    fn types_tab(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let vi = self.cur;
        let Some(t) = self.tree() else { return };
        let loc = types_loc(&t, self.side_scope(vi));
        let key = (vi, self.vols[vi].gen, loc);
        top_on_change(ui, "types", (vi, path_key(&t, loc)));
        if self.types_cache.as_ref().map(|c| c.0) != Some(key) && self.types_pending != Some(key) {
            // walk the folder once the scope settles, not for every folder arrowed past
            let wait = settle(ui, "types", key, 0.15);
            if wait > 0.0 {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(wait));
            } else {
                self.types_pending = Some(key);
                let t2 = t.clone();
                let tx = self.tx.clone();
                let ctx = ui.ctx().clone();
                crate::app::spawn_work(tx, ctx, Work::Stats, move || {
                    let (kinds, exts) = type_stats(&t2, loc);
                    Some(crate::app::Msg::TypeStats(key, kinds, exts))
                });
            }
        }
        let Some((ckey, kinds, exts)) = self.types_cache.clone() else {
            ui.label(egui::RichText::new("Counting file types…").font(font(12.5)).color(pal.text3));
            return;
        };
        if ckey != key {
            ui.label(egui::RichText::new("Updating…").font(font(11.5)).color(pal.text3));
        }
        // below the root the header above the list says where
        if loc == t.root {
            ui.label(egui::RichText::new(format!("File types in {}", display_name(&t, loc))).font(font_semi(13.5)).color(pal.text));
        }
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
            let fill = kind_fill(*k, pal.dark);
            ui.painter().rect(sw, CornerRadius::same(3), fill, swatch_edge(fill, &pal), StrokeKind::Inside);
            ui.painter().text(pos2(r.min.x + 28.0, r.center().y - 1.0), Align2::LEFT_CENTER, k.label(), font(12.5), pal.text);
            let frac = *bytes as f32 / total as f32;
            let br = Rect::from_min_size(pos2(r.max.x - 190.0, r.center().y - 3.0), vec2(70.0, 6.0));
            widgets::bar(ui.painter(), br, frac, kind_mark(*k, pal.dark), pal.bar_bg);
            ui.painter().text(pos2(r.max.x - 110.0, r.center().y), Align2::LEFT_CENTER, crate::view_center::share_text(frac as f64), font(11.5), pal.text3);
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
    // the card without its distro: ticks stay when WSL items move between separate and merged cards
    ins.id.split("@wsl:").next().unwrap_or_default().hash(&mut a);
    let mut b = rustc_hash::FxHasher::default();
    it.label.hash(&mut b);
    (vi, a.finish(), it.node, b.finish())
}

/// The marking after a Ctrl-click (or, `range`, a Shift-click) on the card row of `n`:
/// the marked nodes and the anchor for the next Shift-click. `card` holds the card's
/// items in scope, the first `listed` shown. A marking stays inside one card: marks
/// elsewhere go, and the selection joins only when it is one of the card's rows.
fn mark_rows(card: &[u32], listed: usize, v: &View, n: u32, range: bool) -> (Vec<u32>, u32) {
    let rows = &card[..listed.min(card.len())];
    if range {
        let a = [v.anchor, v.selected].into_iter().flatten().find(|a| rows.contains(a)).unwrap_or(n);
        let (Some(i), Some(j)) = (rows.iter().position(|&x| x == a), rows.iter().position(|&x| x == n)) else {
            return (vec![n], n);
        };
        return (rows[i.min(j)..=i.max(j)].to_vec(), a);
    }
    let mut m: Vec<u32> = card.iter().copied().filter(|x| v.multi.contains(x)).collect();
    if m.is_empty() {
        // as the tree's Ctrl-click, the selection is the first mark
        m.extend(v.selected.filter(|s| card.contains(s)));
    }
    match m.iter().position(|&x| x == n) {
        Some(i) => {
            m.remove(i);
        }
        None => m.push(n),
    }
    (m, n)
}

/// A node by path, the same across rescans.
fn path_key(t: &Tree, n: u32) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    t.path(n).hash(&mut h);
    h.finish()
}

/// Whether item `i` is ticked: the user's choice in `sel`, else the analysis default.
fn ticked(sel: &FxHashMap<(usize, u64, u32, u64), bool>, vi: usize, ins: &Insight, i: usize) -> bool {
    sel.get(&sel_key(vi, ins, i)).copied().unwrap_or(ins.items[i].selected)
}

/// Clean mode of item `i` picked in `modes` (see `StrataApp::item_mode`).
fn mode_in(modes: &FxHashMap<(usize, u64, u32, u64), usize>, vi: usize, ins: &Insight, i: usize) -> usize {
    if ins.items[i].alts.is_empty() {
        0
    } else {
        modes.get(&sel_key(vi, ins, i)).copied().unwrap_or(0)
    }
}

/// How clean mode `m` of an item cleans and what it frees (`Item::mode` without the clones).
fn how(it: &insights::Item, m: usize) -> (&Clean, u64) {
    match m.checked_sub(1).and_then(|k| it.alts.get(k)) {
        Some(a) => (&a.clean, a.bytes),
        None => (&it.clean, it.bytes),
    }
}

/// An item's label for a cleanup plan: with the clean mode when it has others ("pnpm store · delete entire store").
fn mode_label(it: &insights::Item, m: usize) -> String {
    if it.alts.is_empty() {
        it.label.clone()
    } else {
        format!("{} · {}", it.label, it.mode_name(m))
    }
}

/// Width of the chip `StrataApp::mode_chip` draws for a mode called `name`.
fn mode_chip_w(ui: &Ui, name: &str) -> f32 {
    ui.fonts_mut(|f| f.layout_no_wrap(name.to_string(), font_semi(10.5), Color32::PLACEHOLDER)).size().x + 26.0
}

/// Every clean mode of an item with what it frees and does, `cur` marked;
/// returns the one clicked.
fn mode_menu(ui: &mut Ui, pal: &Pal, it: &insights::Item, cur: usize) -> Option<usize> {
    ui.set_width(300.0);
    let w = ui.available_width();
    let mut out = None;
    for k in 0..=it.alts.len() {
        let (clean, bytes) = how(it, k);
        let alt = k.checked_sub(1).map(|a| &it.alts[a]);
        let cmd = if *clean == Clean::Command { alt.map_or(it.cmd.as_ref(), |a| a.cmd.as_ref()) } else { None };
        let note = match (alt, clean) {
            (Some(a), _) => a.note.clone(),
            (None, Clean::Delete) => "deletes the whole folder".into(),
            (None, Clean::Contents) => "deletes everything inside, keeps the folder".into(),
            (None, Clean::OlderThan(d)) => format!("deletes what is older than {d} days"),
            _ => String::new(),
        };
        let size = match clean {
            Clean::Command if bytes > 0 => format!("up to {}", fmt::size(bytes)),
            Clean::Command => "via command".into(),
            _ => fmt::size(bytes),
        };
        let ng = (!note.is_empty()).then(|| ui.fonts_mut(|f| f.layout(note, font(11.5), pal.text3, w - 34.0)));
        let cg = cmd.map(|c| ui.fonts_mut(|f| f.layout(c.text.clone(), font_mono(11.0), pal.text3, w - 34.0)));
        let h = 30.0 + ng.as_ref().map_or(0.0, |g| g.size().y) + cg.as_ref().map_or(0.0, |g| g.size().y + 2.0);
        let (r, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r, CornerRadius::same(6), pal.hover);
        }
        let c = pos2(r.min.x + 14.0, r.min.y + 15.0);
        if k == cur {
            ui.painter().circle_filled(c, 7.0, pal.accent);
            ui.painter().circle_filled(c, 2.8, pal.accent_text);
        } else {
            ui.painter().circle_stroke(c, 6.4, Stroke::new(1.2, pal.text3));
        }
        let sg = ui.fonts_mut(|f| f.layout_no_wrap(size, font_semi(12.0), Color32::PLACEHOLDER));
        ui.painter().galley(pos2(r.max.x - 8.0 - sg.size().x, r.min.y + 15.0 - sg.size().y / 2.0), sg.clone(), pal.text2);
        widgets::text_trunc(ui, pos2(r.min.x + 28.0, r.min.y + 15.0), Align2::LEFT_CENTER, it.mode_name(k), font_semi(12.5), pal.text, w - 44.0 - sg.size().x);
        let mut y = r.min.y + 25.0;
        if let Some(g) = ng {
            y += g.size().y;
            ui.painter().galley(pos2(r.min.x + 28.0, y - g.size().y), g, pal.text3);
        }
        if let Some(g) = cg {
            ui.painter().galley(pos2(r.min.x + 28.0, y + 2.0), g, pal.text3);
        }
        if resp.clicked() {
            out = Some(k);
        }
    }
    out
}

/// What the ticked items of `cards` free in their picked clean modes, each
/// folder counted once: [on the volume, inside WSL, up to via commands].
/// Only safe and rebuildable cards count; `sc` None means every item.
fn ticked_split(
    t: &Tree,
    a: &insights::Analysis,
    cards: &[usize],
    sc: Option<&ScopeCache>,
    vi: usize,
    sel: &FxHashMap<(usize, u64, u32, u64), bool>,
    modes: &FxHashMap<(usize, u64, u32, u64), usize>,
) -> [u64; 3] {
    let mut out = [0u64; 3];
    let mut counted: rustc_hash::FxHashSet<(u32, bool)> = rustc_hash::FxHashSet::default();
    for &ii in cards {
        let ins = &a.insights[ii];
        if ins.category == Category::LargeFiles || !matches!(ins.safety, Safety::Safe | Safety::Rebuild) {
            continue;
        }
        let all: Vec<u32>;
        let idx = match sc {
            Some(sc) => &sc.items[ii],
            None => {
                all = (0..ins.items.len() as u32).collect();
                &all
            }
        };
        for &i in idx {
            let it = &ins.items[i as usize];
            let (clean, bytes) = how(it, mode_in(modes, vi, ins, i as usize));
            let cmd = *clean == Clean::Command;
            // the same folder in two cards counts once
            if *clean != Clean::None && ticked(sel, vi, ins, i as usize) && counted.insert((it.node, cmd)) {
                let linux = t.node(it.node).flags & flags::LINUX != 0;
                out[if cmd { 2 } else { linux as usize }] += bytes;
            }
        }
    }
    out
}

/// The folder the Types tab covers for scope `sel`: the same as Insights; a
/// single file's breakdown says nothing, so its folder.
fn types_loc(t: &Tree, sel: u32) -> u32 {
    if t.is_dir(sel) || t.node(sel).child_count > 0 {
        sel
    } else {
        t.parent(sel).unwrap_or(t.root)
    }
}

/// Seconds until `key` has been asked for `secs` in a row, 0 once it has; a
/// different key starts the wait again.
fn settle(ui: &Ui, what: &str, key: (usize, u64, u32), secs: f64) -> f64 {
    let id = egui::Id::unique(("settle", what));
    let now = ui.input(|i| i.time);
    let since = ui.ctx().data_mut(|d| {
        let w = d.get_temp_mut_or_insert_with(id, || (key, now));
        if w.0 != key {
            *w = (key, now);
        }
        w.1
    });
    (secs - (now - since)).max(0.0)
}

/// The growth rows about folder `path` or inside it (paths compare case-insensitively).
fn changes_in(changes: &[strata_core::history::Change], path: &str) -> Vec<strata_core::history::Change> {
    let p = path.trim_end_matches('\\').to_ascii_lowercase();
    changes
        .iter()
        .filter(|c| {
            let l = c.path.to_ascii_lowercase();
            l.strip_prefix(&p).is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
        })
        .cloned()
        .collect()
}

/// What folder `path` took in snapshot `s`, when the snapshot has it.
fn snap_alloc(s: &strata_core::history::Snapshot, path: &str) -> Option<u64> {
    let p = path.trim_end_matches('\\');
    s.dirs.iter().find(|d| d.0.trim_end_matches('\\').eq_ignore_ascii_case(p)).map(|d| d.1)
}

/// Scrolls a sidebar tab back to the top when the part of the volume it covers changes.
fn top_on_change(ui: &mut Ui, tab: &str, key: (usize, u64)) {
    let id = egui::Id::unique(("side-scope-seen", tab));
    let seen = ui.ctx().data(|d| d.get_temp::<(usize, u64)>(id));
    if seen != Some(key) {
        ui.ctx().data_mut(|d| d.insert_temp(id, key));
        if seen.is_some() {
            ui.scroll_to_cursor(Some(egui::Align::TOP));
        }
    }
}

/// Splits an analysis by the sidebar scope `key.3` (see `ScopeCache`). Items
/// count when their node is the scope, inside it, or around it: a folder
/// picked inside a `node_modules` still shows that `node_modules` (large files
/// and duplicates only inside it). A duplicate counts through any of its
/// copies outside the duplicate folders (a folder copy also around the scope),
/// sized by the copies cleaning deletes there. Sizes are in the clean modes
/// picked in `modes`.
fn scope_items(t: &Tree, a: &insights::Analysis, key: (usize, u64, u64, u32), modes: &FxHashMap<(usize, u64, u32, u64), usize>) -> ScopeCache {
    let scope = key.3;
    let all = scope == t.root;
    let mut items = Vec::with_capacity(a.insights.len());
    let mut bytes = Vec::with_capacity(a.insights.len());
    // (node, bytes, the picked mode deletes, the analysis took nested items out of the folders around them)
    let mut by_safety: [Vec<(u32, u64, bool, bool)>; 3] = Default::default();
    let mut here = Vec::with_capacity(a.insights.len());
    let copy_here = |c: &insights::DupCopy| copy_in(t, scope, c);
    // the copies cleaning deletes here: one item spans folders, so it is sized per copy
    let gone_here = |it: &insights::Item| it.copies.iter().filter(|c| !c.keep && copy_here(c)).map(|c| c.bytes).sum::<u64>();
    // copies inside a duplicate folder are that folder's item's (files are not listed twice)
    let own_here = |c: &&insights::DupCopy| !c.inside && copy_here(c);
    for ins in &a.insights {
        // a large file or duplicate holding the scope (a WSL disk around its distro) is not about it
        let around = !matches!(ins.category, Category::LargeFiles | Category::Duplicates);
        let idx: Vec<u32> = (0..ins.items.len() as u32)
            .filter(|&i| {
                let it = &ins.items[i as usize];
                if !it.copies.is_empty() {
                    return it.copies.iter().any(|c| own_here(&c));
                }
                all || t.is_ancestor(scope, it.node) || (around && t.is_ancestor(it.node, scope))
            })
            .collect();
        let picked = |i: u32| how(&ins.items[i as usize], mode_in(modes, key.0, ins, i as usize));
        let freed = |i: u32| {
            let it = &ins.items[i as usize];
            if it.copies.is_empty() {
                picked(i).1
            } else {
                gone_here(it)
            }
        };
        let large = ins.category == Category::LargeFiles;
        // all of a duplicate's items can be here without all their copies
        let per_copy = !all && ins.items.iter().any(|it| !it.copies.is_empty());
        here.push(per_copy.then(|| {
            let mut h = CopiesHere::default();
            for &i in &idx {
                let it = &ins.items[i as usize];
                for c in it.copies.iter().filter(own_here) {
                    h.copies += 1;
                    h.kept += c.keep as u32;
                }
                h.bytes.push(gone_here(it));
            }
            h
        }));
        bytes.push(if large {
            idx.iter().map(|&i| ins.items[i as usize].size).sum()
        } else if idx.len() == ins.items.len() && !per_copy {
            // the card's own figure, moved by the items cleaned another way
            idx.iter().filter(|&&i| !ins.items[i as usize].alts.is_empty()).fold(ins.bytes, |b, &i| b.saturating_sub(ins.items[i as usize].bytes) + freed(i))
        } else {
            idx.iter().map(|&i| freed(i)).sum()
        });
        let k = match ins.safety {
            Safety::Safe => 0,
            Safety::Rebuild => 1,
            Safety::Review => 2,
            Safety::Info => 3,
        };
        if k < 3 && !large {
            // duplicates are found after the analysis, so it never took them out of the folders around them
            let core = ins.category != Category::Duplicates;
            for &i in &idx {
                let it = &ins.items[i as usize];
                if it.copies.is_empty() {
                    let (c, b) = picked(i);
                    if b > 0 {
                        by_safety[k].push((it.node, b, !matches!(c, Clean::Command | Clean::None), core));
                    }
                } else {
                    // each copy deleted here, holding every byte inside it (as a command does: the
                    // analysis' items inside a folder copy are not counted again)
                    by_safety[k].extend(it.copies.iter().filter(|c| !c.keep && c.bytes > 0 && copy_here(c)).map(|c| (c.node, c.bytes, false, false)));
                }
            }
        }
        items.push(idx);
    }
    // the same folder can sit in two cards (a model repo and its duplicate): count it once. An item
    // inside another one counts on its own unless the nearest one around holds its bytes: cleaned by
    // a command, that takes the whole folder; a deleting one had the analysis' items taken out
    let dedup = |v: &Vec<(u32, u64, bool, bool)>| -> u64 {
        let deletes: FxHashMap<u32, bool> = v.iter().map(|x| (x.0, x.2)).collect();
        let mut seen = rustc_hash::FxHashSet::default();
        v.iter().filter(|x| seen.insert(x.0) && t.ancestors(x.0).find_map(|n| deletes.get(&n)).is_none_or(|&d| d && x.3)).map(|x| x.1).sum()
    };
    let totals = [dedup(&by_safety[0]), dedup(&by_safety[1]), dedup(&by_safety[2])];
    ScopeCache { key, items, bytes, totals, here }
}

/// The WSL distro an item is in, for its tag; a duplicate's when all its
/// copies are in it (with copies on both sides its places say where).
fn item_distro(t: &Tree, it: &insights::Item) -> Option<String> {
    let in_it = |n: u32, d: &str| (n as usize) < t.nodes.len() && t.graft_of(n).is_some_and(|g| g.distro == d);
    t.graft_of(it.node).filter(|g| it.copies.iter().all(|c| in_it(c.node, &g.distro))).map(|g| g.distro.clone())
}

/// What "Clean selected" frees for the ticked items among `idx` (a card's
/// items in scope): by deleting, up to by commands, how many commands, and
/// whether any is ticked. A duplicate in a folder frees the copies its plan
/// ticks there (`here`), as its row says.
fn selected_frees(ins: &Insight, idx: &[u32], here: Option<&CopiesHere>, ticked: impl Fn(usize) -> bool, mode: impl Fn(usize) -> usize) -> (u64, u64, usize, bool) {
    let mut out = (0, 0, 0, false);
    // items that share a command run it once (cleanup::execute), so it counts once
    let mut cmds: Vec<insights::Cmd> = Vec::new();
    for (pos, i) in idx.iter().map(|&i| i as usize).enumerate() {
        let (clean, bytes) = how(&ins.items[i], mode(i));
        if *clean == Clean::None || !ticked(i) {
            continue;
        }
        out.3 = true;
        let bytes = match here {
            Some(h) if h.bytes[pos] == 0 => continue,
            Some(h) => h.bytes[pos],
            None => bytes,
        };
        if *clean == Clean::Command {
            out.1 += bytes;
            if let Some(c) = ins.items[i].mode(mode(i)).1.or_else(|| ins.cmd.clone()) {
                if !cmds.iter().any(|x| x.text == c.text && x.shell == c.shell) {
                    cmds.push(c);
                }
            }
        } else {
            out.0 += bytes;
        }
    }
    out.2 = cmds.len();
    out
}

/// The rows the user ticked in a card, which row `i`'s menu offers to exclude
/// together: how many, and how many of them are among the rows not shown.
/// None when row `i` is not one of them, or while a row the analysis ticks
/// by default is ticked (a click would take the card's defaults along).
fn user_ticks(ins: &Insight, rows: &[usize], not_shown: &[u32], i: usize, ticked: impl Fn(usize) -> bool) -> Option<(usize, usize)> {
    let default = |j: usize| ins.items[j].selected;
    if default(i) || !ticked(i) || rows.iter().any(|&j| default(j) && ticked(j)) {
        return None;
    }
    let hidden = not_shown.iter().map(|&j| j as usize).filter(|&j| ins.items[j].clean != Clean::None && ticked(j)).count();
    Some((rows.iter().filter(|&&j| ticked(j)).count(), hidden))
}

/// Whether a duplicate's copy is in the sidebar scope: the whole volume, the
/// scope or inside it, or (a folder copy) around it.
fn copy_in(t: &Tree, scope: u32, c: &insights::DupCopy) -> bool {
    scope == t.root || t.is_ancestor(scope, c.node) || t.is_ancestor(c.node, scope)
}

/// A duplicates card's line in a folder scope: "3 copies here, 1 kept",
/// "2 copies here", "1 copy here, kept".
fn copies_here(n: u32, kept: u32) -> String {
    let head = fmt::count_of(n as u64, "copy here", "copies here");
    match kept {
        0 => head,
        k if k == n && n == 1 => format!("{head}, kept"),
        k if k == n => format!("{head}, all kept"),
        k => format!("{head}, {k} kept"),
    }
}

/// A duplicate's count, its note up to the places: "3 copies", "2 likely copies".
fn dup_head(it: &insights::Item) -> &str {
    it.note.split_once(" · ").map_or(it.note.as_str(), |(h, _)| h)
}

/// The drive of a Windows path ("C:"), None for a share or a Linux path.
fn drive_of(path: &str) -> Option<String> {
    let b = path.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':').then(|| path[..2].to_ascii_uppercase())
}

/// Marks an insight item inside a WSL distro, right-aligned at `right` on the
/// label line: penguin and distro name, or just "WSL" when the label needs the
/// room (or names the distro already). Returns the width taken from the label.
fn wsl_tag(ui: &Ui, pal: &Pal, right: egui::Pos2, distro: &str, label: &str, room: f32) -> f32 {
    let text = if room - wsl_tag_w(ui, distro) >= 120.0 && !label.contains(distro) { distro } else { "WSL" };
    paint_wsl_tag(ui, pal, right, text, f32::INFINITY)
}

/// The pill of `wsl_tag` reading `text` (cut at `max_w`), its right edge at
/// `right.x` and top at `right.y`. Returns the width it takes, gap included.
fn paint_wsl_tag(ui: &Ui, pal: &Pal, right: egui::Pos2, text: &str, max_w: f32) -> f32 {
    let g = widgets::galley_trunc(ui, text, font_semi(10.5), Color32::PLACEHOLDER, max_w);
    // without text just the penguin, centered
    let w = if text.is_empty() { 24.0 } else { g.size().x + 26.0 };
    let r = Rect::from_min_size(pos2(right.x - w, right.y), vec2(w, 17.0));
    ui.painter().rect_filled(r, CornerRadius::same(9), with_alpha(pal.text, 0.08));
    let ix = if text.is_empty() { r.center().x - 7.0 } else { r.min.x + 5.0 };
    icons::paint(ui.painter(), Rect::from_min_size(pos2(ix, r.center().y - 7.0), vec2(14.0, 14.0)), Icon::Penguin, pal.text2);
    ui.painter().galley(pos2(r.min.x + 20.0, r.center().y - g.size().y / 2.0), g, pal.text2);
    r.width() + 6.0
}

/// Where a command runs, for its button: "PowerShell", "WSL Ubuntu" or "WSL".
fn shell_side(shell: &str) -> Option<String> {
    match shell {
        "powershell" => Some("PowerShell".into()),
        "wsl" | "wsl:" => Some("WSL".into()),
        _ => shell.strip_prefix("wsl:").map(|d| format!("WSL {d}")),
    }
}

/// Width of a `wsl_tag` that reads `text`.
fn wsl_tag_w(ui: &Ui, text: &str) -> f32 {
    ui.fonts_mut(|fo| fo.layout_no_wrap(text.to_string(), font_semi(10.5), Color32::PLACEHOLDER)).size().x + 26.0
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
pub(crate) fn counts_as_file(nd: &strata_core::tree::Node) -> bool {
    if nd.flags & flags::SLACK != 0 {
        return true;
    }
    !(nd.is_dir() || nd.flags & (flags::LINK_DUP | flags::VIRTUAL | flags::CONTAINER) != 0)
}

fn age_profile(t: &Tree, n: u32, now: u32) -> [u64; 7] {
    let mut b = [0u64; 7];
    t.for_each_in(n, |id, nd| {
        if !counts_as_file(nd) {
            return;
        }
        // unused space inside a virtual disk is as old as the disk file
        let mtime = if nd.flags & flags::SLACK != 0 { t.parent(id).map(|p| t.node(p).mtime).unwrap_or(nd.mtime) } else { nd.mtime };
        b[strata_core::tree::age_bucket(mtime, now) as usize] += nd.alloc;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_shows_no_part_below_the_size_threshold() {
        use strata_core::dupes;
        // the demo's own 64 MB: a folder picked in the tree shows its share of the cards,
        // made of items that each reach it (Downloads held a 30.7 MB installer)
        let (t, env) = strata_core::demo::build(42);
        let mut a = insights::analyze(&t, &env);
        let idx =
            dupes::index(&t, &dupes::by_name_and_size(&t, &dupes::size_groups(&t, 32 << 20, 6000)), &dupes::folders_by_name(&t, &dupes::folder_groups(&t, 32 << 20, 100_000)));
        dupes::add_cards(&t, &idx, &env, &mut a);
        let mut kept_here = 0;
        for p in ["Users\\sam\\Downloads", "Users\\sam\\AppData\\Local", "Users\\sam\\code", "Users\\sam\\Documents", "Users\\sam\\OneDrive"] {
            let n = t.resolve(p).unwrap();
            let sc = scope_items(&t, &a, (0, 1, 1, n), &FxHashMap::default());
            for (ii, ins) in a.insights.iter().enumerate().filter(|(_, i)| i.safety != Safety::Info) {
                for &i in &sc.items[ii] {
                    let it = &ins.items[i as usize];
                    assert!(it.big_enough(env.min_bytes), "{p}: {} / {} {}", ins.id, it.label, fmt::size(it.shown_bytes()));
                }
                if ins.category != Category::Duplicates {
                    assert!(sc.items[ii].is_empty() || sc.bytes[ii] >= env.min_bytes, "{p}: {}", ins.id);
                    continue;
                }
                // a duplicate is here through a copy here, its set reaching the threshold: what
                // cleaning deletes here can be less, down to nothing where the copy kept is (its
                // line says so, and Clean selected lists the set to pick another)
                let Some(h) = &sc.here[ii] else { panic!("{p}: {} counts no copies", ins.id) };
                assert_eq!(h.bytes.iter().sum::<u64>(), sc.bytes[ii], "{p}: {}", ins.id);
                kept_here += h.bytes.iter().filter(|&&b| b == 0).count();
            }
        }
        // the ISO kept in Documents, the synced recording in OneDrive
        assert_eq!(kept_here, 2);
    }

    #[test]
    fn scope_keeps_items_on_inside_and_around_it() {
        let (t, env) = strata_core::demo::build(42);
        let a = insights::analyze(&t, &env);
        let all = scope_items(&t, &a, (0, 1, 1, t.root), &FxHashMap::default());
        // the whole volume: every item, cards sized as the analysis says
        for (ii, ins) in a.insights.iter().enumerate() {
            assert_eq!(all.items[ii].len(), ins.items.len());
            if ins.category != Category::LargeFiles {
                assert_eq!(all.bytes[ii], ins.bytes, "{}", ins.id);
            }
        }
        let total: usize = a.insights.iter().map(|i| i.items.len()).sum();
        let proj = t.resolve("Users\\sam\\code\\trace2sdk").unwrap();
        let sc = scope_items(&t, &a, (0, 1, 1, proj), &FxHashMap::default());
        let mut n = 0;
        for (ii, ins) in a.insights.iter().enumerate() {
            for (i, it) in ins.items.iter().enumerate() {
                let want = t.is_ancestor(proj, it.node) || t.is_ancestor(it.node, proj);
                assert_eq!(sc.has(ii, i), want, "{} {}", ins.id, it.label);
                n += want as usize;
            }
            let b: u64 = sc.items[ii].iter().map(|&i| ins.items[i as usize].bytes).sum();
            if ins.category != Category::LargeFiles && sc.items[ii].len() < ins.items.len() {
                assert_eq!(sc.bytes[ii], b);
            }
        }
        assert!(n > 0 && n < total, "{n} of {total}");
        for k in 0..3 {
            assert!(sc.totals[k] <= all.totals[k]);
        }
        // a folder picked inside an item still shows that item
        let target = t.resolve("Users\\sam\\code\\trace2sdk\\target").unwrap();
        let inner = t.children(target)[0];
        let sc = scope_items(&t, &a, (0, 1, 1, inner), &FxHashMap::default());
        assert!(a.insights.iter().enumerate().any(|(ii, ins)| ins.items.iter().enumerate().any(|(i, it)| it.node == target && sc.has(ii, i))));
        // inside a distro the WSL disk around it is no large file "here"; folders around still are
        let uv = t.resolve_from(t.grafts[0].fs_root, &["home", "sam", ".cache", "uv"]).unwrap();
        let deep = t.children(uv)[0];
        let sc = scope_items(&t, &a, (0, 1, 1, deep), &FxHashMap::default());
        let vhdx = t.grafts[0].container;
        let large = a.insights.iter().position(|i| i.category == Category::LargeFiles && i.items.iter().any(|it| it.node == vhdx)).unwrap();
        assert!(sc.items[large].is_empty());
        assert!(a.insights.iter().enumerate().any(|(ii, ins)| ins.items.iter().enumerate().any(|(i, it)| it.node == uv && sc.has(ii, i))));
    }

    #[test]
    fn duplicates_are_here_through_any_copy_sized_by_the_copies_going() {
        use strata_core::dupes;
        let (t, env) = strata_core::demo::build(42);
        let mut a = insights::analyze(&t, &env);
        let idx =
            dupes::index(&t, &dupes::by_name_and_size(&t, &dupes::size_groups(&t, 32 << 20, 6000)), &dupes::folders_by_name(&t, &dupes::folder_groups(&t, 32 << 20, 100_000)));
        a.insights.extend(dupes::cards(&t, &idx, &env));
        let n = |p: &str| t.resolve(p).unwrap_or_else(|| panic!("{p}"));
        let find = |id: &str, label: &str| {
            let ii = a.insights.iter().position(|i| i.id == id).unwrap();
            (ii, a.insights[ii].items.iter().position(|it| it.label == label).unwrap())
        };
        let (fi, iso) = find("duplicates", "ubuntu-24.04.2-desktop-amd64.iso");
        let (_, wav) = find("duplicates", "interview-01.wav");
        let (di, thesis) = find("duplicate-folders", "Thesis 2023");
        let copy = |ii: usize, i: usize, p: &str| a.insights[ii].items[i].copies.iter().find(|c| c.node == n(p)).unwrap().bytes;
        let sc = |p: &str| scope_items(&t, &a, (0, 1, 1, n(p)), &FxHashMap::default());
        // the whole volume: the cards as found
        let all = scope_items(&t, &a, (0, 1, 1, t.root), &FxHashMap::default());
        assert_eq!((all.bytes[fi], all.bytes[di]), (a.insights[fi].bytes, a.insights[di].bytes));
        // Documents holds the ISO kept: here, freeing nothing; the recording only inside both thesis
        // copies, which are the folder item's (files are not listed twice); the thesis copy deleted is here too
        let docs = sc("C:\\Users\\sam\\Documents");
        assert!(docs.has(fi, iso) && !docs.has(fi, wav) && docs.has(di, thesis));
        assert_eq!(docs.bytes[fi], 0);
        assert_eq!(docs.bytes[di], copy(di, thesis, "C:\\Users\\sam\\Documents\\Backup\\Thesis 2023"));
        // Downloads: the copies deleted there only, not the one in WSL
        let dl = sc("C:\\Users\\sam\\Downloads");
        assert!(dl.has(fi, iso) && dl.has(fi, wav) && !dl.has(di, thesis));
        let gone = copy(fi, iso, "C:\\Users\\sam\\Downloads\\ubuntu-24.04.2-desktop-amd64.iso") + copy(fi, wav, "C:\\Users\\sam\\Downloads\\interview-01.wav");
        assert!(gone < a.insights[fi].items[iso].bytes + a.insights[fi].items[wav].bytes);
        assert_eq!(dl.bytes[fi], gone);
        // a copy in WSL counts where it is
        let wsl = sc("\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam\\isos");
        assert!(wsl.has(fi, iso) && !wsl.has(fi, wav));
        assert_eq!(wsl.bytes[fi], copy(fi, iso, "\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam\\isos\\ubuntu-24.04.2-desktop-amd64.iso"));
        // inside a folder copy the folder is around the scope; a file copy never is
        let fig = sc("C:\\Users\\sam\\Documents\\Backup\\Thesis 2023\\figures");
        assert!(fig.has(di, thesis) && !fig.has(fi, iso));
        assert!(!sc("C:\\Program Files").has(fi, iso));
        // the review total holds each copy once
        assert!(dl.totals[2] >= gone && dl.totals[2] <= all.totals[2]);
        // the cards say what is here: their rows add up to their size, and a line counts the copies
        let rows = |c: &ScopeCache, ii: usize| c.here[ii].as_ref().map(|h| (h.bytes.iter().sum::<u64>(), h.copies, h.kept));
        assert!(all.here.iter().all(|h| h.is_none()), "the whole volume shows the cards as found");
        assert_eq!(rows(&docs, fi), Some((0, 1, 1)));
        assert_eq!(rows(&docs, di), Some((docs.bytes[di], 2, 1)));
        assert_eq!(rows(&dl, fi), Some((gone, 2, 0)));
        assert!(docs.here.iter().zip(&a.insights).all(|(h, i)| h.is_some() == (i.category == Category::Duplicates)));
        assert_eq!(
            (copies_here(3, 3), copies_here(2, 1), copies_here(2, 0), copies_here(1, 1)),
            ("3 copies here, all kept".into(), "2 copies here, 1 kept".into(), "2 copies here".into(), "1 copy here, kept".into())
        );
    }

    #[test]
    fn duplicates_all_inside_one_distro_are_tagged_with_it() {
        let (_, t, a) = demo_app_dupes();
        let (fi, iso) = item_at(&a, "duplicates", "ubuntu-24.04.2-desktop-amd64.iso");
        let mut it = a.insights[fi].items[iso].clone();
        // copies on both sides: no tag, whichever copy the item stands for
        assert_eq!(item_distro(&t, &it), None);
        let wsl: Vec<insights::DupCopy> = it.copies.iter().filter(|c| t.graft_of(c.node).is_some()).cloned().collect();
        it.node = wsl[0].node;
        assert_eq!(item_distro(&t, &it), None);
        // every copy in Ubuntu-24.04 (the WSL ISO and another folder there)
        let other = t.resolve("\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam").unwrap();
        it.copies = vec![wsl[0].clone(), insights::DupCopy { node: other, ..wsl[0].clone() }];
        assert_eq!(item_distro(&t, &it).as_deref(), Some("Ubuntu-24.04"));
        // any other item by its node
        it.copies.clear();
        assert_eq!(item_distro(&t, &it).as_deref(), Some("Ubuntu-24.04"));
        it.node = t.resolve("C:\\Users\\sam").unwrap();
        assert_eq!(item_distro(&t, &it), None);
    }

    #[test]
    fn picked_clean_modes_move_sizes_and_totals() {
        let (t, env) = strata_core::demo::build(42);
        let mut a = insights::analyze(&t, &env);
        let sel = FxHashMap::default();
        let mut modes = FxHashMap::default();
        let all: Vec<usize> = (0..a.insights.len()).collect();
        let find = |a: &insights::Analysis, label: &str, linux: bool| -> (usize, usize) {
            a.insights
                .iter()
                .enumerate()
                .find_map(|(ii, ins)| ins.items.iter().position(|it| it.label == label && (t.node(it.node).flags & flags::LINUX != 0) == linux).map(|i| (ii, i)))
                .unwrap()
        };
        let before = ticked_split(&t, &a, &all, None, 0, &sel, &modes);
        // the Windows pnpm store prunes by default (a command); deleting it instead counts as ready
        let (ii, i) = find(&a, "pnpm store", false);
        let it = a.insights[ii].items[i].clone();
        assert!(it.selected && it.clean == Clean::Command && it.alts[0].clean == Clean::Delete);
        assert_eq!(mode_label(&it, 1), "pnpm store · delete entire store");
        modes.insert(sel_key(0, &a.insights[ii], i), 1);
        let after = ticked_split(&t, &a, &all, None, 0, &sel, &modes);
        assert_eq!(after, [before[0] + it.alts[0].bytes, before[1], before[2] - it.bytes]);
        // uv inside WSL deletes by default; pruning moves it to the commands
        let (uj, u) = find(&a, "uv cache", true);
        let uv = a.insights[uj].items[u].clone();
        assert_eq!(uv.alts[0].clean, Clean::Command);
        modes.insert(sel_key(0, &a.insights[uj], u), 1);
        let after2 = ticked_split(&t, &a, &all, None, 0, &sel, &modes);
        assert_eq!(after2, [after[0], after[1] - uv.bytes, after[2] + uv.alts[0].bytes]);
        // only ticked items count, in their picked mode
        let mut sel = FxHashMap::default();
        sel.insert(sel_key(0, &a.insights[ii], i), false);
        assert_eq!(ticked_split(&t, &a, &all, None, 0, &sel, &modes)[0], before[0]);
        // card sizes and safety totals follow the mode (an alternative made smaller to tell them apart)
        a.insights[ii].items[i].alts[0].bytes = it.bytes / 4;
        let none = FxHashMap::default();
        let modes = FxHashMap::from_iter([(sel_key(0, &a.insights[ii], i), 1)]);
        let own = scope_items(&t, &a, (0, 1, 1, t.root), &none);
        let picked = scope_items(&t, &a, (0, 1, 1, t.root), &modes);
        let less = it.bytes - it.bytes / 4;
        assert_eq!(picked.bytes[ii], own.bytes[ii] - less);
        let k = if a.insights[ii].safety == Safety::Safe { 0 } else { 1 };
        assert_eq!(picked.totals[k], own.totals[k] - less);
        // and below the root a card is what its items there free
        let sc = scope_items(&t, &a, (0, 1, 1, it.node), &modes);
        assert_eq!(sc.bytes[ii], it.bytes / 4);
    }

    #[test]
    fn growth_rows_inside_a_folder() {
        let ch = |p: &str| strata_core::history::Change { path: p.into(), node: None, before: 0, after: 1, own: 1, label: None };
        let rows = [ch("C:\\Users\\sam\\Downloads"), ch("C:\\Users\\sam\\code\\x\\target"), ch("C:\\Users\\samuel"), ch("\\\\wsl.localhost\\Ubuntu\\home\\sam\\.cache")];
        let paths = |p: &str| changes_in(&rows, p).into_iter().map(|c| c.path).collect::<Vec<_>>();
        assert_eq!(paths("c:\\users\\SAM"), ["C:\\Users\\sam\\Downloads", "C:\\Users\\sam\\code\\x\\target"]);
        assert_eq!(paths("C:\\Users\\sam\\Downloads"), ["C:\\Users\\sam\\Downloads"]);
        assert!(paths("C:\\Users\\sam\\Down").is_empty());
        assert_eq!(paths("C:\\").len(), 3);
        assert_eq!(paths("\\\\wsl.localhost\\Ubuntu\\home"), ["\\\\wsl.localhost\\Ubuntu\\home\\sam\\.cache"]);
        // a folder's own change is in the snapshot when it was big enough then
        let snap = strata_core::history::Snapshot { dirs: vec![("C:\\Users\\sam".into(), 5, 1), ("C:\\".into(), 9, 2)], ..Default::default() };
        assert_eq!(snap_alloc(&snap, "c:\\users\\SAM"), Some(5));
        assert_eq!(snap_alloc(&snap, "C:\\Users\\sam\\code"), None);
    }

    #[test]
    fn commands_say_where_they_run() {
        assert_eq!(shell_side("powershell").as_deref(), Some("PowerShell"));
        assert_eq!(shell_side("wsl:Ubuntu-24.04").as_deref(), Some("WSL Ubuntu-24.04"));
        assert_eq!(shell_side("wsl").as_deref(), Some("WSL"));
        assert_eq!(shell_side("url"), None);
    }

    /// The demo app with its analysis in place (the app runs it on a worker).
    fn demo_app() -> (StrataApp, Arc<Tree>, Arc<insights::Analysis>) {
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        let mut app = StrataApp::new(&cc, crate::app::Opts { demo: true, no_autoscan: true, ..Default::default() });
        let t = app.vols[0].tree.clone().unwrap();
        let a = Arc::new(insights::analyze(&t, &app.vols[0].env));
        app.vols[0].analysis = Some(a.clone());
        (app, t, a)
    }

    /// `demo_app` with the duplicate cards (the app adds them once its dupes worker is done).
    fn demo_app_dupes() -> (StrataApp, Arc<Tree>, Arc<insights::Analysis>) {
        use strata_core::dupes;
        let (mut app, t, a) = demo_app();
        let idx =
            dupes::index(&t, &dupes::by_name_and_size(&t, &dupes::size_groups(&t, 32 << 20, 6000)), &dupes::folders_by_name(&t, &dupes::folder_groups(&t, 32 << 20, 100_000)));
        let mut a = (*a).clone();
        dupes::add_cards(&t, &idx, &app.vols[0].env, &mut a);
        let a = Arc::new(a);
        app.vols[0].analysis = Some(a.clone());
        app.vols[0].dupes = Some(Arc::new(idx));
        (app, t, a)
    }

    /// Card and item index of the item labelled `label` in card `id`.
    fn item_at(a: &insights::Analysis, id: &str, label: &str) -> (usize, usize) {
        let ii = a.insights.iter().position(|i| i.id == id).unwrap_or_else(|| panic!("{id}"));
        (ii, a.insights[ii].items.iter().position(|it| it.label == label).unwrap_or_else(|| panic!("{label}")))
    }

    #[test]
    fn duplicate_plans_list_every_copy_and_keep_one() {
        let (mut app, t, a) = demo_app_dupes();
        let sc = scope_items(&t, &a, (0, 1, 1, t.root), &FxHashMap::default());
        let (fi, iso) = item_at(&a, "duplicates", "ubuntu-24.04.2-desktop-amd64.iso");
        let ins = &a.insights[fi];
        let it = &ins.items[iso];
        assert!(app.card_plan(0, &t, &a, fi, &sc).is_err(), "nothing is ticked by default");
        app.item_sel.insert(sel_key(0, ins, iso), true);
        let mut plan = app.card_plan(0, &t, &a, fi, &sc).unwrap();
        // every copy in the item's order, the one kept first and unticked
        assert_eq!(plan.entries.iter().map(|e| e.node).collect::<Vec<_>>(), it.copies.iter().map(|c| c.node).collect::<Vec<_>>());
        assert_eq!(plan.entries.iter().map(|e| e.on).collect::<Vec<_>>(), [false, true, true]);
        let dups: Vec<&DupRef> = plan.entries.iter().map(|e| e.dup.as_ref().unwrap()).collect();
        assert_eq!(dups.iter().map(|d| (d.set, d.copy, d.keep)).collect::<Vec<_>>(), [(0, 0, true), (0, 1, false), (0, 2, false)]);
        assert!(dups.iter().all(|d| d.name == it.label && d.head == "3 likely copies" && d.stays.is_empty()));
        // where each one is: a short path, its date and side; found anywhere, so judged as a delete by hand
        assert_eq!(plan.entries[0].label, "~\\Documents\\ISOs\\ubuntu-24.04.2-desktop-amd64.iso");
        assert!(dups[0].detail.starts_with("modified ") && dups[0].detail.ends_with(" · C:"), "{}", dups[0].detail);
        assert!(plan.entries[1].linux.is_some() && dups[1].detail.ends_with(" · WSL Ubuntu-24.04"), "{}", dups[1].detail);
        assert!(plan.entries.iter().all(|e| e.mode == Clean::Delete && e.danger.is_none() && e.group == ins.title));
        // what the ticked copies free is what the card says
        assert_eq!(plan.entries.iter().filter(|e| e.on).map(|e| e.bytes).sum::<u64>(), it.bytes);
        assert!(!plan.permanent || app.settings.permanent_default, "duplicates go to the Recycle Bin by default");
        // deleting 1 or 2 of 3 is fine; all 3 is not
        assert!(every_copy_goes(&plan.entries).is_empty());
        plan.entries[1].on = false;
        assert!(every_copy_goes(&plan.entries).is_empty());
        for e in plan.entries.iter_mut() {
            e.on = true;
        }
        assert_eq!(every_copy_goes(&plan.entries), [(0, it.label.clone())]);
        // and such a plan never runs
        app.open_plan(plan);
        app.execute_plan();
        assert!(app.plan.as_ref().is_some_and(|p| !p.running && p.progress.is_none()));
    }

    #[test]
    fn items_that_share_a_command_count_it_once() {
        let (app, _, a) = demo_app();
        // both old snaps are removed by one command, which the cleanup runs once
        let fi = a.insights.iter().position(|c| c.id == "snap-old@wsl:Ubuntu-24.04").unwrap();
        let ins = &a.insights[fi];
        let idx: Vec<u32> = (0..ins.items.len() as u32).collect();
        assert_eq!(ins.items.len(), 2);
        let (_, _, cmd_n, any) = selected_frees(ins, &idx, None, |i| app.item_selected(0, ins, i), |_| 0);
        assert_eq!((cmd_n, any), (1, true));
    }

    #[test]
    fn in_a_folder_a_duplicate_plan_ticks_the_copies_there() {
        let (mut app, t, a) = demo_app_dupes();
        let n = |p: &str| t.resolve(p).unwrap_or_else(|| panic!("{p}"));
        let (fi, iso) = item_at(&a, "duplicates", "ubuntu-24.04.2-desktop-amd64.iso");
        let ins = &a.insights[fi];
        app.item_sel.insert(sel_key(0, ins, iso), true);
        let dl = n("C:\\Users\\sam\\Downloads\\ubuntu-24.04.2-desktop-amd64.iso");
        let dl_bytes = ins.items[iso].copies.iter().find(|c| c.node == dl).unwrap().bytes;
        let sc = |s: u32| scope_items(&t, &a, (0, 1, 1, s), &FxHashMap::default());
        let frees = |sc: &ScopeCache| selected_frees(ins, &sc.items[fi], sc.here[fi].as_ref(), |i| app.item_selected(0, ins, i), |_| 0);
        let on = |sc: &ScopeCache| app.card_plan(0, &t, &a, fi, sc).unwrap().entries.iter().filter(|e| e.on).map(|e| (e.node, e.bytes)).collect::<Vec<_>>();
        // Downloads: the copy there is ticked, the others are listed to pick; the button says the same
        let d = sc(n("C:\\Users\\sam\\Downloads"));
        assert_eq!(app.card_plan(0, &t, &a, fi, &d).unwrap().entries.len(), 3);
        assert_eq!(on(&d), [(dl, dl_bytes)]);
        assert_eq!(frees(&d), (dl_bytes, 0, 0, true));
        // Documents holds only the copy kept: nothing goes there
        let docs = sc(n("C:\\Users\\sam\\Documents"));
        assert_eq!((on(&docs), frees(&docs)), (vec![], (0, 0, 0, true)));
        // the whole volume: every copy but the one kept, as the card says
        let all = sc(t.root);
        assert_eq!(on(&all).len(), 2);
        assert_eq!(frees(&all), (ins.items[iso].bytes, 0, 0, true));
    }

    #[test]
    fn a_copy_two_sets_share_is_shown_in_the_second_without_a_tick() {
        let (mut app, t, a) = demo_app_dupes();
        let (fi, iso) = item_at(&a, "duplicates", "ubuntu-24.04.2-desktop-amd64.iso");
        // the copy kept and the one in WSL, then all three (as a repo partly in a third hub)
        let mut b = (*a).clone();
        let whole = b.insights[fi].items[iso].clone();
        let wsl = whole.copies.iter().position(|c| t.graft_of(c.node).is_some()).unwrap();
        let mut part = whole.clone();
        (part.copies, part.node, part.label) = (vec![whole.copies[0].clone(), whole.copies[wsl].clone()], whole.copies[wsl].node, "part".into());
        b.insights[fi].items = vec![part, whole];
        let b = Arc::new(b);
        for i in 0..2 {
            app.item_sel.insert(sel_key(0, &b.insights[fi], i), true);
        }
        let sc = scope_items(&t, &b, (0, 1, 1, t.root), &FxHashMap::default());
        let mut plan = app.card_plan(0, &t, &b, fi, &sc).unwrap();
        // the second set ticks its own copy and shows the two the first one lists
        let second: Vec<&CleanEntry> = plan.entries.iter().filter(|e| e.dup.as_ref().is_some_and(|d| d.set == 1)).collect();
        assert_eq!(second.len(), 1);
        let stays = &second[0].dup.as_ref().unwrap().stays;
        assert!(stays.len() == 2 && stays.iter().all(|s| s.listed && s.why == "listed above" && !s.path.is_empty()), "{stays:?}");
        // the copy the first one keeps is left for both
        assert!(every_copy_goes(&plan.entries).is_empty());
        plan.entries.iter_mut().for_each(|e| e.on = true);
        assert_eq!(every_copy_goes(&plan.entries).len(), 2);
    }

    #[test]
    fn only_rows_the_user_ticked_are_excluded_together() {
        let (_, _, a) = demo_app_dupes();
        // a card the analysis ticks: its own ticks are no choice
        let temp = a.insights.iter().find(|i| i.id == "temp").unwrap();
        assert!(temp.items.len() >= 2 && temp.items.iter().all(|it| it.selected));
        let rows: Vec<usize> = (0..temp.items.len()).collect();
        assert_eq!(user_ticks(temp, &rows, &[], 0, |j| temp.items[j].selected), None);
        // a card the user ticked: every row ticked, those not shown counted
        let (fi, _) = item_at(&a, "duplicates", "interview-01.wav");
        let mut dup = a.insights[fi].clone();
        assert!(dup.items.len() == 2 && dup.items.iter().all(|it| !it.selected));
        assert_eq!(user_ticks(&dup, &[0, 1], &[], 0, |_| true), Some((2, 0)));
        assert_eq!(user_ticks(&dup, &[0, 1], &[1], 0, |_| true), Some((2, 1)));
        assert_eq!(user_ticks(&dup, &[0, 1], &[], 0, |j| j == 1), None, "not on a row left unticked");
        // nor while a default tick is among them
        dup.items[1].selected = true;
        assert_eq!(user_ticks(&dup, &[0, 1], &[], 0, |_| true), None);
    }

    #[test]
    fn duplicate_folders_go_whole_and_copies_inside_them_stay() {
        let (mut app, t, a) = demo_app_dupes();
        let sc = scope_items(&t, &a, (0, 1, 1, t.root), &FxHashMap::default());
        let n = |p: &str| t.resolve(p).unwrap_or_else(|| panic!("{p}"));
        // the recording: the copy in Downloads to tick, the synced one in OneDrive kept (it says what
        // deleting it does), the two inside the thesis copies shown without a tick
        let (fi, wav) = item_at(&a, "duplicates", "interview-01.wav");
        let ins = &a.insights[fi];
        let es = app.dup_entries(0, &t, ins, wav, 4, |c| !c.keep).unwrap();
        let (synced, dl) = (n("C:\\Users\\sam\\OneDrive\\Recordings\\interview-01.wav"), n("C:\\Users\\sam\\Downloads\\interview-01.wav"));
        assert_eq!(es.iter().map(|e| (e.node, e.on)).collect::<Vec<_>>(), [(synced, false), (dl, true)]);
        let d = es[0].dup.as_ref().unwrap();
        assert!(d.keep && d.set == 4 && d.detail.ends_with(" · C: · synced: deleting it deletes it in the cloud too"), "{}", d.detail);
        assert!(es[1].dup.as_ref().is_some_and(|d| !d.keep && !d.detail.contains("synced")));
        let rec = "\\interviews\\interview-01.wav";
        assert_eq!(
            d.stays.iter().map(|s| (s.label.as_str(), s.why)).collect::<Vec<_>>(),
            [
                (format!("~\\Documents\\Thesis 2023{rec}").as_str(), "inside a duplicate folder"),
                (format!("~\\Documents\\Backup\\Thesis 2023{rec}").as_str(), "inside a duplicate folder")
            ]
        );
        assert!(d.stays.iter().all(|s| s.detail.starts_with("modified ") && s.detail.ends_with(" · C:") && s.bytes == 182 << 20));
        assert!(every_copy_goes(&es).is_empty(), "a copy inside a duplicate folder is left");
        let mut all = es.clone();
        all.iter_mut().for_each(|e| e.on = true);
        assert!(every_copy_goes(&all).is_empty(), "also with the synced copy ticked");
        // unless the plan also deletes a folder around both
        let mut docs = es[1].clone();
        (docs.node, docs.dup) = (n("C:\\Users\\sam\\Documents"), None);
        let mut with_docs = all;
        with_docs.push(docs.clone());
        assert_eq!(every_copy_goes(&with_docs), [(4, "interview-01.wav".to_string())]);
        // and goes around one of them, unticked
        let mut keeper = docs;
        keeper.node = n("C:\\Users\\sam\\Documents\\Thesis 2023");
        keeper.on = false;
        with_docs.push(keeper);
        assert!(every_copy_goes(&with_docs).is_empty());
        // a copy that cannot be deleted by hand is shown with why, and is left too
        let mut b = (*a).clone();
        let copies = &mut b.insights[fi].items[wav].copies;
        copies[0].node = t.grafts[0].container;
        copies.iter_mut().for_each(|c| c.inside = false);
        let mut es = app.dup_entries(0, &t, &b.insights[fi], wav, 0, |c| !c.keep).unwrap();
        assert_eq!(es.len(), 3);
        es.iter_mut().for_each(|e| e.on = true);
        let stays = &es[0].dup.as_ref().unwrap().stays;
        assert!(stays.len() == 1 && stays[0].why == "not deletable from here" && stays[0].reason.as_ref().is_some_and(|r| r.contains("wsl --unregister")), "{stays:?}");
        assert!(every_copy_goes(&es).is_empty());
        // the thesis folders: the backup copy goes whole, what other cards found inside it too
        let (di, thesis) = item_at(&a, "duplicate-folders", "Thesis 2023");
        let backup = n("C:\\Users\\sam\\Documents\\Backup\\Thesis 2023");
        let inner = n("C:\\Users\\sam\\Documents\\Backup\\Thesis 2023\\interviews");
        let mut b = (*a).clone();
        let other = b.insights.iter().position(|i| i.category == Category::ColdData).unwrap();
        let mut planted = b.insights[other].items[0].clone();
        let elsewhere = planted.node;
        planted.node = inner;
        b.insights[other].items.push(planted);
        app.vols[0].analysis = Some(Arc::new(b));
        app.item_sel.insert(sel_key(0, &a.insights[di], thesis), true);
        let plan = app.card_plan(0, &t, &a, di, &sc).unwrap();
        assert_eq!(plan.entries.iter().map(|e| (e.node, e.on)).collect::<Vec<_>>(), [(n("C:\\Users\\sam\\Documents\\Thesis 2023"), false), (backup, true)]);
        app.open_plan(plan);
        let keep = &app.plan.as_ref().unwrap().keep[&0];
        assert!(!keep.contains(&inner) && keep.contains(&elsewhere));
        // model repos are removed with their own tool, one command per copy
        let (_, qwen) = item_at(&a, "duplicate-folders", "Qwen/Qwen3-8B");
        let es = app.dup_entries(0, &t, &a.insights[di], qwen, 0, |c| !c.keep).unwrap();
        assert_eq!(es.len(), 2);
        assert!(es.iter().all(|e| e.mode == Clean::Command));
        assert_eq!(es.iter().map(|e| e.on).collect::<Vec<_>>(), [false, true]);
        assert!(es[1].cmd.as_ref().is_some_and(|c| c.shell.starts_with("wsl:") && c.text.contains("hf cache rm")));
    }

    #[test]
    fn files_found_anywhere_get_the_checks_of_a_delete_by_hand() {
        let (mut app, t, a) = demo_app();
        let sc = scope_items(&t, &a, (0, 1, 1, t.root), &FxHashMap::default());
        // a game file in the Largest files card (planted: the demo has none that big)
        let mut f = t.resolve("Program Files (x86)\\Steam\\steamapps\\common\\Baldurs Gate 3").unwrap();
        while t.is_dir(f) {
            f = *t.children(f).iter().find(|&&c| !t.is_dir(c) || t.node(c).child_count > 0).unwrap();
        }
        let ii = a.insights.iter().position(|i| i.category == Category::LargeFiles && i.distro.is_none()).unwrap();
        let mut b = (*a).clone();
        let k = b.insights[ii].items.iter().position(|it| it.clean == Clean::Delete).unwrap();
        b.insights[ii].items[k].node = f;
        let ins = &b.insights[ii];
        assert!(app.card_plan(0, &t, &b, ii, &sc).is_err(), "nothing is ticked by default");
        // ticked, it goes as a delete by hand: flagged, so the dialog asks to type DELETE
        app.item_sel.insert(sel_key(0, ins, k), true);
        let plan = app.card_plan(0, &t, &b, ii, &sc).unwrap();
        assert_eq!(plan.kind, PlanKind::Delete);
        assert_eq!(plan.entries.len(), 1);
        assert!(plan.entries[0].danger.is_some());
        assert!(plan.entries[0].path.contains("Baldurs Gate 3"));
        // cold folders and downloads are judged by their place too
        let mut b = (*a).clone();
        let cj = b.insights.iter().position(|i| matches!(i.category, Category::ColdData | Category::Downloads)).unwrap();
        assert!(app.item_entry(0, &t, &b.insights[cj], 0).unwrap().danger.is_none());
        b.insights[cj].items[0].node = f;
        assert!(app.item_entry(0, &t, &b.insights[cj], 0).unwrap().danger.is_some());
        b.insights[cj].items[0].node = t.grafts[0].container;
        assert!(matches!(app.item_entry(0, &t, &b.insights[cj], 0), Err(Some(_))));
        // known locations are not, even inside Windows or Program Files
        let (wj, wi) = a
            .insights
            .iter()
            .enumerate()
            .find_map(|(j, i)| i.items.iter().position(|it| it.clean != Clean::None && t.path(it.node).to_ascii_lowercase().starts_with("c:\\windows\\")).map(|x| (j, x)))
            .unwrap();
        assert!(app.item_entry(0, &t, &a.insights[wj], wi).unwrap().danger.is_none());
        // and the plan for the card says why it is empty
        b.insights[cj].items.truncate(1);
        b.insights[cj].items[0].selected = true;
        let sc = scope_items(&t, &b, (0, 1, 1, t.root), &FxHashMap::default());
        assert!(app.plan_from_insights(0, &t, &b, Some(&b.insights[cj].id.clone()), &sc).err().is_some_and(|e| e.contains("wsl --unregister")));
    }

    #[test]
    fn nested_items_count_unless_the_folder_around_holds_them() {
        let (t, env) = strata_core::demo::build(42);
        let a = insights::analyze(&t, &env);
        // Gradio's temp files sit in Temp, which is cleaned by age: the analysis took them out of it
        let mut b = a.clone();
        b.insights.retain(|i| i.id == "temp" || i.id == "ml-caches");
        for ins in b.insights.iter_mut() {
            ins.items.retain(|it| it.label == "Temp (older than 7 days)" || it.label == "Gradio temp files");
        }
        let at = |b: &insights::Analysis, label: &str| b.insights.iter().flat_map(|i| i.items.iter()).find(|it| it.label == label).unwrap().clone();
        let (temp, gradio) = (at(&b, "Temp (older than 7 days)"), at(&b, "Gradio temp files"));
        assert!(t.is_ancestor(temp.node, gradio.node));
        let none = FxHashMap::default();
        let safe = |b: &insights::Analysis| scope_items(&t, b, (0, 1, 1, t.root), &none).totals[0];
        assert_eq!(safe(&b), temp.bytes + gradio.bytes);
        // a folder cleaned by a command takes everything in it
        let mut c = b.clone();
        c.insights.iter_mut().flat_map(|i| i.items.iter_mut()).filter(|it| it.node == temp.node).for_each(|it| it.clean = Clean::Command);
        assert_eq!(safe(&c), temp.bytes);
        // and duplicates were never taken out of the folder around them
        let mut d = b.clone();
        for ins in d.insights.iter_mut().filter(|i| i.id == "ml-caches") {
            ins.category = Category::Duplicates;
        }
        assert_eq!(safe(&d), temp.bytes);
    }

    #[test]
    fn a_marking_stays_inside_one_card() {
        // card rows a..e, the first four listed; x, y are tree rows, 99 the sidebar's scope folder
        let (a, b, c, d, e, x, y) = (1, 2, 3, 4, 5, 10, 11);
        let card = [a, b, c, d, e];
        let set = |v: &[u32]| v.iter().copied().collect::<rustc_hash::FxHashSet<u32>>();
        let view = |sel: Option<u32>, anchor: Option<u32>, multi: &[u32]| View { selected: sel, anchor, multi: set(multi), ..Default::default() };
        let sorted = |(mut m, anchor): (Vec<u32>, u32)| {
            m.sort();
            (m, anchor)
        };
        // Ctrl: the selection is the first mark; Ctrl again unmarks
        assert_eq!(sorted(mark_rows(&card, 4, &view(Some(a), Some(a), &[]), c, false)), (vec![a, c], c));
        assert_eq!(sorted(mark_rows(&card, 4, &view(Some(c), Some(c), &[a, c]), a, false)), (vec![c], a));
        // a selection that is not one of the card's rows does not join
        assert_eq!(mark_rows(&card, 4, &view(Some(99), Some(99), &[]), b, false), (vec![b], b));
        // marks outside the card go
        assert_eq!(sorted(mark_rows(&card, 4, &view(Some(b), Some(b), &[x, y]), d, false)), (vec![b, d], d));
        assert_eq!(sorted(mark_rows(&card, 4, &view(Some(b), Some(b), &[x, b]), d, false)), (vec![b, d], d));
        // Shift: the listed rows from the anchor, which stays
        assert_eq!(mark_rows(&card, 4, &view(Some(b), Some(b), &[]), d, true), (vec![b, c, d], b));
        assert_eq!(mark_rows(&card, 4, &view(Some(d), Some(d), &[]), a, true), (vec![a, b, c, d], d));
        // no anchor among the rows: just the clicked one; else the selection anchors
        assert_eq!(mark_rows(&card, 4, &view(Some(x), Some(y), &[]), c, true), (vec![c], c));
        assert_eq!(mark_rows(&card, 4, &view(Some(b), Some(e), &[]), d, true), (vec![b, c, d], b));
        // a row past the listed ones is no end of a range
        assert_eq!(mark_rows(&card, 4, &view(Some(b), Some(b), &[]), e, true), (vec![e], e));
    }

    #[test]
    fn the_address_follows_what_changed_last() {
        use crate::view_center::address_node;
        let (mut app, t, _) = demo_app();
        let steam = t.resolve("C:\\Program Files (x86)\\Steam").unwrap();
        let apps = t.parent(steam).unwrap();
        let addr = |app: &StrataApp| address_node(&t, &app.vols[0].view);
        // a tree click: the selection
        app.acts.push(Act::Select(0, steam, false));
        app.apply_acts();
        assert_eq!(addr(&app), steam);
        // zoom into it (Enter), then up one level: the bar follows the location
        app.acts.push(Act::Zoom(0, steam, None));
        app.apply_acts();
        assert_eq!(addr(&app), steam);
        app.acts.push(Act::ZoomOut);
        app.apply_acts();
        assert_eq!((addr(&app), app.vols[0].view.selected), (apps, Some(steam)));
        // Back and Forward too
        app.acts.push(Act::Back);
        app.apply_acts();
        assert_eq!(addr(&app), steam);
        app.acts.push(Act::Back);
        app.apply_acts();
        assert_eq!(addr(&app), t.root);
        app.acts.push(Act::Forward);
        app.apply_acts();
        assert_eq!(addr(&app), steam);
        // the next selection takes it back, also a Ctrl+click
        let c = t.children(steam)[0];
        app.acts.push(Act::Select(0, c, false));
        app.apply_acts();
        assert_eq!(addr(&app), c);
        app.acts.push(Act::ZoomOut);
        app.apply_acts();
        app.acts.push(Act::MultiToggle(0, steam));
        app.apply_acts();
        assert_eq!(addr(&app), steam);
    }

    #[test]
    fn marking_insight_rows_keeps_the_selection_and_marks_them() {
        let (mut app, t, a) = demo_app();
        let ins = a.insights.iter().find(|i| i.items.len() >= 3 && i.items.iter().all(|it| t.node(it.node).flags & flags::VIRTUAL == 0)).unwrap();
        let (n0, n1, n2) = (ins.items[0].node, ins.items[1].node, ins.items[2].node);
        app.acts.push(Act::Select(0, n0, true));
        app.acts.push(Act::Select(0, n2, true));
        app.acts.push(Act::Mark(0, vec![n0, n2], n2));
        app.apply_acts();
        let v = &app.vols[0].view;
        assert_eq!((v.selected, v.anchor), (Some(n2), Some(n2)));
        assert_eq!(v.multi, [n0, n2].into_iter().collect());
        assert!(crate::view_center::lit(v, n0) && !crate::view_center::lit(v, n1));
        // virtual rows and ids from another tree are never marked
        let virt = (0..t.nodes.len() as u32).find(|&x| t.node(x).flags & flags::VIRTUAL != 0).unwrap();
        app.acts.push(Act::Select(0, n1, true));
        app.acts.push(Act::Mark(0, vec![n1, virt, u32::MAX], n1));
        app.apply_acts();
        assert_eq!(app.vols[0].view.multi, [n1].into_iter().collect());
    }

    #[test]
    fn excluded_items_leave_the_insights_also_inside_wsl() {
        let (t, mut env) = strata_core::demo::build(42);
        let a = insights::analyze(&t, &env);
        // two items of a WSL card and two of Largest files (a card the location rules do not build)
        let wsl = a.insights.iter().find(|i| i.items.len() >= 3 && i.items.iter().all(|it| t.graft_of(it.node).is_some())).unwrap();
        let large = a.insights.iter().find(|i| i.category == Category::LargeFiles && i.distro.is_none() && i.items.len() >= 3).unwrap();
        let picked = [wsl.items[0].node, wsl.items[1].node, large.items[0].node, large.items[1].node];
        let paths = crate::view_center::exclusion_paths(&t, &picked);
        assert_eq!(paths.len(), 4);
        assert_eq!(paths.iter().filter(|p| p.starts_with("\\\\wsl.localhost\\")).count(), 2, "{paths:?}");
        // as the app hands them to the analysis
        env.excluded = paths.iter().map(|s| s.to_ascii_lowercase()).collect();
        let b = insights::analyze(&t, &env);
        let gone = |n: u32| picked.iter().any(|&p| t.is_ancestor(p, n) && t.graft_of(n).is_none_or(|g| !t.is_ancestor(p, g.container)));
        for ins in &b.insights {
            assert!(ins.items.iter().all(|it| !gone(it.node)), "{} keeps an excluded item", ins.id);
        }
        for c in [wsl, large] {
            let after = b.insights.iter().find(|i| i.id == c.id).unwrap();
            assert!(c.items[2..].iter().filter(|it| !gone(it.node)).all(|it| after.items.iter().any(|x| x.node == it.node)), "{}", c.id);
        }
    }

    #[test]
    fn scope_hold_lasts_until_the_selection_moves() {
        let h = ScopeHold { gen: 3, target: 7, scope: 2 };
        assert_eq!(h.scope_for(3, 7), Some(2));
        // another selection or a new tree follow the selection again
        assert_eq!(h.scope_for(3, 8), None);
        assert_eq!(h.scope_for(4, 7), None);
        // picking the held node again keeps it; moving anywhere else ends it
        assert_eq!(h.kept_for(7), Some(h));
        assert_eq!(h.kept_for(7).and_then(|h| h.kept_for(7)), Some(h));
        assert_eq!(h.kept_for(9), None);
    }
}
