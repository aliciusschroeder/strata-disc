//! Scan snapshots on disk and "what grew since last time".

use crate::tree::{flags, Tree};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub ts: i64,
    pub key: String,
    pub used: u64,
    pub total: u64,
    pub files: u64,
    /// (path, allocated, files)
    pub dirs: Vec<(String, u64, u32)>,
}

/// Directories at least `min` bytes (plus every folder in the top two levels).
pub fn take(t: &Tree, key: &str, ts: i64, min: u64) -> Snapshot {
    let mut dirs = Vec::new();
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
            if cn.alloc >= min || (depth < 2 && cn.alloc >= (1 << 20)) {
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
                stack.push((c, child_path, depth.saturating_add(1)));
            }
        }
    }
    let r = t.node(t.root);
    Snapshot { ts, key: key.to_string(), used: t.used(), total: t.info.total_bytes, files: r.files as u64, dirs }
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
    pub changes: Vec<Change>,
    pub series: Vec<(i64, u64)>,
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
    let mut cands: Vec<(String, u64, u64)> = Vec::new();
    for (k, &a) in &cur {
        let b = prev.get(k).copied().unwrap_or(0);
        if a.abs_diff(b) >= threshold {
            cands.push((k.clone(), b, a));
        }
    }
    let parent_of = |k: &str| k.trim_end_matches(['\\', '/']).rfind(['\\', '/']).map(|i| k[..i].to_string());
    for (k, &b) in &prev {
        if !cur.contains_key(k) && b >= threshold {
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
    cands.sort_by_key(|c| std::cmp::Reverse(c.0.matches(['\\', '/']).count()));
    let mut kept: Vec<(String, u64, u64, i64)> = Vec::new();
    let is_inside = |child: &str, parent: &str| {
        let p = parent.trim_end_matches(['\\', '/']);
        child.len() > p.len() + 1 && child.starts_with(p) && matches!(child.as_bytes()[p.len()], b'\\' | b'/')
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
        if own.unsigned_abs() >= threshold {
            kept.push((c.0, c.1, c.2, own));
        }
    }
    kept.sort_by_key(|c| std::cmp::Reverse(c.3.abs()));
    kept.truncate(12);
    let changes = kept
        .into_iter()
        .map(|(k, b, a, own)| {
            let path = display.get(&k).cloned().unwrap_or(k);
            let node = t.resolve(&path);
            let label = node.and_then(|n| known_label(t, n));
            Change { path, node, before: b, after: a, own, label }
        })
        .collect();
    Growth { since: old.ts, used_before: old.used, used_after: t.used(), changes, series: Vec::new() }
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
        Snapshot { ts, key: "t".into(), used, total: 1 << 40, files, dirs: vec![("C:\\".into(), used, files as u32)] }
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
}
