//! Parses an NTFS image and compares against ground truth from ntfs-3g.
use std::collections::HashMap;
use strata_core::{flags, ntfs, tree::TreeInfo, walk::Progress};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let img = &args[1];
    let truth: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&args[2]).unwrap()).unwrap();
    let f = std::fs::File::open(img).unwrap();
    let prog = Progress::default();
    let t0 = std::time::Instant::now();
    let scan = ntfs::scan(&f, "C:", &prog, 4, 4).expect("scan");
    let t1 = t0.elapsed();
    let tree = scan.builder.finalize(TreeInfo { root_path: "C:\\".into(), label: "C:".into(), ..Default::default() });
    let t2 = t0.elapsed();
    println!("records={} nodes={} parse={:?} total={:?}", scan.records, tree.nodes.len(), t1, t2);

    let mut ours: HashMap<String, u32> = HashMap::new();
    tree.for_each_in(tree.root, |id, _| {
        if id == tree.root {
            return;
        }
        let p = tree.path(id);
        let rel = p.trim_start_matches("C:\\").to_string();
        ours.insert(rel, id);
    });
    let obj = truth.as_object().unwrap();
    let (mut missing, mut dirmis, mut sizemis, mut linkmis) = (0, 0, 0, 0);
    let mut shown = 0;
    for (path, t) in obj {
        let Some(&id) = ours.get(path) else {
            missing += 1;
            if shown < 10 {
                println!("MISSING {path}");
                shown += 1;
            }
            continue;
        };
        let nd = tree.node(id);
        let tdir = t["dir"].as_bool().unwrap();
        if tdir != nd.is_dir() {
            dirmis += 1;
            println!("DIR MISMATCH {path}");
        }
        if !tdir && !t["symlink"].as_bool().unwrap() && t["size"].as_u64().unwrap() != nd.size {
            sizemis += 1;
            if sizemis < 10 {
                println!("SIZE {path}: truth={} ours={} alloc={} flags={:#x}", t["size"], nd.size, nd.alloc, nd.flags);
            }
        }
        let nl = t["nlink"].as_u64().unwrap();
        if !tdir && (nl > 1) != (nd.flags & flags::HARDLINK != 0) {
            linkmis += 1;
            if linkmis < 5 {
                println!("LINK {path}: nlink={nl} flags={:#x}", nd.flags);
            }
        }
    }
    let extra: Vec<&String> = ours.keys().filter(|k| !obj.contains_key(*k) && !k.starts_with('$')).collect();
    println!("truth={} ours={} missing={missing} dir_mismatch={dirmis} size_mismatch={sizemis} link_mismatch={linkmis} extra={}", obj.len(), ours.len(), extra.len());
    for e in extra.iter().take(10) {
        println!("EXTRA {e}");
    }
    // hard link accounting
    let orig = tree.resolve("links\\original.bin").unwrap();
    let other = tree.resolve("links\\other").unwrap();
    println!(
        "links dir alloc={} other alloc={} excl(links)={} excl(other)={}",
        tree.node(tree.resolve("links").unwrap()).alloc,
        tree.node(other).alloc,
        tree.exclusive_alloc(tree.resolve("links").unwrap()),
        tree.exclusive_alloc(other)
    );
    println!("original flags={:#x} size={} alloc={}", tree.node(orig).flags, tree.node(orig).size, tree.node(orig).alloc);
    for p in ["media\\sparse.vhdx", "compressed\\text.log", "ads\\file.txt", "frag\\fragmented.bin", "manylinks\\target.dat", "links\\sym.mp4"] {
        if let Some(id) = tree.resolve(p) {
            let n = tree.node(id);
            println!("{p}: size={} alloc={} flags={:#x} kind={:?}", n.size, n.alloc, n.flags, tree.kind(id));
        } else {
            println!("{p}: NOT FOUND");
        }
    }
    let root = tree.node(tree.root);
    println!("root: size={} alloc={} files={}", root.size, root.alloc, root.files);
    for &c in tree.children(tree.root).iter().take(12) {
        let n = tree.node(c);
        println!("  {:<28} alloc={:>12} size={:>12} files={}", tree.name(c), n.alloc, n.size, n.files);
    }
}
