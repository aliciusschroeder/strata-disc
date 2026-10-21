//! Command-line benchmark: `strata --bench C:` or `strata --bench-demo`.

use std::time::Instant;
use strata_core::{fmt, insights};

pub fn run(args: &[String]) {
    crate::platform::attach_console();
    let target = args.iter().skip_while(|a| *a != "--bench").nth(1).cloned();
    if args.iter().any(|a| a == "--bench-demo") {
        let t0 = Instant::now();
        let (t, env) = strata_core::demo::build(42);
        println!("demo tree: {} nodes in {:?}", t.nodes.len(), t0.elapsed());
        let a = insights::analyze(&t, &env);
        println!("insights: {} in {} ms", a.insights.len(), a.ms);
        treemap_bench(&t);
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
            }
            Err(e) => println!("{}: {e}", d.name()),
        }
    }
}

/// Treemap pictures of the demo C: at 1600×700: a first picture (with the
/// per-tree type and age caches warm), a new colouring on the same geometry,
/// and a filter change (paint only).
fn treemap_bench(t: &strata_core::tree::Tree) {
    use crate::treemap::{render, ColorMode, Params};
    use std::sync::Arc;
    let t0 = Instant::now();
    let dom = Arc::new(t.dominant_kinds());
    let t1 = Instant::now();
    let dom_age = Arc::new(t.dominant_ages(strata_core::demo::NOW));
    let t2 = Instant::now();
    let kinds = Arc::new(t.kinds_below());
    println!("treemap caches: types {:.1} ms, ages {:.1} ms, types below {:.1} ms", (t1 - t0).as_secs_f64() * 1e3, (t2 - t1).as_secs_f64() * 1e3, t2.elapsed().as_secs_f64() * 1e3);
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
    for levels in [3u8, 0] {
        for mode in [ColorMode::Type, ColorMode::Age, ColorMode::Cleanup] {
            let p = Params {
                mode,
                now: strata_core::demo::NOW,
                cleanup: Arc::new(Default::default()),
                excluded: Arc::new(Default::default()),
                highlight: None,
                kind_filter: None,
                iso: None,
                show_free: false,
                levels,
                ppp: 1.0,
                pal: crate::theme::Pal::new(true, None),
            };
            let (gk, sk) = ((0, false, levels, 0), (mode, 0, 0, 0));
            let da = Some(dom_age.clone());
            let t0 = Instant::now();
            let r = render(t, t.root, 1600, 700, &p, gk, sk, None, Some(dom.clone()), da.clone(), None, None);
            let fresh = ms(t0);
            let prev = Arc::new(r.layout);
            let t0 = Instant::now();
            let r2 = render(t, t.root, 1600, 700, &p, gk, (mode, 1, 0, 0), Some(prev.clone()), Some(dom.clone()), da.clone(), None, r.totals.clone());
            let reshade = ms(t0);
            let prev2 = Arc::new(r2.layout);
            let t0 = Instant::now();
            render(
                t,
                t.root,
                1600,
                700,
                &Params { kind_filter: Some(strata_core::kind::Kind::Binary), ..p },
                gk,
                (mode, 1, 0, 0),
                Some(prev2),
                Some(dom.clone()),
                da,
                Some(kinds.clone()),
                r2.totals.clone(),
            );
            let paint = ms(t0);
            // the hover card's composition, worked out on the UI thread when the tile changes
            let (excl, flagged) = (Default::default(), Default::default());
            let lens = match mode {
                ColorMode::Type => strata_core::treemap::Lens::Type { dom: &dom },
                ColorMode::Age => strata_core::treemap::Lens::Age { dom: &dom, dom_age: &dom_age },
                ColorMode::Cleanup => strata_core::treemap::Lens::Cleanup { dom: &dom, flagged: &flagged, excluded: &excl },
            };
            let card = (1..prev.items.len())
                .map(|i| {
                    let t0 = Instant::now();
                    strata_core::treemap::composition(t, &prev.geo, &prev.shade, &lens, i, 256, 20_000);
                    ms(t0)
                })
                .fold(0.0, f64::max);
            println!(
                "treemap 1600x700 levels {} {:?}: {} items, {:.1} ms, new colouring {:.1} ms, paint only {:.1} ms, card at most {:.2} ms",
                if levels == 0 { "all".to_string() } else { levels.to_string() },
                mode,
                prev.items.len(),
                fresh,
                reshade,
                paint,
                card
            );
        }
    }
}
