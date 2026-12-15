//! Checks the disk image readers against images made by other tools
//! (`tools/disk_images.sh` builds them and runs this).
//!
//!   image_check same <image> <raw>          the disk in <image> equals the raw file, byte for byte
//!   image_check tree <first> <image>...     every image scans to the same tree as <first>
//!   image_check truth <image> <truth.json> [folder]
//!                                           the scan holds what ntfs-3g listed (tools/make_ntfs_image.py),
//!                                           below <folder> of the tree when given
//!   image_check ls <image>                  what a scan finds, briefly
//!
//! A path ending in `.raw` or `.img` is read as the disk itself.
use std::collections::BTreeMap;
use strata_core::tree::{flags, Tree};
use strata_core::vdisk::{self, Disk};
use strata_core::walk::Progress;
use strata_core::{fmt, image};

fn is_raw(path: &str) -> bool {
    path.ends_with(".raw") || path.ends_with(".img")
}

fn scan(path: &str) -> Result<Tree, String> {
    let prog = Progress::default();
    if is_raw(path) {
        let disk = vdisk::Raw::open(path.as_ref()).map_err(|e| e.to_string())?;
        image::scan_disk(&disk, path, path, "raw", &prog).map_err(|e| e.to_string())
    } else {
        image::scan(path.as_ref(), &prog).map(|s| s.tree).map_err(|e| e.to_string())
    }
}

fn same(image: &str, raw: &str) -> Result<String, String> {
    let img = vdisk::open(image.as_ref()).map_err(|e| e.to_string())?;
    let want = vdisk::Raw::open(raw.as_ref()).map_err(|e| e.to_string())?;
    if img.disk.size() != want.size() {
        return Err(format!("size {} != {}", img.disk.size(), want.size()));
    }
    // odd-sized reads at odd offsets, so every read crosses blocks and grains somewhere
    let step = (3 << 20) + 4096 + 7;
    let (mut a, mut b) = (vec![0u8; step], vec![0u8; step]);
    let mut off = 0u64;
    while off < want.size() {
        let n = step.min((want.size() - off) as usize);
        img.disk.read_at(off, &mut a[..n]).map_err(|e| e.to_string())?;
        want.read_at(off, &mut b[..n]).map_err(|e| e.to_string())?;
        if a[..n] != b[..n] {
            let at = a[..n].iter().zip(&b[..n]).position(|(x, y)| x != y).unwrap();
            return Err(format!("differs at byte {}", off + at as u64));
        }
        off += n as u64;
    }
    Ok(format!("{} {}, {} file(s), {}", img.format, img.kind, img.files.len(), fmt::size(img.disk.size())))
}

/// Every node below the root by its path: (size, allocated, flags, modified, files below).
fn listing(t: &Tree) -> BTreeMap<String, (u64, u64, u32, u32, u32)> {
    let mut m = BTreeMap::new();
    t.for_each_in(t.root, |id, n| {
        if id != t.root {
            m.insert(t.rel_path(t.root, id), (n.size, n.alloc, n.flags, n.mtime, n.files));
        }
    });
    m
}

fn brief(t: &Tree) -> String {
    let r = t.node(t.root);
    format!(
        "{} ({}), {} files, {} in files, {} free",
        t.info.source,
        if t.info.fs.is_empty() { "several volumes" } else { &t.info.fs },
        r.files,
        fmt::size(r.alloc),
        fmt::size(t.info.free_bytes)
    )
}

fn tree(paths: &[String]) -> Result<String, String> {
    let first = scan(&paths[0])?;
    let want = listing(&first);
    for p in &paths[1..] {
        let t = scan(p).map_err(|e| format!("{p}: {e}"))?;
        let got = listing(&t);
        if got != want {
            let odd = want.iter().find(|(k, v)| got.get(*k) != Some(v)).map(|(k, _)| k.clone()).or_else(|| got.keys().find(|k| !want.contains_key(*k)).cloned());
            return Err(format!("{p}: {} entries against {}, first difference at {:?}", got.len(), want.len(), odd));
        }
        if (t.used(), t.info.free_bytes, t.info.total_bytes) != (first.used(), first.info.free_bytes, first.info.total_bytes) {
            return Err(format!("{p}: totals differ"));
        }
        println!("ok    {p}: {}", brief(&t));
    }
    Ok(format!("{} entries, {}", want.len(), brief(&first)))
}

fn truth(image: &str, truth: &str, folder: Option<&str>) -> Result<String, String> {
    let t = scan(image)?;
    let truth: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(truth).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let top = match folder {
        Some(f) => t.find_child_exact(t.root, f).ok_or_else(|| format!("no folder {f:?} at the root"))?,
        None => t.root,
    };
    let mut ours: BTreeMap<String, u32> = BTreeMap::new();
    t.for_each_in(top, |id, _| {
        if id != top {
            ours.insert(t.rel_path(top, id), id);
        }
    });
    let obj = truth.as_object().ok_or("truth is not an object")?;
    let mut wrong = Vec::new();
    for (path, want) in obj {
        let Some(&id) = ours.get(path) else {
            wrong.push(format!("missing {path}"));
            continue;
        };
        let n = t.node(id);
        let dir = want["dir"].as_bool().unwrap();
        if dir != n.is_dir() {
            wrong.push(format!("kind of {path}"));
        } else if !dir && !want["symlink"].as_bool().unwrap() && want["size"].as_u64().unwrap() != n.size {
            wrong.push(format!("size of {path}: {} against {}", n.size, want["size"]));
        } else if !dir && (want["nlink"].as_u64().unwrap() > 1) != (n.flags & flags::HARDLINK != 0) {
            wrong.push(format!("links of {path}"));
        }
    }
    // NTFS's own files ($MFT, …) are not in the listing of a mounted volume
    let extra = ours.keys().filter(|k| !obj.contains_key(*k) && !k.starts_with('$') && t.node(ours[*k]).flags & flags::VIRTUAL == 0).count();
    if !wrong.is_empty() || extra > 0 {
        return Err(format!("{} wrong, {extra} extra; first: {:?}", wrong.len(), wrong.first()));
    }
    Ok(format!("{} entries as ntfs-3g lists them", obj.len()))
}

fn ls(image: &str) -> Result<String, String> {
    let t = scan(image)?;
    for &c in t.children(t.root).iter().take(40) {
        let n = t.node(c);
        println!("  {:<64} {:>10}  {} files  flags {:#x}", t.name(c), fmt::size(n.alloc), n.files, n.flags);
    }
    Ok(format!("{}; disk of {}", brief(&t), fmt::size(t.info.total_bytes)))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let r = match args.get(1).map(String::as_str) {
        Some("same") if args.len() == 4 => same(&args[2], &args[3]),
        Some("tree") if args.len() >= 4 => tree(&args[2..]),
        Some("truth") if args.len() >= 4 => truth(&args[2], &args[3], args.get(4).map(String::as_str)),
        Some("ls") if args.len() == 3 => ls(&args[2]),
        _ => {
            eprintln!("usage: image_check same <image> <raw> | tree <first> <image>... | truth <image> <truth.json> [folder] | ls <image>");
            std::process::exit(2);
        }
    };
    match r {
        Ok(s) => println!("ok    {}: {s}", args[2]),
        Err(e) => {
            println!("FAIL  {}: {e}", args[2]);
            std::process::exit(1);
        }
    }
}
