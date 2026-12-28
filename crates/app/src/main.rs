#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod bench;
mod carry;
mod cleanlog;
mod cleanup;
mod cmdrun;
mod crash;
#[cfg(windows)]
mod dialogs;
mod fold;
mod follow;
mod icons;
mod instance;
mod platform;
mod report;
mod rescan;
mod shellmenu;
mod state;
mod theme;
mod treemap;
mod view_center;
mod view_modals;
mod view_side;
mod widgets;

use std::sync::Arc;

fn main() {
    crash::install();
    let raw: Vec<String> = std::env::args().collect();
    let has_raw = |f: &str| raw.iter().any(|a| a == f);
    if has_raw("--bench") || has_raw("--bench-demo") || has_raw("--bench-delete") {
        bench::run(&raw);
        return;
    }
    // Explorer's `"C:\"` arrives as `C:"`
    let args = strata_core::launch::repair_args(&raw[1.min(raw.len())..]);
    let has = |f: &str| args.iter().any(|a| a == f);
    if has("--register-shell") || has("--unregister-shell") {
        shellmenu::cli(has("--register-shell"));
        return;
    }
    crash::arm(strata_core::launch::flag_value(&args, "--crash-test"));
    let demo = has("--demo");
    let mut settings = state::Settings::load();
    let items = instance::items(&args);
    // the demo is a window of its own: it scans nothing a start could ask for
    let inst = if demo {
        None
    } else {
        match instance::start(&args, &items, &mut settings) {
            instance::Started::Exit => return,
            instance::Started::Run(i) => i,
        }
    };
    if inst.as_ref().is_some_and(|i| !i.other_account()) {
        shellmenu::repair();
    }
    let scan_paths: Vec<String> = items.iter().map(instance::place).collect();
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
    let flags: Vec<String> = args.iter().filter(|a| strata_core::launch::is_flag(a)).cloned().collect();
    crash::begin(settings.anonymize_reports);
    let run = crash::caught(|| {
        eframe::run_native("Strata", opts, Box::new(move |cc| Ok(Box::new(app::StrataApp::new(cc, app::Opts { demo, scan_paths, no_autoscan, instance: inst, flags })))))
    });
    match run {
        Ok(Ok(())) => crash::finish(),
        Ok(Err(e)) => {
            // its own text lists every property asked for
            let why = if let eframe::Error::NoGlutinConfigs(_, e) = &e { format!("No suitable OpenGL configuration was found: {e}") } else { e.to_string() };
            crash::start_failed(&why, false);
            std::process::exit(1);
        }
        // the next start tells of it, unless that would end the same way
        Err(why) => {
            if !crash::is_window_up() {
                crash::start_failed(&why, true);
            }
            std::process::exit(101);
        }
    }
}
