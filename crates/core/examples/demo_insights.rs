use strata_core::{demo, fmt, insights};
fn main() {
    let t0 = std::time::Instant::now();
    let (tree, mut env) = demo::build(42);
    // `--merged`: WSL items share cards with Windows items
    if std::env::args().any(|a| a == "--merged") {
        env.wsl_cards = insights::WslCards::Merged;
    }
    let t1 = t0.elapsed();
    // `--bench`: time analyze() alone over 30 runs
    if std::env::args().any(|a| a == "--bench") {
        let mut us: Vec<u128> = (0..30)
            .map(|_| {
                let s = std::time::Instant::now();
                insights::analyze(&tree, &env);
                s.elapsed().as_micros()
            })
            .collect();
        us.sort();
        println!("analyze: min {} µs, median {} µs", us[0], us[15]);
        return;
    }
    let a = insights::analyze(&tree, &env);
    println!("demo nodes={} build={:?} analyze={}ms insights={}", tree.nodes.len(), t1, a.ms, a.insights.len());
    let r = tree.node(tree.root);
    println!("C: used={} files={} total={}", fmt::size(tree.used()), r.files, fmt::size(tree.info.total_bytes));
    let mut tot = 0;
    for i in &a.insights {
        if i.safety != insights::Safety::Info {
            tot += i.bytes;
        }
        println!("\n[{:?}/{:?}] {} — {}  ({} items) id={}\n   {}", i.safety, i.category, i.title, fmt::size(i.bytes), i.items.len(), i.id, i.summary);
        for it in i.items.iter().take(4) {
            println!(
                "     {} {:<48} {:>10} (size {:>10}) {} | {}",
                if it.selected { "[x]" } else { "[ ]" },
                it.label,
                fmt::size(it.bytes),
                fmt::size(it.size),
                it.note,
                tree.path(it.node)
            );
        }
        if let Some(c) = &i.cmd {
            println!("   cmd: {} ({})", c.text, c.shell);
        }
    }
    println!("\nTOTAL reclaimable (non-info): {}", fmt::size(tot));
    let t2 = std::time::Instant::now();
    let g = strata_core::dupes::size_groups(&tree, 32 << 20, 6000);
    let d = strata_core::dupes::by_name_and_size(&tree, &g);
    println!("dupes: {} size groups, {} name groups in {:?}", g.len(), d.len(), t2.elapsed());
    if let Some(i) = strata_core::dupes::insight(&tree, &d, fmt::now_minutes()) {
        println!("{} — {} ({} items) {}", i.title, fmt::size(i.bytes), i.items.len(), i.summary);
        for it in i.items.iter().take(6) {
            println!("   {} {} | {}", it.label, fmt::size(it.bytes), it.note);
        }
    }
}
