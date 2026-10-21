//! Command-line benchmark: `strata --bench C:` or `strata --bench-demo`.

use std::time::Instant;
use strata_core::tree::Tree;
use strata_core::{fmt, insights, inventory};

pub fn run(args: &[String]) {
    crate::platform::attach_console();
    let target = args.iter().skip_while(|a| *a != "--bench").nth(1).cloned();
    if args.iter().any(|a| a == "--bench-demo") {
        let t0 = Instant::now();
        let (t, env) = strata_core::demo::build(42);
        println!("demo tree: {} nodes in {:?}", t.nodes.len(), t0.elapsed());
        let a = insights::analyze(&t, &env);
        println!("insights: {} in {} ms", a.insights.len(), a.ms);
        report(&t, &env);
        return;
    }
    let drives = crate::platform::drives();
    let elevated = crate::platform::is_elevated();
    for d in drives {
        if let Some(tg) = &target {
            if !d.name().eq_ignore_ascii_case(tg.trim_end_matches('\\')) {
                continue;
            }
        } else if d.kind != crate::platform::DriveKind::Fixed {
            continue;
        }
        let prog = strata_core::walk::Progress::default();
        let t0 = Instant::now();
        match crate::platform::scan_drive(&d, elevated, &prog) {
            Ok(t) => {
                let dt = t0.elapsed();
                let r = t.node(t.root);
                println!(
                    "{} {} {:?}: {} files, {} used, {} records, {} read, {:?} total (scan {} ms)",
                    d.name(),
                    d.fs,
                    t.info.method,
                    fmt::count(r.files as u64),
                    fmt::size(t.used()),
                    fmt::count(t.info.records),
                    fmt::size(t.info.bytes_read),
                    dt,
                    t.info.scan_ms
                );
                let env = insights::Env {
                    now: fmt::now_minutes(),
                    min_bytes: 64 << 20,
                    ram_bytes: crate::platform::ram_bytes(),
                    user: crate::platform::user_name(),
                    wsl: crate::platform::wsl_distros(),
                    large_file: 1 << 30,
                    ..Default::default()
                };
                let a = insights::analyze(&t, &env);
                println!("  insights: {} in {} ms", a.insights.len(), a.ms);
                for i in a.insights.iter().take(12) {
                    println!("   - [{:?}] {} {}", i.safety, i.title, fmt::size(i.bytes));
                }
                report(&t, &env);
            }
            Err(e) => println!("{}: {e}", d.name()),
        }
    }
}

/// Times what a drive report costs: an analysis that keeps every match, then the inventory.
fn report(t: &Tree, env: &insights::Env) {
    let a = insights::analyze(t, &insights::Env { min_bytes: 1, excluded: Vec::new(), ..env.clone() });
    let t0 = Instant::now();
    let inv = inventory::inventory(t, t.root, &a, &inventory::Limits::default(), &mut inventory::Anon::new(false));
    let ms = t0.elapsed().as_millis();
    let size = serde_json::to_string(&inv).map_or(0, |s| s.len() as u64);
    println!("  inventory: {ms} ms (analysis of every size {} ms), {} unexplained of {}, report {}", a.ms, fmt::size(inv.unexplained), fmt::size(inv.bytes), fmt::size(size));
}
