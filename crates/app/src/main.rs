#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod bench;
mod carry;
mod cleanlog;
mod cleanup;
#[cfg(windows)]
mod dialogs;
mod fold;
mod icons;
mod platform;
mod report;
mod rescan;
mod state;
mod theme;
mod treemap;
mod view_center;
mod view_modals;
mod view_side;
mod widgets;

use std::sync::Arc;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    if has("--bench") || has("--bench-demo") || has("--bench-delete") {
        bench::run(&args);
        return Ok(());
    }
    let demo = has("--demo");
    let mut settings = state::Settings::load();
    if cfg!(windows) && !demo && !has("--elevated") && !has("--no-elevate") && settings.ask_admin && !settings.admin_declined && !platform::is_elevated() {
        if platform::relaunch_elevated() {
            return Ok(());
        }
        // declined: don't ask at every start; the status bar offers it again
        settings.admin_declined = true;
        settings.save();
    }
    let scan_paths: Vec<String> = args.iter().skip(1).filter(|a| !a.starts_with("--")).cloned().collect();
    let icon = egui::IconData { rgba: include_bytes!("../assets/icon-64.rgba").to_vec(), width: 64, height: 64 };
    let mut vp = egui::ViewportBuilder::default()
        .with_title("Strata")
        .with_app_id("Strata")
        .with_inner_size([1480.0, 920.0])
        .with_min_inner_size([760.0, 520.0])
        .with_drag_and_drop(true)
        .with_icon(Arc::new(icon));
    if let Some([x, y, w, h]) = settings.window {
        if w >= 760.0 && h >= 520.0 && x > -10_000.0 && y > -10_000.0 {
            vp = vp.with_position([x, y]).with_inner_size([w, h]);
        }
    }
    let opts = eframe::NativeOptions { viewport: vp, renderer: eframe::Renderer::Glow, ..Default::default() };
    let no_autoscan = has("--no-scan");
    eframe::run_native("Strata", opts, Box::new(move |cc| Ok(Box::new(app::StrataApp::new(cc, app::Opts { demo, scan_paths, no_autoscan })))))
}
