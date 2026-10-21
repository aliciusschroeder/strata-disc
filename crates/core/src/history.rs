//! Scan snapshots on disk and "what grew since last time".

use crate::tree::{flags, Tree};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub ts: i64,
    pub key: String,
    pub used: u64,
    pub total: u64,
    pub files: u64,
    /// (path, allocated, files)
    pub dirs: Vec<(String, u64, u32)>,
    /// A whole drive's used space as Windows reports it (size less free): unlike `used`, the
    /// same whatever part of the drive the scan could read.
    #[serde(default)]
    pub drive_used: Option<u64>,
    /// The files right in the root (pagefile.sys, hiberfil.sys) as every kind of scan lists
    /// them: NTFS's own `$` files, which only a raw read sees, are left out.
    #[serde(default)]
    pub root_files: Option<u64>,
    /// Folders the scan could not open, in the folders listed above.
    #[serde(default)]
    pub unreadable: Vec<String>,
}

/// Directories at least `min` bytes (plus every folder in the top two levels).
pub fn take(t: &Tree, key: &str, ts: i64, min: u64) -> Snapshot {
    let mut dirs = Vec::new();
    let mut unreadable = Vec::new();
    let mut stack: Vec<(u32, String, u8)> = vec![(t.root, t.path(t.root), 0)];
    let linux_tree = t.info.linux;
    while let Some((d, path, depth)) = stack.pop() {
        let nd = t.node(d);
        dirs.push((path.clone(), nd.alloc, nd.files));
        for &c in t.children(d) {
            let cn = t.node(c);
            if !cn.is_dir() && cn.flags & flags::CONTAINER == 0 {
                continue;
            }
            if cn.flags & (flags::DELETED | flags::VIRTUAL) != 0 {
                continue;
            }
            let listed = cn.alloc >= min || (depth < 2 && cn.alloc >= (1 << 20));
            // what a scan found in a folder it could not open is no size to compare
            let blind = cn.flags & flags::ERROR != 0 && unreadable.len() < 500;
            if listed || blind {
                // grafted distros use \\wsl.localhost\… paths, like Tree::path
                let sep = if linux_tree { "/" } else { "\\" };
                let child_path = if c == t.root {
                    path.clone()
                } else if cn.flags & flags::FS_ROOT != 0 {
                    t.path(c)
                } else if path.ends_with(sep) {
                    format!("{path}{}", t.name(c))
                } else {
                    format!("{path}{sep}{}", t.name(c))
                };
                if blind {
                    unreadable.push(child_path.clone());
                }
                if listed {
                    stack.push((c, child_path, depth.saturating_add(1)));
                }
            }
        }
    }
    let r = t.node(t.root);
    let drive = r.flags & flags::FS_ROOT != 0 && t.info.total_bytes > 0;
    let root_files = t
        .children(t.root)
        .iter()
        .filter(|&&c| t.node(c).flags & (flags::DIR | flags::VIRTUAL | flags::NO_TOTALS) == 0 && !t.name(c).starts_with('$'))
        .map(|&c| t.node(c).alloc)
        .sum();
    Snapshot {
        ts,
        key: key.to_string(),
        used: t.used(),
        total: t.info.total_bytes,
        files: r.files as u64,
        dirs,
        drive_used: drive.then(|| t.info.total_bytes.saturating_sub(t.info.free_bytes)),
        root_files: Some(root_files),
        unreadable,
    }
}

fn key_dir(base: &Path, key: &str) -> PathBuf {
    let safe: String = key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    base.join(safe)
}

pub fn save(base: &Path, s: &Snapshot, keep: usize) -> std::io::Result<PathBuf> {
    let dir = key_dir(base, &s.key);
    std::fs::create_dir_all(&dir)?;
    // used bytes in the name: the sparkline needs no decompression
    let path = dir.join(format!("{}_{}.snap", s.ts, s.used));
    let json = serde_json::to_vec(s).map_err(std::io::Error::other)?;
    let mut enc = lz4_flex::frame::FrameEncoder::new(std::fs::File::create(&path)?);
    enc.write_all(&json)?;
    enc.finish().map_err(std::io::Error::other)?;
    // the newest scan, the first of each hour for a day, then the first of
    // each day: frequent rescans neither pile up nor push out older history
    let files = entries(base, &s.key);
    let newest = files.last().map(|f| f.0);
    let mut seen = std::collections::HashSet::new();
    let mut kept = Vec::new();
    for (ts, _, name) in &files {
        let bucket = if s.ts - ts > 86400 { (1, ts.div_euclid(86400)) } else { (0, ts.div_euclid(3600)) };
        if seen.insert(bucket) || Some(*ts) == newest {
            kept.push(name);
        } else {
            let _ = std::fs::remove_file(dir.join(name));
        }
    }
    // then the newest `keep`
    if kept.len() > keep {
        for name in &kept[..kept.len() - keep] {
            let _ = std::fs::remove_file(dir.join(name));
        }
    }
    Ok(path)
}

/// (ts, used if encoded in the name, file name), oldest first.
fn entries(base: &Path, key: &str) -> Vec<(i64, Option<u64>, String)> {
    let dir = key_dir(base, key);
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let Some(stem) = n.strip_suffix(".snap") else { continue };
            let (ts, used) = match stem.split_once('_') {
                Some((a, b)) => (a.parse::<i64>().ok(), b.parse::<u64>().ok()),
                None => (stem.parse::<i64>().ok(), None),
            };
            if let Some(ts) = ts {
                v.push((ts, used, n));
            }
        }
    }
    v.sort();
    v
}

pub fn list(base: &Path, key: &str) -> Vec<i64> {
    entries(base, key).into_iter().map(|e| e.0).collect()
}

pub fn load(base: &Path, key: &str, ts: i64) -> Option<Snapshot> {
    let name = entries(base, key).into_iter().find(|e| e.0 == ts)?.2;
    let path = key_dir(base, key).join(name);
    let f = std::fs::File::open(path).ok()?;
    let mut dec = lz4_flex::frame::FrameDecoder::new(f);
    let mut buf = Vec::new();
    dec.read_to_end(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

/// Picks the snapshot to compare against: the newest one at least
/// `min_age_secs` older than `now`, else the oldest one that is at least ten
/// minutes old. Snapshots of empty scans are skipped.
pub fn baseline(base: &Path, key: &str, now: i64, min_age_secs: i64) -> Option<Snapshot> {
    let l: Vec<i64> = list(base, key).into_iter().filter(|&ts| ts <= now - 600).collect();
    let mut order: Vec<i64> = l.iter().rev().copied().filter(|&ts| ts <= now - min_age_secs).collect();
    order.extend(l.iter().copied().filter(|&ts| ts > now - min_age_secs));
    order.into_iter().filter_map(|ts| load(base, key, ts)).find(|s| s.files > 0 && s.used > 0)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Change {
    pub path: String,
    pub node: Option<u32>,
    pub before: u64,
    pub after: u64,
    /// Change not explained by the more specific rows listed below it.
    pub own: i64,
    /// Friendly name for well-known places (WSL disk, Docker data, a model).
    pub label: Option<String>,
}

impl Change {
    pub fn delta(&self) -> i64 {
        self.own
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Growth {
    pub since: i64,
    pub used_before: u64,
    pub used_after: u64,
    /// The net change worth a headline: the drive's used space as Windows reports it, or a
    /// folder's size. None against a drive's snapshot that lacks that figure (Strata 1.1),
    /// as the scans' own totals change with what they could read.
    #[serde(default)]
    pub net: Option<i64>,
    pub changes: Vec<Change>,
    pub series: Vec<(i64, u64)>,
    /// WSL distros looked inside in only one of the two scans: their folders are not compared.
    #[serde(default)]
    pub not_compared: Vec<String>,
    /// Folders one of the two scans could not open, so their contents are not compared, where
    /// that left out a change worth a row.
    #[serde(default)]
    pub unreadable: Vec<String>,
}

/// Net changes smaller than this are noise: no card of their own, no number in its headline.
pub const NET_MIN: u64 = 64 << 20;

/// The growth card's headline: the net change when there is one worth naming (`net`: the drive's,
/// or the scope's when the snapshot has it), else what the rows below are.
pub fn headline(net: Option<i64>, scope: Option<&str>, since: &str) -> String {
    match (net.filter(|d| d.unsigned_abs() >= NET_MIN), scope) {
        (Some(d), Some(n)) => format!("{} in {n} {since}", crate::fmt::delta(d)),
        (Some(d), None) => format!("{} {since}", crate::fmt::delta(d)),
        (None, Some(n)) => format!("Largest changes in {n} {since}"),
        (None, None) => format!("Largest changes {since}"),
    }
}

/// The distro of a path inside a grafted WSL disk (`\\wsl.localhost\<distro>\…`).
fn wsl_distro(p: &str) -> Option<&str> {
    let rest = p.strip_prefix("\\\\wsl.localhost\\")?;
    rest.split('\\').next()
}

/// Compares the current tree with a snapshot and attributes growth to the
/// most specific folders that explain it.
pub fn diff(t: &Tree, old: &Snapshot, min: u64, threshold: u64) -> Growth {
    let now = take(t, &old.key, 0, min);
    let mut cur: FxHashMap<String, u64> = FxHashMap::default();
    for (p, a, _) in &now.dirs {
        cur.insert(p.to_ascii_lowercase(), *a);
    }
    let mut prev: FxHashMap<String, u64> = FxHashMap::default();
    for (p, a, _) in &old.dirs {
        prev.insert(p.to_ascii_lowercase(), *a);
    }
    let mut display: FxHashMap<String, String> = FxHashMap::default();
    for (p, _, _) in now.dirs.iter().chain(old.dirs.iter()) {
        display.entry(p.to_ascii_lowercase()).or_insert_with(|| p.clone());
    }
    let parent_of = |k: &str| k.trim_end_matches(['\\', '/']).rfind(['\\', '/']).map(|i| k[..i].to_string());
    let is_inside = |child: &str, parent: &str| {
        let p = parent.trim_end_matches(['\\', '/']);
        child.len() > p.len() + 1 && child.starts_with(p) && matches!(child.as_bytes()[p.len()], b'\\' | b'/')
    };
    // a distro looked inside in one scan only is not compared: all its folders would
    // look new (or gone) though only what the scan covered changed
    let distros = |m: &FxHashMap<String, u64>| m.keys().filter_map(|k| wsl_distro(k)).map(str::to_string).collect::<FxHashSet<String>>();
    let once: FxHashSet<String> = distros(&prev).symmetric_difference(&distros(&cur)).cloned().collect();
    let mut not_compared: Vec<String> = Vec::new();
    if !once.is_empty() {
        cur.retain(|k, _| wsl_distro(k).is_none_or(|d| !once.contains(d)));
        prev.retain(|k, _| wsl_distro(k).is_none_or(|d| !once.contains(d)));
        not_compared = once.iter().map(|d| display.get(&format!("\\\\wsl.localhost\\{d}\\")).and_then(|p| wsl_distro(p)).unwrap_or(d).to_string()).collect();
        not_compared.sort();
    }
    // (path, before, after, own change, shown): folders whose change is accounted for, deepest
    // first; the ones not shown are explained by rows elsewhere or not comparable at all
    let mut kept: Vec<(String, u64, u64, i64, bool)> = Vec::new();
    // a folder one of the scans could not open holds what the other found there, which is
    // no change (an elevated scan then, one without administrator rights now): neither it nor
    // anything in it is compared, and the folders around it don't count it either
    let mut blind: Vec<String> = now.unreadable.iter().chain(&old.unreadable).map(|p| p.to_ascii_lowercase()).collect();
    blind.sort();
    blind.dedup();
    let blind: Vec<String> = blind.iter().filter(|b| !blind.iter().any(|o| is_inside(b, o))).cloned().collect();
    let mut unreadable: Vec<(u64, String)> = Vec::new();
    if !blind.is_empty() {
        for k in &blind {
            let (b, a) = (prev.get(k).copied().unwrap_or(0), cur.get(k).copied().unwrap_or(0));
            if a.abs_diff(b) >= threshold {
                unreadable.push((a.abs_diff(b), display.get(k).cloned().unwrap_or_else(|| k.clone())));
            }
            kept.push((k.clone(), b, a, 0, false));
        }
        let seen = |k: &String| !blind.iter().any(|b| k == b || is_inside(k, b));
        cur.retain(|k, _| seen(k));
        prev.retain(|k, _| seen(k));
        unreadable.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    }
    let root = now.dirs.first().map(|d| d.0.to_ascii_lowercase());
    let top = root.as_deref().map(|r| r.trim_end_matches(['\\', '/']).to_string());
    // a virtual disk is listed only while it is looked inside: listed on one side only, it
    // is the same file as before, and its folder carries the change it had
    let disk = |k: &str| display.get(k).and_then(|p| t.resolve(p)).is_some_and(|n| !t.is_dir(n));
    // a disk right in the root is one of the root's files, which have a row of their own
    let root_file = |k: &str| top.is_some() && parent_of(k) == top && disk(k);
    let mut cands: Vec<(String, u64, u64)> = Vec::new();
    for (k, &a) in &cur {
        let b = match prev.get(k) {
            Some(&b) => b,
            None if a >= threshold && disk(k) => continue,
            None => 0,
        };
        if a.abs_diff(b) >= threshold && !root_file(k) {
            cands.push((k.clone(), b, a));
        }
    }
    for (k, &b) in &prev {
        if !cur.contains_key(k) && b >= threshold && !disk(k) {
            // a folder that vanished (or shrank below the snapshot threshold) is one
            // change; the folders inside it went with it and are not listed again
            let inside_vanished = parent_of(k).is_some_and(|p| prev.contains_key(&p) && !cur.contains_key(&p));
            if !inside_vanished {
                cands.push((k.clone(), b, 0));
            }
        }
    }
    // Deepest first. A folder is listed with the part of its change that the
    // rows already listed inside it don't explain, and only when that part
    // still clears the threshold, so the rows never add up to more than the
    // real change.
    // ("c:\" and "\\wsl.localhost\d\" end in a separator: they sit above "c:\users")
    cands.sort_by_key(|c| std::cmp::Reverse(c.0.trim_end_matches(['\\', '/']).matches(['\\', '/']).count()));
    // a WSL disk looked inside both times: what changed inside it has its rows there, so the
    // disk file shows only what that does not explain (space it took on or gave back)
    let interior = |k: &str| {
        let n = display.get(k).and_then(|p| t.resolve(p))?;
        let fs = t.path(t.grafts.iter().find(|g| g.container == n)?.fs_root).to_ascii_lowercase();
        Some(*cur.get(&fs)? as i64 - *prev.get(&fs)? as i64)
    };
    for c in cands {
        let d = c.2 as i64 - c.1 as i64;
        // descendants already kept, without counting nested ones twice
        let inner: i64 = kept
            .iter()
            .filter(|k| is_inside(&k.0, &c.0) && !kept.iter().any(|m| m.0 != k.0 && is_inside(&k.0, &m.0) && is_inside(&m.0, &c.0)))
            .map(|k| k.2 as i64 - k.1 as i64)
            .sum();
        let own = d - inner;
        if let Some(i) = interior(&c.0) {
            // never more than the disk changed, nor the other way: a model downloaded inside
            // grows both, files deleted inside shrink no disk
            let own = if d >= 0 { (own - i).clamp(0, d) } else { (own - i).clamp(d, 0) };
            kept.push((c.0, c.1, c.2, own, own.unsigned_abs() >= threshold));
        } else if own.unsigned_abs() >= threshold && Some(&c.0) != root.as_ref() {
            // what the root itself changed is no place: small changes everywhere and space the
            // scans could not see; the headline has the drive's change and the files in the
            // root have their own row
            kept.push((c.0, c.1, c.2, own, true));
        }
    }
    kept.retain(|k| k.4);
    if let (Some(r), Some(b), Some(a)) = (&root, old.root_files, now.root_files) {
        if a.abs_diff(b) >= threshold {
            kept.push((r.clone(), b, a, a as i64 - b as i64, true));
        }
    }
    // ties by path: the same rows in the same order every time
    kept.sort_by(|a, b| b.3.abs().cmp(&a.3.abs()).then_with(|| a.0.cmp(&b.0)));
    kept.truncate(12);
    let changes = kept
        .into_iter()
        .map(|(k, b, a, own, _)| {
            let is_root = Some(&k) == root.as_ref();
            let path = display.get(&k).cloned().unwrap_or(k);
            let node = t.resolve(&path);
            let label = if is_root {
                Some(format!("Files directly in {path}"))
            } else {
                // a place inside WSL by the same name as one on Windows says which it is
                node.and_then(|n| known_label(t, n)).map(|l| match wsl_distro(&path) {
                    Some(d) => format!("{l} · WSL {d}"),
                    None => l,
                })
            };
            Change { path, node, before: b, after: a, own, label }
        })
        .collect();
    // a drive by what Windows reports, a folder by its size
    let net = match (now.drive_used, old.drive_used) {
        (Some(a), Some(b)) => Some(a as i64 - b as i64),
        (None, None) => Some(now.used as i64 - old.used as i64),
        _ => None,
    };
    Growth { since: old.ts, used_before: old.used, used_after: t.used(), net, changes, series: Vec::new(), not_compared, unreadable: unreadable.into_iter().map(|u| u.1).collect() }
}

/// Used-space history for the sparkline.
pub fn series(base: &Path, key: &str) -> Vec<(i64, u64)> {
    let mut v = Vec::new();
    for (ts, used, _) in entries(base, key) {
        match used {
            Some(u) if u > 0 => v.push((ts, u)),
            Some(_) => {}
            None => {
                if let Some(s) = load(base, key, ts).filter(|s| s.files > 0) {
                    v.push((ts, s.used));
                }
            }
        }
    }
    v
}

/// Names people recognize for places whose paths say little.
fn known_label(t: &Tree, n: u32) -> Option<String> {
    let nm = t.name(n);
    // the folder holding a WSL or Docker disk grows with the disk
    for &c in t.children(n) {
        let cn = t.name(c);
        if let Some(g) = t.grafts.iter().find(|g| g.container == c) {
            return Some(format!("WSL disk {}", g.distro));
        }
        if cn.eq_ignore_ascii_case("docker_data.vhdx") {
            return Some("Docker Desktop data".into());
        }
        if cn.eq_ignore_ascii_case("ext4.vhdx") && t.node(c).flags & flags::LINUX == 0 {
            return Some("WSL disk".into());
        }
    }
    if let Some(g) = t.grafts.iter().find(|g| g.container == n) {
        return Some(format!("WSL disk {}", g.distro));
    }
    if nm.eq_ignore_ascii_case("docker_data.vhdx") {
        return Some("Docker Desktop data".into());
    }
    if nm.eq_ignore_ascii_case("$Recycle.Bin") || t.parent(n).is_some_and(|p| t.name(p).eq_ignore_ascii_case("$Recycle.Bin")) {
        return Some("Recycle Bin".into());
    }
    if nm.eq_ignore_ascii_case("hub") && t.parent(n).is_some_and(|p| t.name(p).eq_ignore_ascii_case("huggingface")) {
        return Some("Hugging Face cache".into());
    }
    if nm.eq_ignore_ascii_case("models") && t.parent(n).is_some_and(|p| t.name(p).eq_ignore_ascii_case(".ollama")) {
        return Some("Ollama models".into());
    }
    // a model repo, wherever the hub is
    let mut cur = Some(n);
    for _ in 0..4 {
        let Some(c) = cur else { break };
        let cn = t.name(c);
        if let Some(rest) = cn.strip_prefix("models--").or_else(|| cn.strip_prefix("datasets--")) {
            return Some(format!("Hugging Face {}", rest.replacen("--", "/", 1)));
        }
        cur = t.parent(c);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(ts: i64, used: u64, files: u64) -> Snapshot {
        Snapshot { ts, key: "t".into(), used, total: 1 << 40, files, dirs: vec![("C:\\".into(), used, files as u32)], ..Default::default() }
    }

    #[test]
    fn baseline_skips_empty_and_too_recent_snapshots() {
        let base = std::env::temp_dir().join(format!("strata-hist-{}", std::process::id()));
        let now = 2_000_000_000i64;
        save(&base, &snap(now - 9 * 3600, 0, 0), 10).unwrap();
        save(&base, &snap(now - 8 * 3600, 500, 7), 10).unwrap();
        save(&base, &snap(now - 3 * 3600, 600, 8), 10).unwrap();
        save(&base, &snap(now - 300, 650, 9), 10).unwrap();
        save(&base, &snap(now - 60, 700, 9), 10).unwrap();
        // newest one at least 6 hours old that is not empty
        assert_eq!(baseline(&base, "t", now, 6 * 3600).map(|s| s.used), Some(500));
        // nothing old enough: the oldest one that is at least ten minutes old
        assert_eq!(baseline(&base, "t", now, 12 * 3600).map(|s| s.used), Some(500));
        assert_eq!(series(&base, "t").iter().map(|x| x.1).collect::<Vec<_>>(), vec![500, 600, 650, 700]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn frequent_rescans_keep_older_history() {
        let base = std::env::temp_dir().join(format!("strata-often-{}", std::process::id()));
        let start = 2_000_000_000i64 - 2_000_000_000i64 % 3600;
        save(&base, &snap(start - 3 * 86400, 400, 5), 40).unwrap();
        // every ten minutes for five hours
        for i in 0..30 {
            save(&base, &snap(start + i * 600, 500 + i as u64, 5), 40).unwrap();
        }
        let l = list(&base, "t");
        assert_eq!(l.first(), Some(&(start - 3 * 86400)), "older history survives: {l:?}");
        assert_eq!(l.last(), Some(&(start + 29 * 600)));
        // the first of each of the five hours plus the newest
        assert_eq!(l.len(), 1 + 5 + 1, "{l:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_deleted_folder_is_one_change() {
        use crate::tree::{TreeBuilder, TreeInfo, NONE};
        const MB: u64 = 1 << 20;
        let build = |with_target: bool| {
            let mut b = TreeBuilder::new(true);
            let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
            b.root = root;
            let proj = b.push(root, "proj", flags::DIR, 0, 0, 0);
            b.push(proj, "src.rs", 0, 10 * MB, 10 * MB, 0);
            if with_target {
                let target = b.push(proj, "target", flags::DIR, 0, 0, 0);
                for d in ["debug", "release"] {
                    let x = b.push(target, d, flags::DIR, 0, 0, 0);
                    let deps = b.push(x, "deps", flags::DIR, 0, 0, 0);
                    b.push(deps, "big.rlib", 0, 600 * MB, 600 * MB, 0);
                }
            }
            b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() })
        };
        let before = take(&build(true), "k", 1, 32 * MB);
        let g = diff(&build(false), &before, 32 * MB, 256 * MB);
        let rows: Vec<(String, i64)> = g.changes.iter().map(|c| (c.path.clone(), c.delta())).collect();
        assert_eq!(rows, vec![("C:\\proj\\target".to_string(), -(1200 * MB as i64))]);
    }

    #[test]
    fn old_snapshots_thin_out_to_one_per_day() {
        let base = std::env::temp_dir().join(format!("strata-thin-{}", std::process::id()));
        let now = 2_000_000_000i64 - 2_000_000_000i64 % 86400 + 43200;
        // four snapshots a day for ten days
        for d in (0..10).rev() {
            for h in [1, 7, 13, 19] {
                let ts = now - d * 86400 - 43200 + h * 3600;
                if ts <= now {
                    save(&base, &snap(ts, 100, 1), 100).unwrap();
                }
            }
        }
        let l = list(&base, "t");
        let old: Vec<i64> = l.iter().copied().filter(|&ts| now - ts > 3 * 86400).collect();
        let days: std::collections::HashSet<i64> = old.iter().map(|ts| ts.div_euclid(86400)).collect();
        assert_eq!(old.len(), days.len(), "one snapshot per day beyond two days: {old:?}");
        assert!(l.iter().filter(|&&ts| now - ts <= 86400).count() >= 2);
        let _ = std::fs::remove_dir_all(&base);
    }

    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;
    const LSD: &str = "C:\\Users\\sam\\AppData\\Local\\Packages\\CanonicalGroupLimited.Ubuntu24.04LTS_79rhkp1fndgsc\\LocalState";

    /// `snap` as it was when `path` (and so every folder on the way to it) was `by` smaller
    /// (bigger with `by.wrapping_neg()`).
    fn shrink(snap: &mut Snapshot, path: &str, by: u64) {
        let target = path.to_ascii_lowercase();
        for (p, a, _) in snap.dirs.iter_mut() {
            let lp = p.to_ascii_lowercase();
            let lp = lp.trim_end_matches('\\');
            if target == lp || (target.starts_with(lp) && target.as_bytes().get(lp.len()) == Some(&b'\\')) {
                *a = a.wrapping_sub(by);
            }
        }
        if !target.starts_with("\\\\wsl") {
            snap.used = snap.used.wrapping_sub(by);
            snap.drive_used = snap.drive_used.map(|u| u.wrapping_sub(by));
        }
    }

    fn rows(g: &Growth) -> Vec<(String, i64)> {
        g.changes.iter().map(|c| (c.path.clone(), c.delta())).collect()
    }

    #[test]
    fn a_wsl_disk_looked_inside_in_one_scan_only_is_no_change() {
        let (plain, _) = crate::demo::scan_parts(42);
        let (grafted, _) = crate::demo::build(42);
        for (then, now) in [(&plain, &grafted), (&grafted, &plain)] {
            let g = diff(now, &take(then, "k", 1, 32 * MB), 32 * MB, 256 * MB);
            assert!(g.changes.is_empty(), "{:?}", rows(&g));
            assert_eq!(g.not_compared, ["Ubuntu-24.04"]);
        }
        let g = diff(&grafted, &take(&grafted, "k", 1, 32 * MB), 32 * MB, 256 * MB);
        assert!(g.changes.is_empty() && g.not_compared.is_empty());
    }

    #[test]
    fn a_wsl_disk_that_grew_is_one_row() {
        let (plain, _) = crate::demo::scan_parts(42);
        let (grafted, _) = crate::demo::build(42);
        // looked inside now, not then
        let mut old = take(&plain, "k", 1, 32 * MB);
        shrink(&mut old, LSD, GB);
        let g = diff(&grafted, &old, 32 * MB, 256 * MB);
        assert_eq!(rows(&g), [(LSD.to_string(), GB as i64)]);
        assert_eq!(g.changes[0].label.as_deref(), Some("WSL disk Ubuntu-24.04"));
        // looked inside then, not now
        let mut old = take(&grafted, "k", 1, 32 * MB);
        shrink(&mut old, LSD, GB);
        let g = diff(&plain, &old, 32 * MB, 256 * MB);
        assert_eq!(rows(&g), [(LSD.to_string(), GB as i64)]);
        assert_eq!(g.changes[0].label.as_deref(), Some("WSL disk"));
        // looked inside both times
        let mut old = take(&grafted, "k", 1, 32 * MB);
        let vhdx = format!("{LSD}\\ext4.vhdx");
        shrink(&mut old, &vhdx, GB);
        let g = diff(&grafted, &old, 32 * MB, 256 * MB);
        assert_eq!(rows(&g), [(vhdx, GB as i64)]);
        assert_eq!(g.changes[0].label.as_deref(), Some("WSL disk Ubuntu-24.04"));
    }

    #[test]
    fn wsl_folders_compare_when_both_scans_looked_inside() {
        let (grafted, _) = crate::demo::build(42);
        let home = "\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam";
        let mut old = take(&grafted, "k", 1, 32 * MB);
        shrink(&mut old, home, 2 * GB);
        let g = diff(&grafted, &old, 32 * MB, 256 * MB);
        assert_eq!(rows(&g), [(home.to_string(), 2 * GB as i64)]);
        assert!(g.not_compared.is_empty());
    }

    #[test]
    fn a_change_under_a_distro_root_is_one_row() {
        // "\\wsl.localhost\d\" and "\\wsl.localhost\d\var" have as many separators: the root went first and kept it all
        let (grafted, _) = crate::demo::build(42);
        let var = "\\\\wsl.localhost\\Ubuntu-24.04\\var";
        let mut old = take(&grafted, "k", 1, 32 * MB);
        shrink(&mut old, var, 2 * GB);
        let g = diff(&grafted, &old, 32 * MB, 256 * MB);
        assert_eq!(rows(&g), [(var.to_string(), 2 * GB as i64)]);
    }

    /// A drive using `files` plus 30 GB as Windows reports it: System Volume Information (10 GB,
    /// unless the scan could not open it), 6 GB of users' files and `files` right in the root.
    /// What the scan did not see is an "Unaccounted space" node when `gap` says so (above 1% of
    /// the drive's use, as finish_volume does).
    fn drive(svi_read: bool, gap: bool, files: &[(&str, u64)]) -> Tree {
        use crate::tree::{TreeBuilder, TreeInfo, NONE};
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let svi = b.push(root, "System Volume Information", flags::DIR | if svi_read { 0 } else { flags::ERROR }, 0, 0, 0);
        if svi_read {
            b.push(svi, "{3808876b}", 0, 10 * GB, 10 * GB, 0);
        }
        let users = b.push(root, "Users", flags::DIR, 0, 0, 0);
        for (i, n) in ["a", "b", "c"].iter().enumerate() {
            let d = b.push(users, n, flags::DIR, 0, 0, 0);
            b.push(d, "x", 0, (i as u64 + 1) * GB, (i as u64 + 1) * GB, 0);
        }
        b.push(root, "$MFT", 0, GB, GB, 0);
        for (n, a) in files {
            b.push(root, n, 0, *a, *a, 0);
        }
        let used = 30 * GB + files.iter().map(|f| f.1).sum::<u64>();
        let mut t = b.finalize(TreeInfo { root_path: "C:\\".into(), total_bytes: 1 << 40, free_bytes: (1 << 40) - used, ..Default::default() });
        if gap && used > t.used() {
            let (r, g) = (t.root, used - t.used());
            t.add_virtual_child(r, "Unaccounted space", flags::UNACCOUNTED, 0, g);
        }
        t
    }

    #[test]
    fn what_the_scans_could_read_is_no_change() {
        let svi = "C:\\System Volume Information";
        let pf = [("pagefile.sys", 4 * GB)];
        // an elevated scan then, one without administrator rights now (and the other way):
        // the folder it could not open is left out, its bytes in "Unaccounted space" are no row
        for (then, now) in [(drive(true, false, &pf), drive(false, true, &pf)), (drive(false, true, &pf), drive(true, false, &pf))] {
            let g = diff(&now, &take(&then, "k", 1, 32 * MB), 32 * MB, 256 * MB);
            assert!(g.changes.is_empty(), "{:?}", rows(&g));
            assert_eq!((g.net, g.unreadable.as_slice()), (Some(0), [svi.to_string()].as_slice()));
        }
        // nothing changed, but the space no file accounts for crossed the 1% that makes it a node
        for (a, b) in [(true, false), (false, true)] {
            let g = diff(&drive(true, b, &pf), &take(&drive(true, a, &pf), "k", 1, 32 * MB), 32 * MB, 256 * MB);
            assert!(g.changes.is_empty() && g.unreadable.is_empty(), "{:?}", rows(&g));
            assert_eq!(g.net, Some(0));
        }
    }

    #[test]
    fn files_in_the_root_are_one_row() {
        let loose = Some("Files directly in C:\\");
        // the page file grew 1 GB while the scan could no longer open System Volume Information
        let then = take(&drive(true, false, &[("pagefile.sys", 4 * GB)]), "k", 1, 32 * MB);
        let g = diff(&drive(false, true, &[("pagefile.sys", 5 * GB)]), &then, 32 * MB, 256 * MB);
        assert_eq!(rows(&g), [("C:\\".to_string(), GB as i64)]);
        assert_eq!(g.changes[0].label.as_deref(), loose);
        assert_eq!(g.net, Some(GB as i64));
        // hibernation turned on: a file no snapshot lists still has its row
        let then = take(&drive(true, false, &[]), "k", 1, 32 * MB);
        let g = diff(&drive(true, false, &[("hiberfil.sys", 25 * GB)]), &then, 32 * MB, 256 * MB);
        assert_eq!(rows(&g), [("C:\\".to_string(), 25 * GB as i64)]);
        assert_eq!(g.changes[0].label.as_deref(), loose);
        // a snapshot from before the root's files were kept: no row for them, and no net, as
        // the scans' totals alone can't tell it from what they could read
        let mut then = take(&drive(true, false, &[]), "k", 1, 32 * MB);
        (then.root_files, then.drive_used) = (None, None);
        let g = diff(&drive(true, false, &[("hiberfil.sys", 25 * GB)]), &then, 32 * MB, 256 * MB);
        assert!(g.changes.is_empty() && g.net.is_none(), "{:?}", rows(&g));
        // small changes in folders are no change of the root's own
        let mut then = take(&drive(true, false, &[]), "k", 1, 32 * MB);
        for n in ["a", "b", "c"] {
            shrink(&mut then, &format!("C:\\Users\\{n}"), 200 * MB);
        }
        let g = diff(&drive(true, false, &[]), &then, 32 * MB, 256 * MB);
        assert_eq!(rows(&g), [("C:\\Users".to_string(), 600 * MB as i64)]);
    }

    #[test]
    fn a_download_inside_wsl_is_one_row() {
        // the model's folder inside WSL and the disk file it is in both grew 16 GB
        let (t, _) = crate::demo::build(42);
        let hub = "\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam\\.cache\\huggingface\\hub";
        let vhdx = format!("{LSD}\\ext4.vhdx");
        let mut old = take(&t, "k", 1, 32 * MB);
        shrink(&mut old, hub, 16 * GB);
        shrink(&mut old, &vhdx, 16 * GB);
        let g = diff(&t, &old, 32 * MB, 256 * MB);
        assert_eq!(rows(&g), [(hub.to_string(), 16 * GB as i64)]);
        assert_eq!(g.net, Some(16 * GB as i64));
        // the disk took on 3 GB more than its files did (space trimmed later): that part is its own
        let mut old = take(&t, "k", 1, 32 * MB);
        shrink(&mut old, hub, 16 * GB);
        shrink(&mut old, &vhdx, 19 * GB);
        let mut r = rows(&diff(&t, &old, 32 * MB, 256 * MB));
        r.sort();
        assert_eq!(r, [(vhdx.clone(), 3 * GB as i64), (hub.to_string(), 16 * GB as i64)]);
        // files deleted inside, the disk the same: no disk row
        let mut old = take(&t, "k", 1, 32 * MB);
        shrink(&mut old, hub, (8 * GB).wrapping_neg());
        assert_eq!(rows(&diff(&t, &old, 32 * MB, 256 * MB)), [(hub.to_string(), -(8 * GB as i64))]);
        // compacted after that: the disk gave back 5 of the 8 GB, which the rows inside explain
        shrink(&mut old, &vhdx, (5 * GB).wrapping_neg());
        let g = diff(&t, &old, 32 * MB, 256 * MB);
        assert_eq!(rows(&g), [(hub.to_string(), -(8 * GB as i64))]);
        assert_eq!(g.net, Some(-(5 * GB as i64)));
    }

    #[test]
    fn rows_inside_wsl_name_their_distro() {
        // a model moved from WSL to Windows: the same name on both sides would read like
        // "−16 GB, +16 GB" of one place
        let (t, _) = crate::demo::build(42);
        let win = "C:\\Users\\sam\\.cache\\huggingface\\hub";
        let wsl = "\\\\wsl.localhost\\Ubuntu-24.04\\home\\sam\\.cache\\huggingface\\hub";
        let mut old = take(&t, "k", 1, 32 * MB);
        shrink(&mut old, win, 16 * GB);
        shrink(&mut old, wsl, (16 * GB).wrapping_neg());
        let g = diff(&t, &old, 32 * MB, 256 * MB);
        let mut labels: Vec<(&str, i64)> = g.changes.iter().map(|c| (c.label.as_deref().unwrap_or(""), c.delta())).collect();
        labels.sort();
        assert_eq!(labels, [("Hugging Face cache", 16 * GB as i64), ("Hugging Face cache · WSL Ubuntu-24.04", -(16 * GB as i64))]);
    }

    #[test]
    fn growth_headline_names_a_net_change_only() {
        let s = "in the last 24 hours";
        assert_eq!(headline(Some(-(5 << 30)), None, s), "\u{2212}5.00 GB in the last 24 hours");
        assert_eq!(headline(Some(12 << 20), None, s), "Largest changes in the last 24 hours");
        assert_eq!(headline(Some(0), None, s), "Largest changes in the last 24 hours");
        assert_eq!(headline(Some(2 << 30), Some("Downloads"), s), "+2.00 GB in Downloads in the last 24 hours");
        assert_eq!(headline(Some(0), Some("Downloads"), s), "Largest changes in Downloads in the last 24 hours");
        assert_eq!(headline(None, Some("Downloads"), s), "Largest changes in Downloads in the last 24 hours");
    }
}
