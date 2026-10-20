use strata_core::{codec, tree::TreeInfo};
fn main() {
    let data = std::fs::read(std::env::args().nth(1).unwrap()).unwrap();
    let t0 = std::time::Instant::now();
    let (b, info) = codec::decode(&data).unwrap();
    let t1 = t0.elapsed();
    let tree = b.finalize(TreeInfo { linux: true, root_path: "/".into(), label: "/".into(), ..Default::default() });
    println!("stream={} MB decode={:?} finalize={:?} nodes={}", data.len() / 1_000_000, t1, t0.elapsed(), tree.nodes.len());
    println!("info: {}", serde_json::to_string(&info).unwrap());
    let r = tree.node(tree.root);
    println!("root alloc={} size={} files={}", r.alloc, r.size, r.files);
    for &c in tree.children(tree.root).iter().take(8) {
        println!("  {:<20} {:>14} files={}", tree.linux_path(c).unwrap(), tree.node(c).alloc, tree.node(c).files);
    }
}
