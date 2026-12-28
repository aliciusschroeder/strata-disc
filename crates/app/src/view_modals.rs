//! Cleanup confirmation and settings dialogs.

use crate::app::{Act, StrataApp};
use crate::icons::{self, Icon};
use crate::state::*;
use crate::theme::{font, font_mono, font_semi, with_alpha};
use crate::widgets;
use egui::{pos2, vec2, Align2, Color32, CornerRadius, Margin, Rect, Sense, Stroke};
use strata_core::fmt;
use strata_core::insights::{Clean, WslCards};

impl StrataApp {
    pub(crate) fn modals(&mut self, ctx: &egui::Context) {
        if self.plan.is_some() {
            self.clean_modal(ctx);
        }
        if self.show_settings {
            self.settings_modal(ctx);
        }
        if self.show_keys {
            self.keys_modal(ctx);
        }
        if self.cleanlog.open {
            self.history_modal(ctx);
        }
    }

    /// Lifetime totals and every cleanup run, each with what it removed.
    fn history_modal(&mut self, ctx: &egui::Context) {
        use crate::cleanlog::{self, Live, Status};
        let pal = self.pal;
        let (mut close, mut copy, mut export) = (false, false, false);
        let offset = cleanlog::utc_offset();
        let demo = self.demo;
        let lives = self.live_runs();
        let idle = Live::default();
        self.cleanlog.runs();
        let file_error = self.cleanlog.error.lock().clone();
        let list_h = (ctx.content_rect().height() - 330.0).clamp(160.0, 560.0);
        let modal = egui::Modal::new(egui::Id::unique("history-modal"))
            .backdrop_color(Color32::from_black_alpha(if pal.dark { 110 } else { 60 }))
            .frame(egui::Frame::new().fill(pal.raised).stroke(Stroke::new(1.0, pal.border)).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(20)));
        let resp = modal.show(ctx, |ui| {
            ui.set_width(640.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                icons::paint(ui.painter(), r, Icon::History, pal.accent);
                ui.label(egui::RichText::new("Cleanup history").font(font_semi(17.0)).color(pal.text));
                ui.add_space(ui.available_width() - 30.0);
                if widgets::icon_button(ui, &pal, Icon::Close, "Close", 28.0).clicked() {
                    close = true;
                }
            });
            ui.add_space(8.0);
            let (runs, expanded) = self.cleanlog.parts();
            let t = cleanlog::totals(runs);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let w = (ui.available_width() - 16.0) / 3.0;
                for (label, v, col) in [("Freed", t.freed, pal.safe), ("Moved to the Recycle Bin", t.recycled, pal.text), ("Freed inside WSL", t.wsl, pal.text)] {
                    egui::Frame::new().fill(pal.card).stroke(Stroke::new(1.0, pal.border_soft)).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(10)).show(
                        ui,
                        |ui| {
                            ui.set_width(w - 22.0);
                            ui.vertical(|ui| {
                                ui.label(egui::RichText::new(label).font(font(11.5)).color(pal.text3));
                                ui.label(egui::RichText::new(fmt::size(v)).font(font_semi(20.0)).color(if v > 0 { col } else { pal.text3 }));
                            });
                        },
                    );
                }
            });
            ui.add_space(6.0);
            let mut line =
                vec![fmt::count_of(t.runs as u64, "run", "runs"), fmt::count_of(t.items as u64, "item removed", "items removed"), format!("{} in all", fmt::duration_ms(t.ms))];
            if t.cancelled > 0 {
                line.push(format!("{} stopped", t.cancelled));
            }
            if t.errors > 0 {
                line.push(fmt::count_of(t.errors as u64, "error", "errors"));
            }
            ui.label(egui::RichText::new(line.join(" · ")).font(font(12.0)).color(pal.text2));
            ui.add_space(10.0);
            egui::Frame::new().fill(pal.card).stroke(Stroke::new(1.0, pal.border_soft)).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(6)).show(ui, |ui| {
                egui::ScrollArea::vertical().max_height(list_h).min_scrolled_height(list_h).auto_shrink([false, true]).show(ui, |ui| {
                    if runs.is_empty() {
                        ui.add_space(18.0);
                        ui.vertical_centered(|ui| ui.label(egui::RichText::new("No cleanups yet. What Strata removes for you is listed here.").font(font(12.5)).color(pal.text3)));
                        ui.add_space(18.0);
                    }
                    for r in runs.iter().rev() {
                        let key = (r.started, r.ms);
                        let open = expanded.contains(&key);
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
                        if resp.hovered() || open {
                            ui.painter().rect_filled(rect, CornerRadius::same(5), pal.hover);
                        }
                        icons::paint(
                            ui.painter(),
                            Rect::from_min_size(pos2(rect.min.x + 6.0, rect.min.y + 7.0), vec2(12.0, 12.0)),
                            if open { Icon::ChevronDown } else { Icon::ChevronRight },
                            pal.text3,
                        );
                        let x = rect.min.x + 26.0;
                        let total = r.total();
                        let sr = ui.painter().text(
                            pos2(rect.max.x - 8.0, rect.min.y + 5.0),
                            Align2::RIGHT_TOP,
                            if total > 0 { fmt::size(total) } else { "—".into() },
                            font_semi(13.0),
                            pal.text,
                        );
                        widgets::text_trunc(ui, pos2(x, rect.min.y + 5.0), Align2::LEFT_TOP, &r.title, font(13.0), pal.text, sr.min.x - x - 12.0);
                        let meta = format!("{} · {} · {}", cleanlog::when(r.started, offset), fmt::count_of(r.items_removed as u64, "item", "items"), fmt::duration_ms(r.ms));
                        let mr = ui.painter().text(pos2(x, rect.min.y + 23.0), Align2::LEFT_TOP, meta, font(11.5), pal.text3);
                        let mut px = mr.max.x + 8.0;
                        if r.cancelled {
                            px = widgets::paint_pill(ui, pos2(px, rect.min.y + 22.0), "stopped", pal.review).max.x + 6.0;
                        }
                        let n = r.error_count();
                        if n > 0 {
                            widgets::paint_pill(ui, pos2(px, rect.min.y + 22.0), &fmt::count_of(n as u64, "error", "errors"), pal.danger);
                        }
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !expanded.remove(&key) {
                            expanded.insert(key);
                        }
                        if !open {
                            continue;
                        }
                        // ---- one run in detail
                        let live = lives.iter().find(|l| l.0 == r.id).map_or(&idle, |l| &l.1);
                        ui.add_space(2.0);
                        for e in &r.entries {
                            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
                            let (dot, state) = match e.status {
                                Status::Done => (pal.safe, ""),
                                Status::Partial => (pal.review, "partly · "),
                                Status::Failed => (pal.danger, "failed · "),
                                Status::NotRun => (pal.text3, "not done · "),
                                Status::Unknown => (pal.text3, ""),
                            };
                            let x = rect.min.x + 26.0;
                            ui.painter().circle_filled(pos2(x - 8.0, rect.min.y + 10.0), 3.5, dot);
                            // what was not done shows what it would have been, dimmed
                            let (what, wc) = match e.status {
                                _ if e.mode == "command" => (String::new(), pal.text2),
                                Status::NotRun => (fmt::size(e.planned), pal.text3),
                                _ => (fmt::size(e.bytes), pal.text2),
                            };
                            let br = ui.painter().text(pos2(rect.max.x - 8.0, rect.min.y + 3.0), Align2::RIGHT_TOP, what, font_semi(12.0), wc);
                            let tail = if e.mode == "command" {
                                cleanlog::command_state(r, e, live)
                            } else if let Some(w) = &e.within {
                                format!("{state}with {w}")
                            } else {
                                format!("{}{}{}", state, cleanlog::dest_name(e.dest), if e.ms > 0 { format!(" · {}", fmt::duration_ms(e.ms)) } else { String::new() })
                            };
                            let tr = ui.painter().text(pos2(rect.max.x - 8.0, rect.min.y + 19.0), Align2::RIGHT_TOP, tail.trim_end_matches(" · "), font(10.5), pal.text3);
                            widgets::text_trunc(ui, pos2(x, rect.min.y + 2.0), Align2::LEFT_TOP, &e.label, font(12.5), pal.text, br.min.x - x - 12.0);
                            let sub = match (&e.cmd, e.mode.as_str()) {
                                (Some(c), _) => c.clone(),
                                (_, "delete") => e.path.clone(),
                                (_, m) => format!("{m}: {}", e.path),
                            };
                            let short = widgets::middle_ellipsis(ui, &sub, &font(11.0), tr.min.x - x - 12.0);
                            ui.painter().text(pos2(x, rect.min.y + 18.0), Align2::LEFT_TOP, short, font(11.0), pal.text3);
                            let origin = cleanlog::entry_origin(e);
                            if !origin.is_empty() {
                                resp.on_hover_text(origin);
                            }
                            for er in e.errors.iter().take(2) {
                                ui.horizontal(|ui| {
                                    ui.add_space(26.0);
                                    ui.add(egui::Label::new(egui::RichText::new(format!("{}: {}", er.path, er.text())).font(font(11.0)).color(pal.review)).wrap());
                                });
                            }
                            if e.error_count() > 2 {
                                ui.horizontal(|ui| {
                                    ui.add_space(26.0);
                                    ui.label(egui::RichText::new(format!("and {} more", e.error_count() - 2)).font(font(11.0)).color(pal.text3));
                                });
                            }
                        }
                        let mut notes: Vec<(String, Color32)> = Vec::new();
                        notes.extend(cleanlog::command_lines(r, live).into_iter().map(|(l, tone)| (l, tone_color(&pal, tone))));
                        // (runs of earlier versions)
                        for d in r.compact_asked.iter().filter(|_| r.commands.iter().all(|c| c.compact.is_none())) {
                            notes.push((format!("Compaction of {d} {}", if r.compacting.contains(d) { "started" } else { "not started" }), pal.text3));
                        }
                        for v in &r.volumes {
                            if let (Some(a), Some(b)) = (v.free_before, v.free_after) {
                                notes.push((format!("{} free: {} → {}", v.name, fmt::size(a), fmt::size(b)), pal.text3));
                            }
                            if let (Some(a), Some(b)) = (v.commands_free_before, v.commands_free_after) {
                                notes.push((format!("{} free around the commands: {} → {}", v.name, fmt::size(a), fmt::size(b)), pal.text3));
                            }
                        }
                        for er in &r.errors {
                            notes.push((format!("{}: {}", er.path, er.text()), pal.review));
                        }
                        let mut how = vec![if r.permanent { "deleted permanently" } else { "Recycle Bin for Windows files" }.to_string()];
                        if r.elevated {
                            how.push("as administrator".into());
                        }
                        if r.unticked > 0 {
                            how.push(format!("{} left unticked", r.unticked));
                        }
                        if r.demo {
                            how.push("demo data, nothing was deleted".into());
                        }
                        if r.closed {
                            how.push("stopped because Strata was closed".into());
                        }
                        notes.push((how.join(" · "), pal.text3));
                        for (n, c) in notes {
                            ui.horizontal(|ui| {
                                ui.add_space(26.0);
                                ui.add(egui::Label::new(egui::RichText::new(n).font(font(11.0)).color(c)).wrap());
                            });
                        }
                        ui.add_space(8.0);
                    }
                });
            });
            if demo {
                ui.add_space(6.0);
                modal_note(ui, &pal, Icon::Info, "Demo runs are kept only until Strata closes; nothing is written to disk.");
            }
            if let Some(e) = &file_error {
                ui.add_space(6.0);
                modal_note(ui, &pal, Icon::Warning, e);
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                let any = !runs.is_empty();
                if widgets::button(ui, &pal, Some(Icon::Copy), "Copy summary", 0, any).clicked() {
                    copy = true;
                }
                if widgets::button(ui, &pal, Some(Icon::Download), "Export diagnostics", 0, true).on_hover_text(cleanlog::DIAG_TIP).clicked() {
                    export = true;
                }
                ui.add_space((ui.available_width() - 70.0).max(0.0));
                if widgets::button(ui, &pal, None, "Close", 1, true).clicked() {
                    close = true;
                }
            });
        });
        if resp.should_close() {
            close = true;
        }
        if copy {
            let text = cleanlog::summary(self.cleanlog.runs(), offset);
            ctx.copy_text(text);
            self.toast("Summary copied to clipboard".into(), true);
        }
        if export {
            self.export_diagnostics();
        }
        if close {
            self.cleanlog.open = false;
            if std::mem::take(&mut self.cleanlog.from_settings) {
                self.show_settings = true;
            }
        }
    }

    fn keys_modal(&mut self, ctx: &egui::Context) {
        let pal = self.pal;
        let modal = egui::Modal::new(egui::Id::unique("keys-modal"))
            .backdrop_color(Color32::from_black_alpha(if pal.dark { 140 } else { 80 }))
            .frame(egui::Frame::new().fill(pal.raised).stroke(Stroke::new(1.0, pal.border)).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(20)));
        let resp = modal.show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(egui::RichText::new("Keyboard and mouse").font(font_semi(17.0)).color(pal.text));
            ui.add_space(8.0);
            let rows: [(&str, &str); 21] = [
                ("F5", "rescan the drive (and look inside WSL again)"),
                ("Shift+F5", "rescan only the selected items"),
                ("Ctrl+F", "search; Enter jumps to the first match"),
                ("Ctrl+L", "edit or copy the path in the address bar"),
                ("↑ ↓  PgUp PgDn  Home End", "move in the tree or search results"),
                ("→ ←", "expand / collapse, go to parent"),
                ("*", "expand all folders within the selected one"),
                ("Enter, double-click (tree)", "zoom the treemap into the folder"),
                ("Backspace", "zoom out one level"),
                ("Alt+← Alt+→, mouse back/forward", "back / forward"),
                ("Ctrl+click, Shift+click", "select several items in the tree or an insight card"),
                ("Del, Shift+Del", "move to Recycle Bin / delete permanently"),
                ("Ctrl+C", "copy the path"),
                ("Ctrl+B", "show or hide the insights panel"),
                ("Esc", "clear the search, the pinned color or the extra selected items"),
                ("Click (treemap)", "select; click again to go one level deeper"),
                ("Double-click (treemap)", "select the item under the pointer"),
                ("Wheel (treemap)", "zoom in / out"),
                ("Right-click", "Explorer, terminal, WSL shell, copy, rescan, report, delete"),
                ("Drop a folder", "scan just that folder"),
                ("F1", "this list"),
            ];
            let max_h = (ctx.content_rect().height() - 140.0).max(160.0);
            // the minimum too, or the dialog stays at the size it opened with
            egui::ScrollArea::vertical().max_height(max_h).min_scrolled_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
                // room for the scroll bar on the right
                ui.set_max_width(ui.available_width() - 14.0);
                egui::Grid::new("keys").num_columns(2).spacing(vec2(18.0, 3.0)).show(ui, |ui| {
                    for (k, what) in rows {
                        ui.label(egui::RichText::new(k).font(font_mono(12.0)).color(pal.text));
                        ui.label(egui::RichText::new(what).font(font(12.5)).color(pal.text2));
                        ui.end_row();
                    }
                });
            });
        });
        if resp.should_close() {
            self.show_keys = false;
        }
    }

    fn clean_modal(&mut self, ctx: &egui::Context) {
        let pal = self.pal;
        let mut close = false;
        let mut confirm = false;
        let mut history = false;
        let mut rescan = false;
        let mut follow: Option<Act> = None;
        // copying keeps the dialog open, unlike `follow`
        let mut copy_cmd: Option<String> = None;
        let screen_h = ctx.content_rect().height();
        let id = egui::Id::unique("clean-modal");
        // while reviewing, the dialog is placed for the tallest it has been, so
        // unticking (all at once too) never moves the list away from the pointer;
        // never taller than the window (the list gets shorter instead)
        let mut area = egui::Modal::default_area(id);
        let last = ctx.memory(|m| m.area_rect(id));
        if let Some(p) = self.plan.as_ref().filter(|p| !p.running && p.done.is_none()) {
            let key = id.with((&p.title, p.entries.len(), p.entries.first().map(|e| &e.path)));
            if let Some(r) = last {
                let h = ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(key, || 0.0f32)).max(r.height()).min(screen_h - 24.0);
                ctx.data_mut(|d| d.insert_temp(key, h));
                area = area.anchor(Align2::CENTER_TOP, vec2(0.0, ((screen_h - h) / 2.0).max(12.0)));
            }
        }
        // what the dialog needs besides its list, as last drawn
        let list_key = id.with("list-h");
        let around_list = last.zip(ctx.data(|d| d.get_temp::<f32>(list_key))).map(|(r, l)| r.height() - l);
        let modal = egui::Modal::new(id)
            .area(area)
            .backdrop_color(Color32::from_black_alpha(if pal.dark { 150 } else { 90 }))
            .frame(egui::Frame::new().fill(pal.raised).stroke(Stroke::new(1.0, pal.border)).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(20)));
        let elevated = self.elevated;
        let demo = self.demo;
        // the volume the plan works on (not necessarily the tab on screen)
        let cur = self.plan.as_ref().and_then(|p| p.entries.iter().find(|e| e.mode != Clean::Command).map(|e| e.vol)).unwrap_or(self.cur);
        // your own Recycle Bin folder on that drive (other accounts' bins are theirs)
        let sid = self.sid_for(cur);
        let bin = self.vols.get(cur).and_then(|v| v.tree.clone()).and_then(|t| {
            let b = t.find_child_ci(t.root, "$Recycle.Bin")?;
            let f = t.find_child_ci(b, sid.as_deref()?)?;
            Some((f, t.path(f), t.node(f).alloc))
        });
        // how its commands stand, and what they freed
        use crate::cleanlog::{command_lines, Outcome, Tone};
        let run = self.plan.as_ref().filter(|p| p.done.is_some()).map(|p| p.run.clone()).unwrap_or_default();
        let live = self.live(&run);
        let run = self.cleanlog.run(&run);
        let cmd_lines: Vec<(String, Tone)> = run.filter(|r| !r.demo && r.commands.iter().any(|c| c.started)).map(|r| command_lines(r, &live)).unwrap_or_default();
        let links = run.is_some_and(|r| r.commands.iter().any(|c| c.started && c.link()));
        let outcomes: Vec<Outcome> = run.map(|r| r.commands.iter().filter(|c| c.started).map(|c| c.state.outcome).collect()).unwrap_or_default();
        let rescan_label = self.plan.as_ref().map(|p| self.places_label(&p.rescan)).unwrap_or_default();
        let resp = modal.show(ctx, |ui| {
            ui.set_width(600.0);
            let Some(plan) = self.plan.as_mut() else { return };
            let icon = match plan.kind {
                PlanKind::Command => Icon::Terminal,
                PlanKind::Delete => Icon::Trash,
                PlanKind::Insights => Icon::Broom,
            };
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                icons::paint(ui.painter(), r, icon, pal.accent);
                // a delete plan's title follows what is still ticked
                let title = match plan.kind {
                    PlanKind::Delete if plan.done.is_none() => {
                        let on: Vec<&CleanEntry> = plan.entries.iter().filter(|e| e.on).collect();
                        match on.len() {
                            1 => format!("Delete \u{201c}{}\u{201d}", on[0].label),
                            0 => plan.title.clone(),
                            n => format!("Delete {n} items"),
                        }
                    }
                    _ => plan.title.clone(),
                };
                ui.add(egui::Label::new(egui::RichText::new(title).font(font_semi(17.0)).color(pal.text)).truncate());
            });
            ui.add_space(6.0);
            // ---------------- result
            if let Some(done) = plan.done.clone() {
                let wsl: u64 = done.wsl.iter().map(|x| x.1).sum();
                let total = done.freed + done.recycled + wsl;
                let removed = done.removed.iter().filter(|r| r.dest != Dest::Gone).count();
                // items as the dialog listed them; the files and folders they came to are the detail
                let ticked = plan.entries.iter().filter(|e| e.on).count();
                let headline = if done.cancelled {
                    let finished = ticked.saturating_sub(done.skipped.len());
                    let mut h = format!("Stopped after {} of {}", fmt::count(finished as u64), fmt::count_of(ticked as u64, "item", "items"));
                    if total > 0 {
                        h.push_str(&format!(" · {} {}", if done.recycled > 0 { "cleaned" } else { "freed" }, fmt::size(total)));
                    }
                    h
                } else if total > 0 {
                    format!("Cleaned {}", fmt::size(total))
                } else if done.commands > 0 {
                    if demo {
                        "Demo: nothing was run".to_string()
                    } else {
                        match (outcomes.contains(&Outcome::Failed), outcomes.contains(&Outcome::Unknown)) {
                            (true, _) => "Failed",
                            (false, true) => "Started",
                            (false, false) => "Finished",
                        }
                        .to_string()
                    }
                } else {
                    // hard links and empty files go without freeing bytes
                    match removed {
                        0 => "Nothing was removed".to_string(),
                        n => format!("Removed {}", fmt::count_of(n as u64, "item", "items")),
                    }
                };
                let ok = done.errors.is_empty() && !done.cancelled && !outcomes.contains(&Outcome::Failed);
                ui.add(
                    egui::Label::new(egui::RichText::new(headline).font(font_semi(if done.cancelled { 19.0 } else { 22.0 })).color(if ok { pal.safe } else { pal.text })).wrap(),
                );
                if done.items > 0 {
                    let files = if done.cancelled {
                        format!("{} of {} files and folders", fmt::count(done.items_done as u64), fmt::count(done.items as u64))
                    } else {
                        fmt::count_of(done.items_removed as u64, "file or folder", "files and folders")
                    };
                    let mut stat = vec![format!("took {}", fmt::duration_ms(done.ms)), files];
                    if total > 0 {
                        stat.push(fmt::size(total));
                    }
                    ui.label(egui::RichText::new(stat.join(" · ")).font(font(12.0)).color(pal.text3));
                }
                ui.add_space(4.0);
                if done.cancelled {
                    modal_note(ui, &pal, Icon::Info, "Stopped at your request: nothing more was deleted, and no commands or compaction were started.");
                }
                if done.freed > 0 {
                    let drive = self.vols.get(cur).map(|v| v.name.clone()).unwrap_or_default();
                    modal_note(ui, &pal, Icon::Check, &format!("{} of space freed on {drive}.", fmt::size(done.freed)));
                    ui.add_space(4.0);
                }
                if done.recycled > 0 {
                    modal_note(ui, &pal, Icon::Trash, &format!("{} moved to the Recycle Bin; it still uses space until the bin is emptied.", fmt::size(done.recycled)));
                    if let Some((b, path, bytes)) = &bin {
                        if widgets::button(ui, &pal, Some(Icon::Trash), "Empty Recycle Bin…", 0, true).clicked() {
                            let e = CleanEntry {
                                vol: cur,
                                node: *b,
                                path: path.clone(),
                                linux: None,
                                bytes: (*bytes).max(done.recycled),
                                label: "Your Recycle Bin".into(),
                                mode: Clean::Contents,
                                cmd: None,
                                admin: false,
                                group: String::new(),
                                origin: Default::default(),
                                on: true,
                                danger: None,
                                keep: Vec::new(),
                                dup: None,
                            };
                            follow = Some(Act::Clean(CleanPlan::new("Empty the Recycle Bin".into(), PlanKind::Delete, vec![e], true)));
                        }
                    }
                    ui.add_space(4.0);
                }
                // places the commands work on, to look at again once they finished
                let offer = !plan.rescan.is_empty();
                for (d, b) in &done.wsl {
                    if done.compacting.contains(d) {
                        let then = if demo { "" } else { " Its disk is compacted in a terminal window, which gives the space back to Windows." };
                        modal_note(ui, &pal, Icon::Penguin, &format!("{} freed inside {d}.{then}", fmt::size(*b)));
                    } else {
                        modal_note(ui, &pal, Icon::Penguin, &format!("{} freed inside {d}. Windows gets this space back once the virtual disk is compacted.", fmt::size(*b)));
                        if let Some(wd) = self.distros.iter().find(|x| &x.name == d && !x.vhdx.is_empty() && x.sparse != Some(true)) {
                            if widgets::button(ui, &pal, Some(Icon::Disk), &format!("Compact {d}…"), 0, true).clicked() {
                                follow = Some(Act::RunCmd(
                                    format!("Compact the {d} disk"),
                                    strata_core::insights::Cmd { text: strata_core::insights::compact_script(d, &wd.vhdx), shell: "powershell".into(), admin: true },
                                    vec![wd.vhdx.clone()],
                                    None,
                                ));
                            }
                        }
                    }
                    ui.add_space(4.0);
                }
                if done.commands > 0 && demo {
                    let one = done.commands == 1;
                    let what = if one { "the command was".to_string() } else { format!("the {} commands were", done.commands) };
                    // the demo's rescans show what some commands do (the places offered), not the others
                    let shown = if offer { crate::rescan::demo_shown(plan) } else { 0 };
                    let shows = match shown {
                        0 => None,
                        n if n == done.commands => Some(format!("rescan shows what {} would have freed.", if one { "it" } else { "they" })),
                        n if total > 0 => Some(format!("rescan shows what {n} of them would have freed.")),
                        n => Some(format!("rescan shows what {n} of the {} commands would have freed.", done.commands)),
                    };
                    // the headline says they were not run when nothing else was done
                    let text = match (total > 0, shows) {
                        (true, Some(s)) => format!("Demo: {what} not run. A {s}"),
                        (true, None) => format!("Demo: {what} not run."),
                        (false, Some(s)) => format!("Demo: a {s}"),
                        (false, None) => String::new(),
                    };
                    if !text.is_empty() {
                        modal_note(ui, &pal, Icon::Terminal, &text);
                    }
                }
                if !cmd_lines.is_empty() {
                    egui::ScrollArea::vertical().id_salt("commands").max_height(150.0).show(ui, |ui| {
                        for (l, tone) in &cmd_lines {
                            ui.add(egui::Label::new(egui::RichText::new(l).font(font(12.0)).color(tone_color(&pal, *tone))).wrap());
                        }
                    });
                    ui.add_space(4.0);
                    if !live.cmds.is_empty() {
                        modal_note(ui, &pal, Icon::Terminal, "Once a command finishes, its places are scanned again and what it freed shows here and in the cleanup history. This dialog can be closed.");
                    }
                    if links {
                        modal_note(ui, &pal, Icon::Info, "Strata cannot see when an app opened by a link is done; rescan then to see what it freed.");
                    }
                }
                if offer {
                    ui.add_space(2.0);
                    let label = format!("Rescan {rescan_label}");
                    if widgets::button(ui, &pal, Some(Icon::Refresh), &label, 0, true).on_hover_text(crate::rescan::AFTER_TIP).clicked() {
                        rescan = true;
                    }
                    ui.add_space(4.0);
                }
                if !done.skipped.is_empty() {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(format!("Not done ({}):", done.skipped.len())).font(font_semi(12.5)).color(pal.text2));
                    egui::ScrollArea::vertical().id_salt("skipped").max_height(110.0).show(ui, |ui| {
                        for l in &done.skipped {
                            ui.label(egui::RichText::new(l).font(font(11.5)).color(pal.text3));
                        }
                    });
                }
                if !done.errors.is_empty() {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(format!("{} could not be removed:", plural(done.errors.len(), "item", "items"))).font(font_semi(12.5)).color(pal.review));
                    egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                        for (p, e) in &done.errors {
                            ui.label(egui::RichText::new(format!("{p}\n  {e}")).font(font(11.5)).color(pal.text3));
                        }
                    });
                }
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if widgets::button(ui, &pal, Some(Icon::History), "History", 0, true).on_hover_text("This and earlier cleanups in detail").clicked() {
                        history = true;
                    }
                    ui.add_space(ui.available_width() - 90.0);
                    if widgets::button(ui, &pal, None, "Done", 1, true).clicked() {
                        close = true;
                    }
                });
                return;
            }
            // ---------------- a single command
            if plan.kind == PlanKind::Command {
                let Some(c) = plan.entries.first().and_then(|e| e.cmd.clone()) else { return };
                egui::Frame::new().fill(pal.card).stroke(Stroke::new(1.0, pal.border_soft)).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(10)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
                        ui.add(egui::Label::new(egui::RichText::new(&c.text).font(font_mono(12.0)).color(pal.text)).wrap().selectable(true));
                    });
                });
                ui.add_space(8.0);
                match c.shell.strip_prefix("wsl:") {
                    Some(d) => modal_note(ui, &pal, Icon::Penguin, &format!("Runs inside WSL {d}{} in a new terminal window.", if c.admin { " as root" } else { "" })),
                    None if c.shell == "url" => modal_note(ui, &pal, Icon::External, "Opens the launcher, which asks to confirm the uninstall."),
                    None if c.admin && !elevated => modal_note(ui, &pal, Icon::Shield, "Opens an administrator PowerShell window; Windows asks for permission first."),
                    None => modal_note(ui, &pal, Icon::Terminal, "Runs in a new PowerShell window so you can follow along."),
                }
                if c.text.contains("wsl --shutdown") {
                    modal_note(ui, &pal, Icon::Warning, "Stops every WSL distro and Docker Desktop while it runs. Save your work in Linux terminals and editors first.");
                }
                if c.text.contains("prune") || c.text.contains("Clear-RecycleBin") || c.text.contains("--unregister") {
                    modal_note(ui, &pal, Icon::Warning, "This deletes data and cannot be undone.");
                }
                if demo {
                    modal_note(ui, &pal, Icon::Info, "Demo mode: nothing will be run.");
                }
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.add_space((ui.available_width() - 330.0).max(0.0));
                    // a command being started cannot be called back
                    if widgets::button(ui, &pal, None, "Cancel", 0, !plan.running).clicked() {
                        close = true;
                    }
                    if widgets::button(ui, &pal, Some(Icon::Copy), "Copy", 0, true).clicked() {
                        copy_cmd = Some(c.text.clone());
                    }
                    if plan.running {
                        let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                        icons::spinner(ui.painter(), r, pal.accent, ui.input(|i| i.time));
                    } else if widgets::button(ui, &pal, Some(Icon::Terminal), "Run command", 1, true).clicked() {
                        confirm = true;
                    }
                });
                return;
            }
            // ---------------- running
            if let Some(p) = plan.progress.clone().filter(|_| plan.running && plan.kind != PlanKind::Command) {
                progress_view(ui, &pal, &p);
                return;
            }
            // ---------------- deletions and commands
            if !plan.running && plan.done.is_none() {
                // biggest groups first; inside a group deletions before commands, biggest first,
                // and the copies of a duplicate together in their own order
                let mut gt: rustc_hash::FxHashMap<String, u64> = rustc_hash::FxHashMap::default();
                for e in &plan.entries {
                    *gt.entry(e.group.clone()).or_default() += e.bytes;
                }
                plan.entries.sort_by(|a, b| {
                    gt[&b.group]
                        .cmp(&gt[&a.group])
                        .then(a.group.cmp(&b.group))
                        .then(a.dup.as_ref().map(|d| (d.set, d.copy)).cmp(&b.dup.as_ref().map(|d| (d.set, d.copy))))
                        .then(matches!(a.mode, Clean::Command).cmp(&matches!(b.mode, Clean::Command)))
                        .then(b.bytes.cmp(&a.bytes))
                });
            }
            let on: Vec<CleanEntry> = plan.entries.iter().filter(|e| e.on).cloned().collect();
            let win_bytes: u64 = on.iter().filter(|e| e.linux.is_none() && !matches!(e.mode, Clean::Command)).map(|e| e.bytes).sum();
            let wsl_bytes: u64 = on.iter().filter(|e| e.linux.is_some() && !matches!(e.mode, Clean::Command)).map(|e| e.bytes).sum();
            // entries that share a command run it once (cleanup::execute), so it counts once
            let mut cmds: Vec<&strata_core::insights::Cmd> = Vec::new();
            for c in on.iter().filter(|e| matches!(e.mode, Clean::Command)).filter_map(|e| e.cmd.as_ref()) {
                if !cmds.iter().any(|x| x.text == c.text && x.shell == c.shell) {
                    cmds.push(c);
                }
            }
            let cmd_n = cmds.len();
            let cmd_bytes: u64 = on.iter().filter(|e| matches!(e.mode, Clean::Command)).map(|e| e.bytes).sum();
            let win_deletes = on.iter().filter(|e| e.linux.is_none() && !matches!(e.mode, Clean::Command)).count();
            let dangers: Vec<String> = on.iter().filter_map(|e| e.danger.clone()).collect();
            let mut parts: Vec<String> = Vec::new();
            if win_bytes > 0 {
                parts.push(if plan.permanent { format!("{} freed now", fmt::size(win_bytes)) } else { format!("{} to the Recycle Bin", fmt::size(win_bytes)) });
            }
            if wsl_bytes > 0 {
                parts.push(format!("{} inside WSL", fmt::size(wsl_bytes)));
            }
            if cmd_n > 0 {
                parts.push(if cmd_bytes > 0 {
                    format!("up to {} via {}", fmt::size(cmd_bytes), plural(cmd_n, "command", "commands"))
                } else {
                    plural(cmd_n, "command", "commands")
                });
            }
            let head = if !parts.is_empty() {
                parts.join("  ·  ")
            } else if on.is_empty() {
                "Nothing selected".to_string()
            } else {
                format!("{} · frees no space (hard links or empty files)", fmt::count_of(on.len() as u64, "item", "items"))
            };
            ui.label(egui::RichText::new(head).font(font(13.0)).color(pal.text2));
            ui.add_space(10.0);
            let room = around_list.map_or(f32::INFINITY, |a| screen_h - 24.0 - a);
            let list_h = (screen_h * 0.42).clamp(160.0, 460.0).min(room.max(72.0));
            // ticked / total entries, ticked bytes deleted and ticked bytes commands may free (a
            // guess the delete button leaves out), for the whole list and per insight
            let mut groups: rustc_hash::FxHashMap<&str, (usize, usize, u64, u64)> = rustc_hash::FxHashMap::default();
            for e in &plan.entries {
                let g = groups.entry(e.group.as_str()).or_default();
                // a duplicate's copy kept by default counts once it is ticked
                if e.kept_copy() {
                    continue;
                }
                g.1 += 1;
                if e.on {
                    g.0 += 1;
                    if matches!(e.mode, Clean::Command) {
                        g.3 += e.bytes;
                    } else {
                        g.2 += e.bytes;
                    }
                }
            }
            let all = groups.values().fold((0, 0, 0, 0), |a, g| (a.0 + g.0, a.1 + g.1, a.2 + g.2, a.3 + g.3));
            let groups: rustc_hash::FxHashMap<String, (usize, usize, u64, u64)> =
                if groups.len() > 1 { groups.into_iter().map(|(k, v)| (k.to_string(), v)).collect() } else { Default::default() };
            let mut tick: Option<(Option<String>, bool)> = None;
            // duplicates of which no copy would be left: the plan does not run so
            let all_copies = every_copy_goes(&plan.entries);
            let fate = plan_fate(&plan.entries);
            egui::Frame::new().fill(pal.card).stroke(Stroke::new(1.0, pal.border_soft)).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(6)).show(ui, |ui| {
                if plan.entries.len() > 1 {
                    if tick_row(ui, &pal, "Select all", all, font(13.0), pal.text) {
                        tick = Some((None, all.0 < all.1));
                    }
                    let r = ui.available_rect_before_wrap();
                    ui.painter().hline(r.x_range(), r.min.y + 2.0, Stroke::new(1.0, pal.border_soft));
                    ui.add_space(5.0);
                }
                let shown = egui::ScrollArea::vertical().max_height(list_h).auto_shrink([false, true]).show(ui, |ui| {
                    let mut last_group: Option<String> = None;
                    let mut last_set: Option<u32> = None;
                    // the copies of the set listed last that the plan leaves where they are, shown after it
                    let mut stays: Option<(usize, Vec<DupStay>)> = None;
                    let running = plan.running;
                    for e in plan.entries.iter_mut() {
                        let set = e.dup.as_ref().map(|d| d.set);
                        if set != last_set {
                            if let Some((vol, s)) = stays.take() {
                                stay_rows(ui, &pal, &s, |up| left_by(&fate, vol, up));
                            }
                        }
                        if !e.group.is_empty() && last_group.as_deref() != Some(e.group.as_str()) {
                            ui.add_space(4.0);
                            match groups.get(&e.group) {
                                Some(&g) => {
                                    if tick_row(ui, &pal, &e.group.to_uppercase(), g, font_semi(10.5), pal.text3) {
                                        tick = Some((Some(e.group.clone()), g.0 < g.1));
                                    }
                                }
                                None => {
                                    ui.label(egui::RichText::new(e.group.to_uppercase()).font(font_semi(10.5)).color(pal.text3));
                                }
                            }
                            last_group = Some(e.group.clone());
                        }
                        if let Some(d) = e.dup.as_ref().filter(|d| last_set != Some(d.set)) {
                            set_header(ui, &pal, d, all_copies.iter().any(|s| s.0 == d.set));
                        }
                        if let Some(d) = e.dup.as_ref().filter(|d| !d.stays.is_empty()) {
                            stays = Some((e.vol, d.stays.clone()));
                        }
                        last_set = set;
                        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(r, CornerRadius::same(5), pal.hover);
                        }
                        let cb = Rect::from_min_size(pos2(r.min.x + 4.0, r.center().y - 9.0), vec2(18.0, 18.0));
                        widgets::check(ui, &pal, e.on, cb, resp.hovered());
                        if resp.clicked() && !running {
                            e.on = !e.on;
                        }
                        let (icon, col) = match (&e.mode, &e.linux) {
                            (Clean::Command, _) => (Icon::Terminal, pal.accent),
                            (_, Some(_)) => (Icon::Penguin, pal.text),
                            _ => (Icon::Trash, pal.text2),
                        };
                        icons::paint(ui.painter(), Rect::from_min_size(pos2(r.min.x + 30.0, r.min.y + 9.0), vec2(16.0, 16.0)), icon, col);
                        let tx = r.min.x + 54.0;
                        let tw = r.width() - 150.0;
                        let fg = if e.on { pal.text } else { pal.text3 };
                        match &e.dup {
                            // a copy's label is its path: the end tells copies apart
                            Some(_) => {
                                let short = widgets::middle_ellipsis(ui, &e.label, &font(12.5), tw);
                                ui.painter().text(pos2(tx, r.min.y + 3.0), Align2::LEFT_TOP, short, font(12.5), fg);
                            }
                            None => {
                                widgets::text_trunc(ui, pos2(tx, r.min.y + 3.0), Align2::LEFT_TOP, &e.label, font(12.5), fg, tw);
                            }
                        }
                        let sub = match (&e.mode, &e.cmd, &e.dup) {
                            // a copy says when and where it is, one a tool removes also which (the hover has the command)
                            (Clean::Command, Some(c), Some(d)) => format!("{} · {}", d.detail, if c.text.contains("hf cache rm") { "hf cache rm" } else { "command" }),
                            (_, _, Some(d)) => d.detail.clone(),
                            (Clean::Command, Some(c), _) => c.text.clone(),
                            (Clean::Contents, _, _) => format!("contents of {}", e.path),
                            (Clean::OlderThan(d), _, _) => format!("items older than {d} days in {}", e.path),
                            _ => e.path.clone(),
                        };
                        let short = widgets::middle_ellipsis(ui, &sub, &font(11.0), tw);
                        ui.painter().text(pos2(tx, r.min.y + 20.0), Align2::LEFT_TOP, short, font(11.0), pal.text3);
                        if !matches!(e.mode, Clean::Command) || e.bytes > 0 {
                            ui.painter().text(pos2(r.max.x - 6.0, r.min.y + 4.0), Align2::RIGHT_TOP, fmt::size(e.bytes), font_semi(12.5), if e.on { pal.text } else { pal.text3 });
                        }
                        let tag = if !e.on && e.dup.as_ref().is_some_and(|d| d.keep) {
                            Some(("keep", pal.safe))
                        } else if e.danger.is_some() {
                            Some(("system", pal.danger))
                        } else if e.admin && !elevated && !demo {
                            Some(("needs admin", pal.review))
                        } else if e.linux.is_some() && !matches!(e.mode, Clean::Command) {
                            Some(("permanent", pal.text3))
                        } else {
                            None
                        };
                        if let Some((t, c)) = tag {
                            ui.painter().text(pos2(r.max.x - 6.0, r.min.y + 21.0), Align2::RIGHT_TOP, t, font(10.5), c);
                        }
                        // a copy's row is cut to fit: the hover has its whole path (and the command)
                        match (&e.dup, &e.cmd) {
                            (Some(_), Some(c)) => {
                                resp.on_hover_text(format!("{}\n{}", e.path, c.text));
                            }
                            (Some(_), None) => {
                                resp.on_hover_text(&e.path);
                            }
                            _ => {}
                        }
                    }
                    if let Some((vol, s)) = stays.take() {
                        stay_rows(ui, &pal, &s, |up| left_by(&fate, vol, up));
                    }
                });
                ui.ctx().data_mut(|d| d.insert_temp(list_key, shown.inner_rect.height()));
            });
            if let Some((g, on)) = tick.filter(|_| !plan.running) {
                for e in plan.entries.iter_mut().filter(|e| g.as_ref().is_none_or(|g| &e.group == g)) {
                    e.tick(on);
                }
            }
            ui.add_space(12.0);
            // the choices and notes below follow what the plan lists, not what is ticked, so the
            // dialog keeps its height while ticking; they are disabled while they do not apply
            let win_listed: Vec<bool> = plan
                .entries
                .iter()
                .filter(|e| e.linux.is_none() && !matches!(e.mode, Clean::Command) && (e.on || win_deletes == 0))
                .map(|e| e.path.to_ascii_lowercase().contains("\\$recycle.bin"))
                .collect();
            let wsl_listed: rustc_hash::FxHashSet<String> =
                plan.entries.iter().filter(|e| !matches!(e.mode, Clean::Command)).filter_map(|e| e.linux.as_ref().map(|l| l.0.clone())).collect();
            let cmd_listed = plan.entries.iter().any(|e| matches!(e.mode, Clean::Command));
            // emptying a Recycle Bin is permanent by nature; no choice to offer
            let bin_only = !win_listed.is_empty() && win_listed.iter().all(|&b| b);
            if bin_only {
                plan.permanent = true;
                ui.label(egui::RichText::new("Emptying the Recycle Bin is permanent.").font(font(11.5)).color(pal.text3));
                ui.add_space(4.0);
            } else if !win_listed.is_empty() {
                ui.add_enabled_ui(win_deletes > 0, |ui| {
                    ui.horizontal(|ui| {
                        if widgets::radio(ui, &pal, !plan.permanent, "Move to Recycle Bin", 13.0).clicked() {
                            plan.permanent = false;
                        }
                        ui.add_space(12.0);
                        if widgets::radio(ui, &pal, plan.permanent, "Delete permanently", 13.0).clicked() {
                            plan.permanent = true;
                        }
                    });
                });
                let hint = if plan.permanent {
                    "Space is freed right away; deleted files cannot be restored."
                } else {
                    "The space stays in use until the Recycle Bin is emptied. Folders with many small files (node_modules, target) recycle slowly."
                };
                ui.add(egui::Label::new(egui::RichText::new(hint).font(font(11.5)).color(pal.text3)).wrap());
                ui.add_space(4.0);
            }
            // distros something is deleted inside of: only those can be compacted
            let wsl_on: rustc_hash::FxHashSet<String> = on.iter().filter(|e| !matches!(e.mode, Clean::Command)).filter_map(|e| e.linux.as_ref().map(|l| l.0.clone())).collect();
            if !wsl_listed.is_empty() {
                modal_note(ui, &pal, Icon::Penguin, "Files inside WSL are deleted permanently. Windows gets the space back after the virtual disk is compacted.");
                for c in plan.compact.iter_mut().filter(|c| wsl_listed.contains(&c.distro)) {
                    let text = format!("Compact the {} disk afterwards (stops WSL and Docker Desktop, needs admin)", c.distro);
                    ui.add_enabled_ui(wsl_on.contains(&c.distro), |ui| widgets::check_row(ui, &pal, &mut c.on, &text, 12.5));
                }
            }
            let url_n = cmds.iter().filter(|c| c.shell == "url").count();
            if cmd_listed {
                let compacting = plan.compact.iter().any(|c| c.on && wsl_on.contains(&c.distro));
                let deletes = on.iter().any(|e| !matches!(e.mode, Clean::Command));
                let text = if cmd_n > 0 && url_n == cmd_n {
                    "Steam opens its uninstall dialog for each game and asks to confirm."
                } else if compacting {
                    "Commands, then the compaction, run one after another in one administrator PowerShell window."
                } else if deletes {
                    "Commands run after the deletions, in a terminal window per shell, so you can follow along."
                } else {
                    "Commands run in a terminal window per shell, so you can follow along."
                };
                modal_note(ui, &pal, Icon::Terminal, text);
            }
            if plan.entries.iter().any(|e| e.dup.is_some()) {
                let mut text = "Unticked copies stay. By default one copy of each stays, preferring one a cloud provider syncs, then one outside Downloads and Temp, then one on Windows rather than inside WSL, then the oldest.".to_string();
                if plan.entries.iter().any(|e| e.dup.as_ref().is_some_and(|d| !d.stays.is_empty())) {
                    text.push_str(" Copies shown without a tick are inside a duplicate folder, whose own set decides, cannot be deleted from here, or are listed above.");
                }
                modal_note(ui, &pal, Icon::Info, &text);
            }
            let mut blocked = false;
            // as ticked now (the list may have changed it this frame)
            let all_copies = every_copy_goes(&plan.entries);
            if let Some((_, name)) = all_copies.first() {
                let text = match all_copies.len() {
                    1 => format!("No copy of {name} would be left; untick the one to keep."),
                    k => format!("No copy of {name} or of {} more would be left; untick one copy of each to keep.", k - 1),
                };
                ui.add_space(4.0);
                ui.horizontal_top(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                    icons::paint(ui.painter(), r, Icon::Warning, pal.danger);
                    ui.add(egui::Label::new(egui::RichText::new(text).font(font_semi(12.0)).color(pal.danger)).wrap());
                });
                blocked = true;
            }
            if !dangers.is_empty() {
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(with_alpha(pal.danger, 0.10))
                    .stroke(Stroke::new(1.0, with_alpha(pal.danger, 0.5)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        for d in dangers.iter().take(4) {
                            ui.add(egui::Label::new(egui::RichText::new(format!("{d}.")).font(font_semi(12.5)).color(pal.danger)).wrap());
                        }
                        if dangers.len() > 4 {
                            ui.label(
                                egui::RichText::new(format!("And {} more marked \u{201c}system\u{201d} in the list.", dangers.len() - 4)).font(font_semi(12.5)).color(pal.danger),
                            );
                        }
                        ui.label(egui::RichText::new("Type DELETE to confirm.").font(font(12.0)).color(pal.text2));
                        ui.add(egui::TextEdit::singleline(&mut plan.typed).desired_width(140.0).hint_text("DELETE"));
                    });
                blocked |= plan.typed.trim() != "DELETE";
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if plan.running {
                    let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                    icons::spinner(ui.painter(), r, pal.accent, ui.input(|i| i.time));
                    ui.label(egui::RichText::new("Working…").font(font(13.0)).color(pal.text2));
                    return;
                }
                let bytes = win_bytes + wsl_bytes;
                let verb = match plan.kind {
                    PlanKind::Delete if !plan.permanent && win_deletes > 0 => "Move to Recycle Bin",
                    PlanKind::Delete => "Delete",
                    _ => "Clean",
                };
                let mut label = if bytes > 0 {
                    format!("{verb} {}", fmt::size(bytes))
                } else if cmd_n > 0 && url_n == cmd_n {
                    "Uninstall in Steam".to_string()
                } else if cmd_n > 0 {
                    "Run commands".to_string()
                } else {
                    verb.to_string()
                };
                if bytes > 0 && cmd_n > 0 {
                    label.push_str(&format!(" + {}", plural(cmd_n, "command", "commands")));
                }
                let bw = 120.0f32.max(label.len() as f32 * 7.6 + 40.0);
                ui.add_space((ui.available_width() - bw - 96.0).max(0.0));
                if widgets::button(ui, &pal, None, "Cancel", 0, true).clicked() {
                    close = true;
                }
                // red whenever something goes for good: inside WSL that is always the case
                let wsl_deletes = on.iter().any(|e| e.linux.is_some() && !matches!(e.mode, Clean::Command));
                let kind = if plan.permanent && win_deletes > 0 || !dangers.is_empty() || wsl_deletes { 2 } else { 1 };
                let enabled = !on.is_empty() && !blocked;
                if widgets::button(ui, &pal, Some(if plan.kind == PlanKind::Delete { Icon::Trash } else { Icon::Broom }), &label, kind, enabled).clicked() {
                    confirm = true;
                }
            });
        });
        if resp.should_close() && !self.plan.as_ref().map(|p| p.running).unwrap_or(false) {
            close = true;
        }
        if let Some(s) = copy_cmd {
            self.acts.push(Act::Copy(s));
        }
        if confirm {
            self.execute_plan();
        }
        if history {
            self.cleanlog.show(true);
        }
        // the places to look at again: now, or later from the status bar
        let places = self.plan.as_ref().filter(|p| p.done.is_some()).map(|p| p.rescan.clone()).unwrap_or_default();
        if rescan {
            self.rescan_from_dialog(&places);
            close = true;
        } else if close || follow.is_some() {
            self.offer_rescan(&places);
        }
        if close {
            self.plan = None;
        }
        if let Some(a) = follow {
            self.plan = None;
            self.acts.push(a);
        }
    }

    fn settings_modal(&mut self, ctx: &egui::Context) {
        use crate::cleanlog;
        let pal = self.pal;
        let mut close = false;
        let mut theme_changed = None;
        let mut rescan_insights = false;
        let (mut export_diag, mut open_history, mut open_data) = (false, false, false);
        // the latest cleanup, and why the history could not be read or written
        let offset = cleanlog::utc_offset();
        let last = self.cleanlog.runs().last().map(|r| {
            let size = if r.total() > 0 { format!(" · {}", fmt::size(r.total())) } else { String::new() };
            format!("Last cleanup: {} · {}{size}", cleanlog::when(r.started, offset), r.title)
        });
        let history_error = self.cleanlog.error.lock().clone();
        let data_dir = crate::platform::data_dir();
        // Explorer's menu entry as the registry has it, read once per opening
        let menu = self.shell_menu.get_or_insert_with(crate::shellmenu::state).clone();
        let other_account = self.instance.as_ref().is_some_and(|i| i.other_account());
        let mut menu_set = None;
        // the report of the tab on screen, named so the button says which one
        let mut report = None;
        let busy = self.report_busy;
        let (cur, tab) = (self.cur, &self.vols[self.cur]);
        let noun = tab.kind.noun();
        let short: String = if tab.name.chars().count() > 24 { tab.name.chars().take(23).chain(['…']).collect() } else { tab.name.clone() };
        let tab_report = format!("Export {noun} report ({short})");
        let tab_ready = tab.tree.is_some();
        // as tall as the window allows; the dialog grows to it (an area only grows
        // when its content overflows, which a scroll area never does by itself)
        let body_h = (ctx.content_rect().height() - 140.0).max(260.0);
        let modal = egui::Modal::new(egui::Id::unique("settings-modal"))
            .backdrop_color(Color32::from_black_alpha(if pal.dark { 140 } else { 80 }))
            .frame(egui::Frame::new().fill(pal.raised).stroke(Stroke::new(1.0, pal.border)).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(20)));
        let resp = modal.show(ctx, |ui| {
            // the WSL row and the scroll bar fit
            ui.set_width(580.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Settings").font(font_semi(18.0)).color(pal.text));
                ui.add_space(ui.available_width() - 30.0);
                if widgets::icon_button(ui, &pal, Icon::Close, "Close", 28.0).clicked() {
                    close = true;
                }
            });
            ui.add_space(8.0);
            egui::ScrollArea::vertical().id_salt("settings-body").max_height(body_h).min_scrolled_height(body_h).auto_shrink([false, true]).show(ui, |ui| {
                // room for the scroll bar on the right
                ui.set_max_width(ui.available_width() - 14.0);
                let s = &mut self.settings;
                section(ui, &pal, "Appearance");
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Theme").font(font(13.0)));
                    ui.add_space(20.0);
                    for (t, l) in [(ThemeChoice::System, "System"), (ThemeChoice::Dark, "Dark"), (ThemeChoice::Light, "Light")] {
                        if widgets::radio(ui, &pal, s.theme == t, l, 13.0).clicked() && s.theme != t {
                            s.theme = t;
                            theme_changed = Some(t);
                        }
                        ui.add_space(8.0);
                    }
                });
                widgets::check_row(ui, &pal, &mut s.show_free, "Show free space in the treemap", 13.0);
                section(ui, &pal, "Tree");
                ui.horizontal(|ui| {
                    widgets::check_row(ui, &pal, &mut s.tree_fold_dirs, "Fold folders smaller than", 13.0);
                    ui.add_enabled(s.tree_fold_dirs, egui::DragValue::new(&mut s.tree_fold_dir_mb).range(0.01..=1_000_000.0).speed(0.1).max_decimals(2).suffix(" MB"));
                });
                ui.horizontal(|ui| {
                    widgets::check_row(ui, &pal, &mut s.tree_fold_files, "Fold the files of a folder holding more than", 13.0);
                    ui.add_enabled(s.tree_fold_files, egui::DragValue::new(&mut s.tree_fold_files_over).range(1..=1_000_000).suffix(" files"));
                });
                ui.label(
                    egui::RichText::new("Folded items share one row per folder, \"N items\" with their total size, which opens like a folder. A selection inside opens it.")
                        .font(font(11.5))
                        .color(pal.text3),
                );
                section(ui, &pal, "Scanning");
                widgets::check_row(ui, &pal, &mut s.scan_on_start, "Scan all fixed drives on startup", 13.0);
                widgets::check_row(ui, &pal, &mut s.ask_admin, "Ask for administrator rights at startup (raw MFT scan, ~10× faster)", 13.0);
                widgets::check_row(ui, &pal, &mut s.wsl_auto, "Look inside running WSL distros automatically", 13.0);
                widgets::check_row(ui, &pal, &mut s.wsl_start_stopped, "Also start stopped distros to scan them", 13.0);
                if cfg!(windows) {
                    use strata_core::launch::MenuState;
                    section(ui, &pal, "Explorer");
                    let mut on = menu != MenuState::Off;
                    ui.add_enabled_ui(!other_account, |ui| {
                        if widgets::check_row(ui, &pal, &mut on, "Show \u{201c}Analyze with Strata\u{201d} in the right-click menu of folders, drives and virtual disks", 13.0).changed() {
                            menu_set = Some(on);
                        }
                    });
                    let hint = if other_account {
                        "Strata was given another account's administrator rights, so this is not your menu. Start Strata without them to change it."
                    } else {
                        "It opens a tab in the Strata window that is open; with none open, Strata starts and asks for administrator rights. \
                         Virtual disks are VHDX and VMDK files, which Strata looks inside without mounting them. \
                         Windows 11 lists the entry under \u{201c}Show more options\u{201d}, which Shift + right-click opens directly."
                    };
                    ui.add(egui::Label::new(egui::RichText::new(hint).font(font(11.5)).color(pal.text3)).wrap());
                    if let MenuState::Elsewhere(other) = &menu {
                        ui.add_space(2.0);
                        ui.add(egui::Label::new(egui::RichText::new(format!("The entry starts another copy of Strata: {other}")).font(font(11.5)).color(pal.review)).wrap());
                        if !other_account && widgets::button(ui, &pal, None, "Use this copy", 0, true).clicked() {
                            menu_set = Some(true);
                        }
                    }
                }
                section(ui, &pal, "Cleaning");
                widgets::check_row(ui, &pal, &mut s.permanent_default, "Deletes from the tree, treemap and search skip the Recycle Bin", 13.0);
                ui.label(
                    egui::RichText::new("Cleaning caches and temp files from Insights deletes permanently by default, since recycling them frees nothing.")
                        .font(font(11.5))
                        .color(pal.text3),
                );
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Hide insights smaller than").font(font(13.0)));
                    let r = ui
                        .add(egui::DragValue::new(&mut s.min_insight_mb).range(1..=10_000).suffix(" MB"))
                        .on_hover_text("Items smaller than this are hidden unless the small ones on their side of a card (Windows, each WSL distro) add up to it. Good to know cards always show in full.");
                    if r.changed() {
                        rescan_insights = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("WSL items in insights").font(font(13.0)));
                    ui.add_space(12.0);
                    for (m, l) in [(WslCards::Separate, "Separate cards per distro"), (WslCards::Merged, "Together with Windows items")] {
                        if widgets::radio(ui, &pal, s.wsl_cards == m, l, 13.0).clicked() && s.wsl_cards != m {
                            s.wsl_cards = m;
                            rescan_insights = true;
                        }
                        ui.add_space(8.0);
                    }
                });
                if !s.excluded.is_empty() {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(format!("Excluded from insights · {}", s.excluded.len())).font(font_semi(12.5)).color(pal.text2));
                    let mut remove = None;
                    // bulk exclusions make long lists: only the rows in view are laid out
                    let row_h = 22.0;
                    egui::ScrollArea::vertical().id_salt("excluded").max_height(180.0).auto_shrink([false, true]).show_rows(ui, row_h, s.excluded.len(), |ui, range| {
                        for i in range {
                            let e = &s.excluded[i];
                            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::hover());
                            // Remove stays in reach; a long path gives up its middle
                            let mut row = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::right_to_left(egui::Align::Center)));
                            if row.small_button("Remove").clicked() {
                                remove = Some(i);
                            }
                            let f = font_mono(12.0);
                            let shown = widgets::middle_ellipsis(&row, e, &f, row.available_width() - 8.0);
                            let cut = shown != *e;
                            row.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                let l = ui.label(egui::RichText::new(shown).font(f).color(pal.text2));
                                if cut {
                                    l.on_hover_text(e);
                                }
                            });
                        }
                    });
                    if let Some(i) = remove {
                        s.excluded.remove(i);
                        rescan_insights = true;
                    }
                }
                section(ui, &pal, "Diagnostics");
                ui.horizontal(|ui| {
                    if widgets::button(ui, &pal, Some(Icon::Download), "Export diagnostics", 0, true).on_hover_text(cleanlog::DIAG_TIP).clicked() {
                        export_diag = true;
                    }
                    if widgets::button(ui, &pal, Some(Icon::History), "Cleanup history…", 0, true).clicked() {
                        open_history = true;
                    }
                    if widgets::button(ui, &pal, Some(Icon::Folder), "Open data folder", 0, true).on_hover_text(data_dir.display().to_string()).clicked() {
                        open_data = true;
                    }
                });
                ui.add_space(4.0);
                // no runs because the file could not be read is not "none yet"
                if let Some(l) = last.as_deref().or(history_error.is_none().then_some("No cleanups recorded yet.")) {
                    ui.label(egui::RichText::new(l).font(font(12.0)).color(pal.text3));
                }
                if let Some(e) = &history_error {
                    ui.add(egui::Label::new(egui::RichText::new(e).font(font(11.5)).color(pal.review)).wrap());
                }
                ui.add_space(6.0);
                let why = if busy { "A report is being written" } else { "Scan it first" };
                ui.horizontal(|ui| {
                    let tip = "Saves a JSON inventory of every scanned drive, with Windows, WSL and Docker details and the cache folders moved by environment variables. \
                               Sizes, folder names, file name patterns and paths only.";
                    if widgets::button(ui, &pal, Some(Icon::Layers), "Export system report", 0, !busy).on_hover_text(if busy { why } else { tip }).clicked() {
                        report = Some(crate::report::ReportScope::System);
                    }
                    let ok = tab_ready && !busy;
                    let tip = if ok { crate::report::tip(noun) } else { why.to_string() };
                    let icon = match tab.kind {
                        VolKind::Folder => Icon::Folder,
                        VolKind::Image => Icon::Disk,
                        _ => Icon::Drive,
                    };
                    if widgets::button(ui, &pal, Some(icon), &tab_report, 0, ok).on_hover_text(tip).clicked() {
                        report = Some(crate::report::ReportScope::Drive(cur));
                    }
                });
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(
                            "Reports list file types by extension, which of Strata's rules matched, and the large folders and frequent folder names \
                             Strata cannot identify yet, with file name patterns, ages and sizes. Sizes, folder names, file name patterns and paths only, never file contents. A folder's report is in its right-click menu.",
                        )
                        .font(font(11.5))
                        .color(pal.text3),
                    )
                    .wrap(),
                );
                widgets::check_row(ui, &pal, &mut s.anonymize_reports, "Replace user names and account SIDs in reports, diagnostics and crash reports", 13.0);
                crate::crash::anonymize(s.anonymize_reports);
                section(ui, &pal, "About");
                ui.label(egui::RichText::new(format!("Strata {} · fonts: {} / {}", env!("CARGO_PKG_VERSION"), self.fonts.ui, self.fonts.mono)).font(font(12.0)).color(pal.text3));
                ui.label(egui::RichText::new(format!("Data: {}", data_dir.display())).font(font(12.0)).color(pal.text3));
                ui.label(
                    egui::RichText::new(format!(
                        "WSL helper: {} embedded · {}",
                        fmt::size(crate::platform::HELPER.len() as u64),
                        if self.elevated { "running as administrator" } else { "standard user" }
                    ))
                    .font(font(12.0))
                    .color(pal.text3),
                );
            });
        });
        if resp.should_close() {
            close = true;
        }
        if let Some(t) = theme_changed {
            let dark = match t {
                ThemeChoice::Dark => true,
                ThemeChoice::Light => false,
                ThemeChoice::System => crate::platform::prefers_dark().unwrap_or(true),
            };
            self.set_dark(dark);
        }
        if rescan_insights {
            for i in 0..self.vols.len() {
                if self.vols[i].tree.is_some() {
                    self.run_analysis(i);
                }
            }
        }
        if export_diag {
            self.export_diagnostics();
        }
        if let Some(on) = menu_set {
            if let Err(e) = if on { crate::shellmenu::register() } else { crate::shellmenu::unregister() } {
                self.toast(format!("Explorer's menu was not changed: {e}"), false);
            }
            self.shell_menu = Some(crate::shellmenu::state());
        }
        if let Some(r) = report {
            self.start_report(r);
        }
        if open_data {
            // there before anything was saved too; real in demo mode as well
            match std::fs::create_dir_all(&data_dir) {
                Ok(()) => crate::platform::open_path(&data_dir.to_string_lossy()),
                Err(e) => self.toast(format!("Could not open the data folder: {e}"), false),
            }
        }
        if open_history {
            // in place of Settings, which come back when it closes (a modal over a modal goes under)
            close = true;
            self.cleanlog.show(false);
            self.cleanlog.from_settings = true;
        }
        if close {
            self.show_settings = false;
            self.shell_menu = None;
            self.settings.save();
        }
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Progress of a running cleanup with its Cancel button.
fn progress_view(ui: &mut egui::Ui, pal: &crate::theme::Pal, p: &crate::cleanup::CleanProgress) {
    use crate::cleanup::Phase;
    use std::sync::atomic::Ordering::Relaxed;
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    let stopping = p.stopped();
    let (items, items_total) = (p.items.load(Relaxed), p.items_total.load(Relaxed));
    let (bytes, bytes_total) = (p.bytes_done(), p.bytes_total.load(Relaxed));
    let phase = match p.phase() {
        _ if stopping => "Stopping…",
        Phase::Preparing => "Preparing…",
        Phase::Deleting => "Deleting…",
        Phase::Commands => "Starting commands…",
        Phase::Compacting => "Starting the compaction…",
        Phase::Measuring => "Measuring before the commands…",
    };
    ui.label(egui::RichText::new(phase).font(font_semi(15.0)).color(pal.text));
    ui.add_space(10.0);
    let frac = |a: u64, b: u64| if b > 0 { a as f32 / b as f32 } else { 0.0 };
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
    widgets::bar(ui.painter(), r, if bytes_total > 0 { frac(bytes, bytes_total) } else { frac(items, items_total) }, if stopping { pal.text3 } else { pal.accent }, pal.bar_bg);
    ui.add_space(3.0);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 3.0), Sense::hover());
    widgets::bar(ui.painter(), r, frac(items, items_total), with_alpha(pal.accent, 0.55), with_alpha(pal.bar_bg, 0.5));
    ui.add_space(4.0);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover());
    if bytes_total > 0 {
        ui.painter().text(r.left_center(), Align2::LEFT_CENTER, format!("{} of {}", fmt::size(bytes), fmt::size(bytes_total)), font_semi(12.5), pal.text2);
    }
    if items_total > 0 {
        ui.painter().text(r.right_center(), Align2::RIGHT_CENTER, format!("{} of {} files and folders", fmt::count(items), fmt::count(items_total)), font(12.5), pal.text2);
    }
    ui.add_space(8.0);
    let current = p.current.lock().clone();
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover());
    if !current.is_empty() {
        icons::paint(ui.painter(), Rect::from_min_size(r.min, vec2(14.0, 14.0)), Icon::Trash, pal.text3);
        // a permanent item begins as those under way near their end: small ones go several at a time
        let more = match p.under_way.load(Relaxed) {
            0 | 1 => String::new(),
            n => format!(" and {} more", fmt::count(n - 1)),
        };
        let more_w = if more.is_empty() { 0.0 } else { ui.fonts_mut(|f| f.layout_no_wrap(more.clone(), font(11.5), Color32::PLACEHOLDER).size().x) };
        let short = widgets::middle_ellipsis(ui, &current, &font(11.5), r.width() - 22.0 - more_w);
        ui.painter().text(pos2(r.min.x + 22.0, r.center().y), Align2::LEFT_CENTER, short + &more, font(11.5), pal.text3);
    }
    ui.add_space(4.0);
    // a rough rate and time left once there is something to go by
    let secs = p.started.elapsed().as_secs_f64();
    let mut line = vec![format!("{} elapsed", clock(secs))];
    if secs > 1.5 && bytes > 0 && bytes < bytes_total && !stopping {
        let rate = bytes as f64 / secs;
        line.push(format!("{}/s", fmt::size(rate as u64)));
        let left = (bytes_total - bytes) as f64 / rate;
        line.push(if left < 1.0 { "almost done".into() } else { format!("about {} left", clock(left)) });
    }
    ui.label(egui::RichText::new(line.join(" · ")).font(font(11.5)).color(pal.text3));
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.add_space((ui.available_width() - 110.0).max(0.0));
        if stopping {
            let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
            icons::spinner(ui.painter(), r, pal.text3, ui.input(|i| i.time));
            ui.label(egui::RichText::new("Stopping…").font(font(13.0)).color(pal.text2));
        } else if widgets::button(ui, pal, None, "Cancel", 0, true)
            .on_hover_text(
                "Starts nothing new: no more deletions, commands or compaction. Items not begun stay whole; those being deleted (one big item, or \
             several small ones) stop part-way and keep the rest. Still finishing: the files on their way out, the batch moving to the Recycle Bin \
             (a big folder goes alone), and inside WSL the current item and at most one more.",
            )
            .clicked()
        {
            p.cancel.store(true, Relaxed);
        }
    });
}

/// "0:07", "12:30", "1:02:03".
fn clock(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// The color of a line about a run's commands.
fn tone_color(pal: &crate::theme::Pal, tone: crate::cleanlog::Tone) -> Color32 {
    match tone {
        crate::cleanlog::Tone::Plain => pal.text3,
        crate::cleanlog::Tone::Good => pal.safe,
        crate::cleanlog::Tone::Bad => pal.review,
    }
}

/// A row that ticks or unticks a set of entries: a three-state checkbox, its
/// label and "ticked of total · bytes ticked for deletion". True when clicked.
fn tick_row(ui: &mut egui::Ui, pal: &crate::theme::Pal, label: &str, (on, total, bytes, cmd): (usize, usize, u64, u64), f: egui::FontId, color: Color32) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, CornerRadius::same(5), pal.hover);
    }
    let cb = Rect::from_min_size(pos2(r.min.x + 4.0, r.center().y - 9.0), vec2(18.0, 18.0));
    if on > 0 && on < total {
        let b = Rect::from_center_size(cb.center(), vec2(16.0, 16.0));
        ui.painter().rect_filled(b, CornerRadius::same(4), pal.accent);
        ui.painter().hline(b.x_range().shrink(4.0), b.center().y, Stroke::new(1.8, pal.accent_text));
    } else {
        widgets::check(ui, pal, on > 0, cb, resp.hovered());
    }
    let mut stat = format!("{on} of {total}");
    match (bytes, cmd) {
        (0, 0) => {}
        (b, 0) => stat.push_str(&format!(" · {}", fmt::size(b))),
        (0, c) => stat.push_str(&format!(" · up to {} via commands", fmt::size(c))),
        (b, c) => stat.push_str(&format!(" · {} + up to {} via commands", fmt::size(b), fmt::size(c))),
    }
    let sr = ui.painter().text(pos2(r.max.x - 6.0, r.center().y), Align2::RIGHT_CENTER, stat, font(11.5), pal.text3);
    widgets::text_trunc(ui, pos2(r.min.x + 30.0, r.center().y), Align2::LEFT_CENTER, label, f, color, sr.min.x - r.min.x - 42.0);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// The line over the copies of one duplicate in the clean dialog: its name,
/// count and size, and a warning while no copy would be left.
fn set_header(ui: &mut egui::Ui, pal: &crate::theme::Pal, d: &DupRef, none_left: bool) {
    ui.add_space(2.0);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let y = r.center().y;
    let mut right = r.max.x - 6.0;
    if none_left {
        right = ui.painter().text(pos2(right, y), Align2::RIGHT_CENTER, "no copy left", font_semi(11.0), pal.danger).min.x - 12.0;
    }
    let rest = format!("  ·  {}  ·  {} each", d.head, fmt::size(d.each));
    let rest_w = ui.fonts_mut(|f| f.layout_no_wrap(rest.clone(), font(11.5), Color32::PLACEHOLDER)).size().x;
    let x = r.min.x + 8.0;
    let name = widgets::text_trunc(ui, pos2(x, y), Align2::LEFT_CENTER, &d.name, font_semi(12.0), pal.text2, (right - x - rest_w).max(80.0));
    widgets::text_trunc(ui, pos2(name.max.x, y), Align2::LEFT_CENTER, &rest, font(11.5), pal.text3, (right - name.max.x).max(0.0));
}

/// The copies of a duplicate a plan does not list to tick, under the ones it
/// does: where each is and why it has no tick. `left` says whether the plan
/// leaves it (a ticked folder around it takes it along).
fn stay_rows(ui: &mut egui::Ui, pal: &crate::theme::Pal, stays: &[DupStay], left: impl Fn(&[u32]) -> bool) {
    for s in stays {
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
        let (tag, col) = match (left(&s.up), s.listed) {
            (true, _) => ("stays", pal.safe),
            (false, true) => ("ticked above", pal.danger),
            (false, false) => ("in a ticked folder", pal.danger),
        };
        icons::paint(ui.painter(), Rect::from_min_size(pos2(r.min.x + 5.0, r.center().y - 8.0), vec2(16.0, 16.0)), Icon::Shield, col);
        if s.linux {
            icons::paint(ui.painter(), Rect::from_min_size(pos2(r.min.x + 30.0, r.min.y + 9.0), vec2(16.0, 16.0)), Icon::Penguin, pal.text3);
        }
        let tx = r.min.x + 54.0;
        let tw = r.width() - 150.0;
        let label = widgets::middle_ellipsis(ui, &s.label, &font(12.5), tw);
        ui.painter().text(pos2(tx, r.min.y + 3.0), Align2::LEFT_TOP, label, font(12.5), pal.text3);
        let sub = widgets::middle_ellipsis(ui, &format!("{} · {}", s.why, s.detail), &font(11.0), tw);
        ui.painter().text(pos2(tx, r.min.y + 20.0), Align2::LEFT_TOP, sub, font(11.0), pal.text3);
        ui.painter().text(pos2(r.max.x - 6.0, r.min.y + 4.0), Align2::RIGHT_TOP, fmt::size(s.bytes), font_semi(12.5), pal.text3);
        ui.painter().text(pos2(r.max.x - 6.0, r.min.y + 21.0), Align2::RIGHT_TOP, tag, font(10.5), col);
        match &s.reason {
            Some(why) => resp.on_hover_text(format!("{}\n{why}", s.path)),
            None => resp.on_hover_text(&s.path),
        };
    }
}

fn modal_note(ui: &mut egui::Ui, pal: &crate::theme::Pal, icon: Icon, text: &str) {
    ui.horizontal_top(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
        icons::paint(ui.painter(), r, icon, pal.text3);
        ui.add(egui::Label::new(egui::RichText::new(text).font(font(11.5)).color(pal.text3)).wrap());
    });
}

fn section(ui: &mut egui::Ui, pal: &crate::theme::Pal, title: &str) {
    ui.add_space(12.0);
    ui.label(egui::RichText::new(title.to_uppercase()).font(font_semi(11.5)).color(pal.text3));
    let r = ui.available_rect_before_wrap();
    ui.painter().hline(r.x_range(), r.min.y + 1.0, Stroke::new(1.0, with_alpha(pal.border, 0.6)));
    ui.add_space(6.0);
}
