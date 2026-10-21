//! Speed review measurements. usage: speedlab [linux_stream.bin] [ntfs.img]
use rustc_hash::FxHashMap;
use std::time::Instant;
use strata_core::kind::Kind;
use strata_core::tree::{flags, Tree, TreeInfo};
use strata_core::{codec, history, insights, query, wsl};

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn age_profile(t: &Tree, n: u32, now: u32) -> [u64; 6] {
    let mut b = [0u64; 6];
    t.for_each_in(n, |_, nd| {
        if nd.is_dir() || nd.flags & (flags::LINK_DUP | flags::VIRTUAL) != 0 {
            return;
        }
        let d = now.saturating_sub(nd.mtime) / 1440;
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
        if nd.is_dir() || nd.flags & (flags::LINK_DUP | flags::VIRTUAL) != 0 {
            return;
        }
        let x = k.entry(t.kind(id)).or_default();
        x.0 += nd.alloc;
        x.1 += 1;
        let y = e.entry(nd.ext).or_default();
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

fn ui_costs(label: &str, t: &Tree) {
    println!("--- UI-thread costs on {label} ({} nodes, {} exts)", t.nodes.len(), t.exts.len());
    let now = strata_core::fmt::now_minutes();
    let s = Instant::now();
    let ts = type_stats(t, t.root);
    println!("types tab type_stats(root): {:.1} ms ({} kinds)", ms(s), ts.0.len());
    let s = Instant::now();
    let _ = age_profile(t, t.root, now);
    println!("details tab age_profile(root): {:.1} ms", ms(s));
    let s = Instant::now();
    let d = t.dominant_kinds();
    println!("treemap dominant_kinds (once per tree): {:.1} ms ({} nodes)", ms(s), d.len());
    // exclusive_alloc of every top-level dir; report the max (details tab on select)
    let mut worst = (0.0f64, String::new());
    for &c in t.children(t.root) {
        if !t.is_dir(c) {
            continue;
        }
        let s = Instant::now();
        let _ = t.exclusive_alloc(c);
        let _ = age_profile(t, c, now);
        let e = ms(s);
        if e > worst.0 {
            worst = (e, t.name(c).to_string());
        }
    }
    println!("details tab exclusive_alloc+age_profile worst top-level dir: {:.1} ms ({})", worst.0, worst.1);
    // tree table: name sort of the largest directory
    let big = (0..t.nodes.len() as u32).filter(|&i| t.node(i).flags & flags::IN_USE != 0).max_by_key(|&i| t.node(i).child_count).unwrap();
    let s = Instant::now();
    let mut kids: Vec<u32> = t.children(big).to_vec();
    kids.sort_by_key(|&a| t.name(a).to_lowercase());
    println!("rebuild_rows Sort::Name for largest dir ({} children): {:.1} ms", kids.len(), ms(s));
    // path building per row
    let s = Instant::now();
    let mut tot = 0;
    for id in (0..t.nodes.len() as u32).step_by(97).take(10000) {
        tot += t.path(id).len();
    }
    println!("t.path(): {:.2} us/call (avg len {})", ms(s) * 1000.0 / 10000.0, tot / 10000);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let s = Instant::now();
    let (demo, env) = strata_core::demo::build(42);
    println!("demo build {:.0} ms nodes={} exts={} names={} MB links={}", ms(s), demo.nodes.len(), demo.exts.len(), demo.names.len() >> 20, demo.links.len());

    // Arc::make_mut deep clone
    let s = Instant::now();
    let c = demo.clone();
    println!("Tree::clone (Arc::make_mut when shared) demo: {:.1} ms", ms(s));
    drop(c);

    // analysis
    let s = Instant::now();
    let a = insights::analyze(&demo, &env);
    let items: usize = a.insights.iter().map(|i| i.items.len()).sum();
    println!("analyze demo: {:.1} ms, insights={} items={} known={}", ms(s), a.insights.len(), items, a.known.len());

    // search
    let cancel = std::sync::atomic::AtomicU64::new(1);
    for q in ["node_modules", "*.dll", "type:video >100mb", "path:cache"] {
        let s = Instant::now();
        let r = query::search(&demo, &query::Query::parse(q), env.now, 5000, &cancel, 1);
        println!("search {:<20} {:.1} ms hits={}", q, ms(s), r.total_hits);
    }

    // history
    let dir = std::env::temp_dir().join("strata-speedlab-hist");
    let _ = std::fs::remove_dir_all(&dir);
    let s = Instant::now();
    let snap = history::take(&demo, "C-1", 1000, 32 << 20);
    println!("history::take: {:.1} ms dirs={}", ms(s), snap.dirs.len());
    let s = Instant::now();
    for i in 0..40 {
        let mut sn = snap.clone();
        sn.ts = 1000 + i;
        history::save(&dir, &sn, 40).unwrap();
    }
    println!("history::save x40: {:.1} ms/save", ms(s) / 40.0);
    let s = Instant::now();
    let ser = history::series(&dir, "C-1");
    println!("history::series (loads all {} snapshots for the sparkline): {:.1} ms", ser.len(), ms(s));
    let s = Instant::now();
    let _ = history::diff(&demo, &snap, 32 << 20, 256 << 20);
    println!("history::diff: {:.1} ms", ms(s));

    // dupes size groups
    let s = Instant::now();
    let g = strata_core::dupes::size_groups(&demo, 32 << 20, 6000);
    println!("dupes::size_groups: {:.1} ms groups={}", ms(s), g.len());
    let s = Instant::now();
    let fg = strata_core::dupes::folder_groups(&demo, 32 << 20, 100_000);
    println!("dupes::folder_groups: {:.1} ms groups={}", ms(s), fg.len());

    ui_costs("demo", &demo);
    {
        // finish_clean on the UI thread: remove_subtree for every node_modules dir (a "clean all" action)
        let mut t = demo.clone();
        let cancel = std::sync::atomic::AtomicU64::new(1);
        let r = query::search(&t, &query::Query::parse("dir: node_modules"), env.now, 100000, &cancel, 1);
        let mut ids: Vec<u32> = r.hits.into_iter().filter(|&id| t.name(id).eq_ignore_ascii_case("node_modules")).collect();
        ids.sort();
        let s = Instant::now();
        let mut freed = 0u64;
        let mut cnt = 0;
        for id in ids {
            if t.node(id).flags & flags::DELETED == 0 {
                freed += t.remove_subtree(id);
                cnt += 1;
            }
        }
        println!("finish_clean remove_subtree x{cnt} (node_modules dirs): {:.1} ms on the UI thread, freed {} GB", ms(s), freed >> 30);
    }
    if std::env::var_os("ONLY_NTFS").is_none() {
        locality_experiment(&demo);
    }

    // WSL stream: decode, wrap (finalize), graft
    if let Some(p) = args.get(1) {
        let data = std::fs::read(p).unwrap();
        decode_compare(&data);
        let s = Instant::now();
        let (b, info) = codec::decode(&data).unwrap();
        let t_dec = ms(s);
        let n = b.nodes.len();
        let s = Instant::now();
        let inner = wsl::wrap_for_graft(b, &info, 40 << 30, "Ubuntu");
        let t_wrap = ms(s);
        println!("WSL stream {} KB nodes={} exts={}: decode {:.1} ms, wrap_for_graft {:.1} ms", data.len() >> 10, n, inner.exts.len(), t_dec, t_wrap);
        // graft into a copy of demo at its vhdx container
        let mut host = demo.clone();
        // graft onto another big file (the demo's own graft is last; re-grafting it would truncate)
        let vhdx = (0..host.nodes.len() as u32)
            .filter(|&i| !host.is_dir(i) && host.node(i).flags & (flags::LINUX | flags::VIRTUAL | flags::CONTAINER) == 0 && host.node(i).flags & flags::IN_USE != 0)
            .max_by_key(|&i| host.node(i).alloc)
            .unwrap();
        let s = Instant::now();
        host.graft(vhdx, &inner.clone(), "Ubuntu-24.04");
        println!("graft into demo (UI thread): {:.1} ms -> nodes={} exts={}", ms(s), host.nodes.len(), host.exts.len());
        // graft cost with a host that has many distinct extensions (typical Windows)
        let mut host2 = demo.clone();
        for i in 0..8000 {
            host2.intern_ext(&format!("x{i:05}"));
        }
        let s = Instant::now();
        host2.graft(vhdx, &inner.clone(), "Ubuntu-24.04");
        println!("graft into demo with 8k host exts: {:.1} ms", ms(s));
        // decode without per-node String allocation (borrowed names)
        let s = Instant::now();
        let mut dec = lz4_flex::frame::FrameDecoder::new(&data[12 + u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize..]);
        let mut body = Vec::new();
        std::io::Read::read_to_end(&mut dec, &mut body).unwrap();
        println!("  of which LZ4 decompress: {:.1} ms ({} MB raw)", ms(s), body.len() >> 20);
        let s = Instant::now();
        let mut enc = lz4_flex::frame::FrameEncoder::new(Vec::new());
        std::io::Write::write_all(&mut enc, &body).unwrap();
        let outv = enc.finish().unwrap();
        println!("  LZ4 frame compress of raw body (safe-encode): {:.1} ms -> {} KB", ms(s), outv.len() >> 10);
        let s = Instant::now();
        let order = t_bfs(&inner);
        println!("  bfs_order: {:.1} ms ({})", ms(s), order);
        // encode cost
        let s = Instant::now();
        let mut out = Vec::new();
        let t2 = codec::decode(&data).unwrap().0.finalize(TreeInfo { linux: true, root_path: "/".into(), label: "/".into(), ..Default::default() });
        let fin = ms(s);
        let s = Instant::now();
        codec::encode(&t2, &info, &mut out).unwrap();
        println!("  (re)encode: {:.1} ms (decode+finalize {:.1} ms)", ms(s), fin);
        ui_costs("demo+wsl", &host);
    }
    if let Some(img) = args.get(2) {
        let f = std::fs::File::open(img).unwrap();
        let p = strata_core::walk::Progress::default();
        let sc = strata_core::ntfs::scan(&f, "C:", &p, 8, 2).unwrap();
        let t = sc.builder.finalize(TreeInfo { root_path: "C:\\".into(), label: "C:".into(), ..Default::default() });
        let s = Instant::now();
        let c = t.clone();
        println!("Tree::clone synthetic: {:.1} ms", ms(s));
        drop(c);
        ui_costs("synthetic NTFS", &t);
        locality_experiment(&t);
        prune_experiment(&t);
    }
}

pub fn renumber_dfs(t: &Tree) -> Tree {
    use strata_core::tree::NONE;
    let n = t.nodes.len();
    let mut order = Vec::with_capacity(n);
    let mut stack = vec![t.root];
    while let Some(x) = stack.pop() {
        order.push(x);
        for &c in t.children(x).iter().rev() {
            stack.push(c);
        }
    }
    let mut newid = vec![NONE; n];
    for (i, &o) in order.iter().enumerate() {
        newid[o as usize] = i as u32;
    }
    let mut nodes = Vec::with_capacity(order.len());
    let mut children = Vec::with_capacity(t.children.len());
    for &o in &order {
        let mut nd = t.nodes[o as usize];
        nd.parent = if nd.parent == NONE || o == t.root { NONE } else { newid[nd.parent as usize] };
        let ch = t.children(o);
        nd.first_child = children.len() as u32;
        children.extend(ch.iter().map(|&c| newid[c as usize]));
        nodes.push(nd);
    }
    let mut links = rustc_hash::FxHashMap::default();
    for (k, v) in &t.links {
        if newid[*k as usize] != NONE && newid[*v as usize] != NONE {
            links.insert(newid[*k as usize], newid[*v as usize]);
        }
    }
    Tree { nodes, children, names: t.names.clone(), exts: t.exts.clone(), ext_kind: t.ext_kind.clone(), root: 0, links, grafts: Vec::new(), info: t.info.clone() }
}

pub fn locality_experiment(t: &Tree) {
    let s = Instant::now();
    let r = renumber_dfs(t);
    println!("--- DFS renumber of {} nodes: {:.1} ms", t.nodes.len(), ms(s));
    let now = strata_core::fmt::now_minutes();
    for (label, tr) in [("original order", t), ("DFS order", &r)] {
        let s = Instant::now();
        let _ = type_stats(tr, tr.root);
        let a = ms(s);
        let s = Instant::now();
        let _ = age_profile(tr, tr.root, now);
        let b = ms(s);
        let s = Instant::now();
        let mut ex = 0u64;
        for &c in tr.children(tr.root) {
            ex += tr.exclusive_alloc(c);
        }
        let c = ms(s);
        let mut tr2 = tr.clone();
        let s = Instant::now();
        tr2.aggregate();
        let d = ms(s);
        println!("{label:<15} type_stats(root) {a:.1} ms | age_profile(root) {b:.1} ms | exclusive_alloc(all top dirs) {c:.1} ms | aggregate (BFS) {d:.1} ms {}", ex % 2);
    }
    let env = insights::Env { now, min_bytes: 64 << 20, large_file: 1 << 30, ..Default::default() };
    for (label, tr) in [("original order", t), ("DFS order", &r)] {
        let s = Instant::now();
        let a = insights::analyze(tr, &env);
        let x = ms(s);
        let s = Instant::now();
        let g = strata_core::dupes::size_groups(tr, 32 << 20, 6000);
        let y = ms(s);
        let cancel = std::sync::atomic::AtomicU64::new(1);
        let s = Instant::now();
        let q = query::search(tr, &query::Query::parse("type:video >10mb"), now, 5000, &cancel, 1);
        let z = ms(s);
        println!("{label:<15} analyze {x:.1} ms ({} insights) | dupes::size_groups {y:.1} ms ({}) | search {z:.1} ms ({})", a.insights.len(), g.len(), q.total_hits);
    }
    // aggregate as a reverse linear pass (valid for DFS/BFS numbering where parent id < child id)
    let mut tr2 = r.clone();
    let s = Instant::now();
    let nodes = &mut tr2.nodes;
    for id in (1..nodes.len()).rev() {
        let nd = nodes[id];
        if nd.flags & flags::NO_TOTALS != 0 && nd.flags & flags::LINK_DUP == 0 {
            continue;
        }
        let p = nd.parent as usize;
        if p >= nodes.len() {
            continue;
        }
        let pn = &mut nodes[p];
        pn.files = pn.files.saturating_add(nd.files);
        if nd.flags & flags::LINK_DUP != 0 {
            continue;
        }
        pn.size += nd.size;
        pn.alloc += nd.alloc;
        pn.mtime = pn.mtime.max(nd.mtime);
    }
    println!("aggregate as reverse linear pass on DFS order: {:.1} ms", ms(s));
}

/// decode variant: no per-node String, names copied straight into the arena.
pub fn decode_fast(data: &[u8]) -> strata_core::tree::TreeBuilder {
    use std::io::Read;
    use strata_core::tree::{Node, TreeBuilder, NONE};
    let hl = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
    let mut dec = lz4_flex::frame::FrameDecoder::new(&data[12 + hl..]);
    let mut body = Vec::with_capacity(data.len() * 3);
    dec.read_to_end(&mut body).unwrap();
    let mut p = 0usize;
    let vi = |p: &mut usize| -> u64 {
        let mut v = 0u64;
        let mut s = 0;
        loop {
            let b = body[*p];
            *p += 1;
            v |= ((b & 0x7F) as u64) << s;
            if b & 0x80 == 0 {
                return v;
            }
            s += 7;
        }
    };
    let n = vi(&mut p) as usize;
    let mut b = TreeBuilder::new(false);
    b.nodes.reserve(n);
    b.names.reserve(n * 12);
    for i in 0..n {
        let pd = vi(&mut p);
        let fl = vi(&mut p) as u32;
        let nl = vi(&mut p) as usize;
        let raw = &body[p..p + nl];
        p += nl;
        let off = b.names.len() as u32;
        match std::str::from_utf8(raw) {
            Ok(_) => b.names.extend_from_slice(raw),
            Err(_) => b.names.extend_from_slice(String::from_utf8_lossy(raw).as_bytes()),
        }
        let size = vi(&mut p);
        let alloc = vi(&mut p);
        let mtime = vi(&mut p) as u32;
        let parent = if i == 0 { NONE } else { (i as u64 - pd) as u32 };
        let fl = (fl & !flags::IN_USE) | flags::IN_USE;
        b.nodes.push(Node {
            size,
            alloc,
            parent,
            name_off: off,
            name_len: (b.names.len() as u32 - off) as u16,
            files: if fl & flags::DIR != 0 { 0 } else { 1 },
            mtime,
            flags: fl,
            ..Default::default()
        });
        if fl & flags::HARDLINK != 0 {
            let k = vi(&mut p);
            b.link_keys.push((i as u32, k));
        }
    }
    b
}

pub fn decode_compare(data: &[u8]) {
    for _ in 0..2 {
        let s = Instant::now();
        let (b, _) = codec::decode(data).unwrap();
        let a = ms(s);
        let s = Instant::now();
        let b2 = decode_fast(data);
        let c = ms(s);
        println!("decode current {a:.1} ms vs no-String-alloc {c:.1} ms ({} / {} nodes)", b.nodes.len(), b2.nodes.len());
    }
}

fn t_bfs(t: &Tree) -> usize {
    t.bfs_order().len()
}

/// Files with alloc >= min, visiting only directories whose total alloc >= min
/// (children are sorted by alloc descending, so stop at the first smaller child).
pub fn big_files_pruned(t: &Tree, min: u64) -> (Vec<u32>, usize) {
    let mut out = Vec::new();
    let mut stack = vec![t.root];
    let mut visited = 0usize;
    while let Some(d) = stack.pop() {
        for &c in t.children(d) {
            visited += 1;
            let nd = t.node(c);
            if nd.alloc < min {
                break; // sorted descending
            }
            if nd.flags & flags::DELETED != 0 {
                continue;
            }
            if nd.is_dir() || nd.child_count > 0 {
                stack.push(c);
            }
            if !nd.is_dir() {
                out.push(c);
            }
        }
    }
    (out, visited)
}

pub fn prune_experiment(t: &Tree) {
    for min in [64u64 << 20, 1 << 30] {
        let s = Instant::now();
        let mut v = Vec::new();
        t.for_each_in(t.root, |id, nd| {
            if !nd.is_dir() && nd.alloc >= min {
                v.push(id);
            }
        });
        let a = ms(s);
        let s = Instant::now();
        let (p, visited) = big_files_pruned(t, min);
        let b = ms(s);
        println!("files >= {} MB: full for_each_in {a:.1} ms ({} found) vs pruned walk {b:.2} ms ({} found, {} nodes visited)", min >> 20, v.len(), p.len(), visited);
    }
}
