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
            let rows: [(&str, &str); 19] = [
                ("F5", "rescan the drive (and look inside WSL again)"),
                ("Ctrl+F", "search; Enter jumps to the first match"),
                ("↑ ↓  PgUp PgDn  Home End", "move in the tree or search results"),
                ("→ ←", "expand / collapse, go to parent"),
                ("Numpad *", "expand all folders within the selected one"),
                ("Enter, double-click (tree)", "zoom the treemap into the folder"),
                ("Backspace", "zoom out one level"),
                ("Alt+← Alt+→, mouse back/forward", "back / forward"),
                ("Ctrl+click, Shift+click", "select several items"),
                ("Del, Shift+Del", "move to Recycle Bin / delete permanently"),
                ("Ctrl+C", "copy the path"),
                ("Ctrl+B", "show or hide the insights panel"),
                ("Esc", "clear search, type filter or selection"),
                ("Click (treemap)", "select; click again to go one level deeper"),
                ("Double-click (treemap)", "select the item under the pointer"),
                ("Wheel (treemap)", "zoom in / out"),
                ("Right-click", "Explorer, terminal, WSL shell, copy, delete"),
                ("Drop a folder", "scan just that folder"),
                ("F1", "this list"),
            ];
            let max_h = (ctx.content_rect().height() - 140.0).max(160.0);
            egui::ScrollArea::vertical().max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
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
        let mut follow: Option<Act> = None;
        let screen_h = ctx.content_rect().height();
        let modal = egui::Modal::new(egui::Id::unique("clean-modal"))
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
                let headline = if total > 0 {
                    format!("Cleaned {}", fmt::size(total))
                } else if done.commands > 0 {
                    if demo {
                        "Demo: nothing was run".to_string()
                    } else {
                        "Started".to_string()
                    }
                } else {
                    // hard links and empty files go without freeing bytes
                    match done.removed.iter().filter(|r| r.dest != Dest::Gone).count() {
                        0 => "Nothing was removed".to_string(),
                        n => format!("Removed {}", fmt::count_of(n as u64, "item", "items")),
                    }
                };
                let ok = done.errors.is_empty();
                ui.label(egui::RichText::new(headline).font(font_semi(22.0)).color(if ok { pal.safe } else { pal.text }));
                ui.add_space(4.0);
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
                                on: true,
                                danger: None,
                            };
                            follow = Some(Act::Clean(CleanPlan::new("Empty the Recycle Bin".into(), PlanKind::Delete, vec![e], true)));
                        }
                    }
                    ui.add_space(4.0);
                }
                for (d, b) in &done.wsl {
                    if done.compacting.contains(d) {
                        modal_note(
                            ui,
                            &pal,
                            Icon::Penguin,
                            &format!("{} freed inside {d}. The disk is being compacted in a terminal window; rescan (F5) when it finishes.", fmt::size(*b)),
                        );
                    } else {
                        modal_note(ui, &pal, Icon::Penguin, &format!("{} freed inside {d}. Windows gets this space back once the virtual disk is compacted.", fmt::size(*b)));
                        if let Some(wd) = self.distros.iter().find(|x| &x.name == d && !x.vhdx.is_empty() && x.sparse != Some(true)) {
                            if widgets::button(ui, &pal, Some(Icon::Disk), &format!("Compact {d}…"), 0, true).clicked() {
                                follow = Some(Act::RunCmd(
                                    format!("Compact the {d} disk"),
                                    strata_core::insights::Cmd { text: strata_core::insights::compact_script(d, &wd.vhdx), shell: "powershell".into(), admin: true },
                                ));
                            }
                        }
                    }
                    ui.add_space(4.0);
                }
                if done.commands > 0 && !demo {
                    modal_note(
                        ui,
                        &pal,
                        Icon::Terminal,
                        &format!(
                            "{} command{} running in a terminal window. Rescan (F5) when {} finish{}.",
                            done.commands,
                            if done.commands == 1 { " is" } else { "s are" },
                            if done.commands == 1 { "it" } else { "they" },
                            if done.commands == 1 { "es" } else { "" }
                        ),
                    );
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
                    if widgets::button(ui, &pal, None, "Cancel", 0, true).clicked() {
                        close = true;
                    }
                    if widgets::button(ui, &pal, Some(Icon::Copy), "Copy", 0, true).clicked() {
                        ui.ctx().copy_text(c.text.clone());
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
            // ---------------- deletions and commands
            if !plan.running && plan.done.is_none() {
                // biggest groups first; inside a group deletions before commands, biggest first
                let mut gt: rustc_hash::FxHashMap<String, u64> = rustc_hash::FxHashMap::default();
                for e in &plan.entries {
                    *gt.entry(e.group.clone()).or_default() += e.bytes;
                }
                plan.entries.sort_by(|a, b| {
                    gt[&b.group]
                        .cmp(&gt[&a.group])
                        .then(a.group.cmp(&b.group))
                        .then(matches!(a.mode, Clean::Command).cmp(&matches!(b.mode, Clean::Command)))
                        .then(b.bytes.cmp(&a.bytes))
                });
            }
            let on: Vec<CleanEntry> = plan.entries.iter().filter(|e| e.on).cloned().collect();
            let win_bytes: u64 = on.iter().filter(|e| e.linux.is_none() && !matches!(e.mode, Clean::Command)).map(|e| e.bytes).sum();
            let wsl_bytes: u64 = on.iter().filter(|e| e.linux.is_some() && !matches!(e.mode, Clean::Command)).map(|e| e.bytes).sum();
            let cmd_n = on.iter().filter(|e| matches!(e.mode, Clean::Command)).count();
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
            let list_h = (screen_h * 0.42).clamp(160.0, 460.0);
            egui::Frame::new().fill(pal.card).stroke(Stroke::new(1.0, pal.border_soft)).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(6)).show(ui, |ui| {
                egui::ScrollArea::vertical().max_height(list_h).auto_shrink([false, true]).show(ui, |ui| {
                    let mut last_group: Option<String> = None;
                    let running = plan.running;
                    for e in plan.entries.iter_mut() {
                        if !e.group.is_empty() && last_group.as_deref() != Some(e.group.as_str()) {
                            ui.add_space(4.0);
                            ui.label(egui::RichText::new(e.group.to_uppercase()).font(font_semi(10.5)).color(pal.text3));
                            last_group = Some(e.group.clone());
                        }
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
                        widgets::text_trunc(ui, pos2(tx, r.min.y + 3.0), Align2::LEFT_TOP, &e.label, font(12.5), if e.on { pal.text } else { pal.text3 }, tw);
                        let sub = match (&e.mode, &e.cmd) {
                            (Clean::Command, Some(c)) => c.text.clone(),
                            (Clean::Contents, _) => format!("contents of {}", e.path),
                            (Clean::OlderThan(d), _) => format!("items older than {d} days in {}", e.path),
                            _ => e.path.clone(),
                        };
                        let short = widgets::middle_ellipsis(ui, &sub, &font(11.0), tw);
                        ui.painter().text(pos2(tx, r.min.y + 20.0), Align2::LEFT_TOP, short, font(11.0), pal.text3);
                        if !matches!(e.mode, Clean::Command) || e.bytes > 0 {
                            ui.painter().text(pos2(r.max.x - 6.0, r.min.y + 4.0), Align2::RIGHT_TOP, fmt::size(e.bytes), font_semi(12.5), if e.on { pal.text } else { pal.text3 });
                        }
                        let tag = if e.danger.is_some() {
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
                    }
                });
            });
            ui.add_space(12.0);
            // emptying a Recycle Bin is permanent by nature; no choice to offer
            let bin_only =
                win_deletes > 0 && on.iter().filter(|e| e.linux.is_none() && !matches!(e.mode, Clean::Command)).all(|e| e.path.to_ascii_lowercase().contains("\\$recycle.bin"));
            if bin_only {
                plan.permanent = true;
                ui.label(egui::RichText::new("Emptying the Recycle Bin is permanent.").font(font(11.5)).color(pal.text3));
                ui.add_space(4.0);
            } else if win_deletes > 0 {
                ui.horizontal(|ui| {
                    if widgets::radio(ui, &pal, !plan.permanent, "Move to Recycle Bin", 13.0).clicked() {
                        plan.permanent = false;
                    }
                    ui.add_space(12.0);
                    if widgets::radio(ui, &pal, plan.permanent, "Delete permanently", 13.0).clicked() {
                        plan.permanent = true;
                    }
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
            if wsl_bytes > 0 {
                modal_note(ui, &pal, Icon::Penguin, "Files inside WSL are deleted permanently. Windows gets the space back after the virtual disk is compacted.");
                for c in plan.compact.iter_mut().filter(|c| wsl_on.contains(&c.distro)) {
                    widgets::check_row(ui, &pal, &mut c.on, &format!("Compact the {} disk afterwards (stops WSL and Docker Desktop, needs admin)", c.distro), 12.5);
                }
            }
            let url_n = on.iter().filter(|e| matches!(e.mode, Clean::Command) && e.cmd.as_ref().is_some_and(|c| c.shell == "url")).count();
            if cmd_n > 0 {
                let compacting = plan.compact.iter().any(|c| c.on && wsl_on.contains(&c.distro));
                let deletes = on.iter().any(|e| !matches!(e.mode, Clean::Command));
                let text = if url_n == cmd_n {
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
            let mut blocked = false;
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
                        ui.label(egui::RichText::new("Type DELETE to confirm.").font(font(12.0)).color(pal.text2));
                        ui.add(egui::TextEdit::singleline(&mut plan.typed).desired_width(140.0).hint_text("DELETE"));
                    });
                blocked = plan.typed.trim() != "DELETE";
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
                let kind = if plan.permanent && win_deletes > 0 || !dangers.is_empty() || (plan.kind == PlanKind::Delete && wsl_bytes > 0) { 2 } else { 1 };
                let enabled = !on.is_empty() && !blocked;
                if widgets::button(ui, &pal, Some(if plan.kind == PlanKind::Delete { Icon::Trash } else { Icon::Broom }), &label, kind, enabled).clicked() {
                    confirm = true;
                }
            });
        });
        if resp.should_close() && !self.plan.as_ref().map(|p| p.running).unwrap_or(false) {
            close = true;
        }
        if confirm {
            self.execute_plan();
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
        let pal = self.pal;
        let mut close = false;
        let mut theme_changed = None;
        let mut rescan_insights = false;
        let modal = egui::Modal::new(egui::Id::unique("settings-modal"))
            .backdrop_color(Color32::from_black_alpha(if pal.dark { 140 } else { 80 }))
            .frame(egui::Frame::new().fill(pal.raised).stroke(Stroke::new(1.0, pal.border)).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(20)));
        let resp = modal.show(ctx, |ui| {
            ui.set_width(520.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Settings").font(font_semi(18.0)).color(pal.text));
                ui.add_space(ui.available_width() - 30.0);
                if widgets::icon_button(ui, &pal, Icon::Close, "Close", 28.0).clicked() {
                    close = true;
                }
            });
            ui.add_space(8.0);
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
            section(ui, &pal, "Scanning");
            widgets::check_row(ui, &pal, &mut s.scan_on_start, "Scan all fixed drives on startup", 13.0);
            widgets::check_row(ui, &pal, &mut s.ask_admin, "Ask for administrator rights at startup (raw MFT scan, ~10× faster)", 13.0);
            widgets::check_row(ui, &pal, &mut s.wsl_auto, "Look inside running WSL distros automatically", 13.0);
            widgets::check_row(ui, &pal, &mut s.wsl_start_stopped, "Also start stopped distros to scan them", 13.0);
            section(ui, &pal, "Cleaning");
            widgets::check_row(ui, &pal, &mut s.permanent_default, "Deletes from the tree, treemap and search skip the Recycle Bin", 13.0);
            ui.label(
                egui::RichText::new("Cleaning caches and temp files from Insights deletes permanently by default, since recycling them frees nothing.")
                    .font(font(11.5))
                    .color(pal.text3),
            );
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Hide insights smaller than").font(font(13.0)));
                let r = ui.add(egui::DragValue::new(&mut s.min_insight_mb).range(1..=10_000).suffix(" MB"));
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
                ui.label(egui::RichText::new("Excluded from insights").font(font_semi(12.5)).color(pal.text2));
                let mut remove = None;
                for (i, e) in s.excluded.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(e).font(font_mono(12.0)).color(pal.text2));
                        if ui.small_button("Remove").clicked() {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    s.excluded.remove(i);
                    rescan_insights = true;
                }
            }
            section(ui, &pal, "About");
            ui.label(egui::RichText::new(format!("Strata {} · fonts: {} / {}", env!("CARGO_PKG_VERSION"), self.fonts.ui, self.fonts.mono)).font(font(12.0)).color(pal.text3));
            ui.label(egui::RichText::new(format!("Data: {}", crate::platform::data_dir().display())).font(font(12.0)).color(pal.text3));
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
        if close {
            self.show_settings = false;
            self.settings.save();
        }
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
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
