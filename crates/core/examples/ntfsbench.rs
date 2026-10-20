//! usage: ntfsbench <img> [io_threads] [parse_threads]
use strata_core::{ntfs, tree::TreeInfo, walk::Progress};

fn rss_mb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmHWM")).map(|l| l.split_whitespace().nth(1).unwrap().parse::<u64>().unwrap() / 1024))
        .unwrap_or(0)
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let io: usize = a.get(2).map(|s| s.parse().unwrap()).unwrap_or(8);
    let parse: usize = a.get(3).map(|s| s.parse().unwrap()).unwrap_or(2);
    let f = std::fs::File::open(&a[1]).unwrap();
    let prog = Progress::default();
    let t0 = std::time::Instant::now();
    let s = ntfs::scan(&f, "C:", &prog, io, parse).unwrap();
    let t1 = t0.elapsed();
    let tree = s.builder.finalize(TreeInfo { root_path: "C:\\".into(), label: "C:".into(), ..Default::default() });
    let t2 = t0.elapsed();
    println!("records={} nodes={} scan={:?} finalize={:?} total={:?} peakRSS={}MB files={}", s.records, tree.nodes.len(), t1, t2 - t1, t2, rss_mb(), tree.node(tree.root).files);
}
