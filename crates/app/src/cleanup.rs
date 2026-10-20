//! Executes a confirmed cleanup plan.

use crate::platform;
use crate::state::{CleanEntry, CleanReport, CompactOpt, Dest, Removed};
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;
use strata_core::insights::{self, Clean, Cmd};
use strata_core::tree::{flags, Tree};

struct Target {
    vol: usize,
    node: u32,
    path: String,
    bytes: u64,
    linux: Option<(String, String)>,
    admin: bool,
    /// Deleted outright even when the plan recycles (another account's Recycle Bin).
    permanent: bool,
    /// Picked for its age: skipped if it changed after this time (minutes since 1970).
    unchanged_since: Option<u32>,
}

/// Everything a confirmed plan needs, taken from the app when it starts.
pub struct Job {
    pub entries: Vec<CleanEntry>,
    pub permanent: bool,
    pub compact: Vec<CompactOpt>,
    /// The trees the entries refer to (see CleanPlan::snap).
    pub snap: FxHashMap<usize, (u64, Arc<Tree>)>,
    pub keep: FxHashMap<usize, Arc<FxHashSet<u32>>>,
    /// Disks of registered WSL distros and Docker Desktop: never deleted.
    pub disks: Vec<String>,
    pub user_sid: Option<String>,
    pub now: u32,
    pub demo: bool,
}

/// Adds `n` to `out`, or, when something inside it must stay, everything
/// around that.
fn sweep(t: &Tree, n: u32, protect: &FxHashSet<u32>, around: &FxHashSet<u32>, out: &mut Vec<u32>) {
    if protect.contains(&n) || t.node(n).flags & (flags::DELETED | flags::VIRTUAL) != 0 {
        return;
    }
    if !around.contains(&n) {
        out.push(n);
        return;
    }
    for &c in t.children(n) {
        sweep(t, c, protect, around, out);
    }
}

/// The `$Recycle.Bin` folder at or above `n`, and the account folder (SID) in it.
fn recycle_bin_of(t: &Tree, n: u32, user_sid: Option<&str>) -> Option<(u32, Option<u32>)> {
    let is_bin = |x: u32| t.name(x).eq_ignore_ascii_case("$Recycle.Bin");
    if is_bin(n) {
        return Some((n, user_sid.and_then(|s| t.find_child_ci(n, s))));
    }
    let p = t.parent(n)?;
    if is_bin(p) {
        return Some((p, Some(n)));
    }
    None
}

/// Runs a confirmed plan: deletions first, then commands, one terminal per
/// shell. When a WSL disk is compacted, the commands and the compaction run
/// in one window, in order, so nothing runs while WSL is shut down.
pub fn execute(job: &Job) -> CleanReport {
    let mut rep = CleanReport::default();
    for (&v, (g, _)) in &job.snap {
        rep.gens.insert(v, *g);
    }
    let elevated = platform::is_elevated();
    let sid = job.user_sid.as_deref();
    // what folders cleaned by age or contents go around: other insight items,
    // unticked entries and virtual disks; ticked entries are swept normally
    let mut protect: FxHashMap<usize, FxHashSet<u32>> = FxHashMap::default();
    for (&v, k) in &job.keep {
        protect.entry(v).or_default().extend(k.iter().copied());
    }
    for e in job.entries.iter().filter(|e| !e.on && e.mode != Clean::Command) {
        protect.entry(e.vol).or_default().insert(e.node);
    }
    for e in job.entries.iter().filter(|e| e.on && e.mode != Clean::Command) {
        if let Some(p) = protect.get_mut(&e.vol) {
            p.remove(&e.node);
        }
    }
    let mut around: FxHashMap<usize, FxHashSet<u32>> = FxHashMap::default();
    for (&v, (_, t)) in &job.snap {
        let p = protect.entry(v).or_default();
        p.extend(t.grafts.iter().map(|g| g.container));
        p.extend(job.disks.iter().filter_map(|d| t.resolve(d)));
        p.retain(|&n| (n as usize) < t.nodes.len());
        let a = around.entry(v).or_default();
        for &n in p.iter() {
            for x in t.ancestors(n) {
                if !a.insert(x) {
                    break;
                }
            }
        }
    }
    let empty = FxHashSet::default();
    let mut targets: Vec<Target> = Vec::new();
    let mut cmds: Vec<Cmd> = Vec::new();
    for e in job.entries.iter().filter(|e| e.on) {
        match &e.mode {
            Clean::Command => {
                if let Some(c) = &e.cmd {
                    if !cmds.iter().any(|x| x.text == c.text && x.shell == c.shell) {
                        cmds.push(c.clone());
                    }
                }
                continue;
            }
            Clean::None => continue,
            _ => {}
        }
        let Some((_, t)) = job.snap.get(&e.vol) else {
            rep.errors.push((e.path.clone(), "this drive is no longer open in Strata".into()));
            continue;
        };
        if (e.node as usize) >= t.nodes.len() || t.node(e.node).flags & flags::DELETED != 0 {
            continue;
        }
        let prot = protect.get(&e.vol).unwrap_or(&empty);
        let arnd = around.get(&e.vol).unwrap_or(&empty);
        if prot.contains(&e.node) {
            rep.errors.push((e.path.clone(), "the disk of a WSL distro or Docker Desktop is never deleted here; remove it from WSL or Docker".into()));
            continue;
        }
        let mut nodes = Vec::new();
        let mut permanent = false;
        let mut admin = e.admin;
        let unchanged_since = match e.mode {
            Clean::OlderThan(d) => Some(job.now.saturating_sub(d * 1440)),
            _ => None,
        };
        let bin = if e.linux.is_none() { recycle_bin_of(t, e.node, sid) } else { None };
        match bin {
            // your own bin: emptied through the shell, like Explorer does
            Some((_, Some(f))) if sid.is_some_and(|s| t.name(f).eq_ignore_ascii_case(s)) => {
                let root: String = e.path.chars().take(3).collect();
                // the bin may have grown since the scan (files just recycled)
                let size = if job.demo { None } else { platform::recycle_bin_size(&root) };
                let ok = if job.demo { Ok(()) } else { platform::empty_recycle_bin(&root) };
                match ok {
                    Ok(()) => {
                        rep.freed += size.unwrap_or_else(|| t.exclusive_alloc(f));
                        for &c in t.children(f) {
                            rep.removed.push(Removed { vol: e.vol, node: c, path: t.path(c), dest: Dest::Freed });
                        }
                    }
                    Err(err) => rep.errors.push((e.path.clone(), err)),
                }
                continue;
            }
            // another account's bin: its files are deleted directly (needs admin);
            // with our own account unknown it may be ours, so no admin is demanded
            Some((_, Some(f))) => {
                permanent = true;
                admin |= sid.is_some();
                for &c in t.children(f) {
                    sweep(t, c, prot, arnd, &mut nodes);
                }
            }
            Some((_, None)) => {
                rep.errors.push((e.path.clone(), "your Recycle Bin on this drive is already empty".into()));
                continue;
            }
            None => match e.mode {
                Clean::Delete => sweep(t, e.node, prot, arnd, &mut nodes),
                Clean::OlderThan(d) => {
                    for c in insights::older_than(t, e.node, d, job.now) {
                        sweep(t, c, prot, arnd, &mut nodes);
                    }
                }
                _ => {
                    for &c in t.children(e.node) {
                        sweep(t, c, prot, arnd, &mut nodes);
                    }
                }
            },
        }
        // anything already inside a Recycle Bin is not recycled again
        permanent |= e.linux.is_none() && e.path.to_ascii_lowercase().contains("\\$recycle.bin\\");
        for c in nodes {
            let linux = e.linux.as_ref().map(|(d, _)| (d.clone(), t.linux_path(c).unwrap_or_default()));
            targets.push(Target { vol: e.vol, node: c, path: t.path(c), bytes: t.exclusive_alloc(c), linux, admin, permanent, unchanged_since });
        }
    }
    // the same node through two entries, or one inside another: removed once
    let mut by_vol: FxHashMap<usize, FxHashSet<u32>> = FxHashMap::default();
    for tg in &targets {
        by_vol.entry(tg.vol).or_default().insert(tg.node);
    }
    let mut seen: FxHashSet<(usize, u32)> = FxHashSet::default();
    targets.retain(|tg| {
        let t = &job.snap[&tg.vol].1;
        let set = &by_vol[&tg.vol];
        seen.insert((tg.vol, tg.node)) && !t.ancestors(tg.node).any(|a| set.contains(&a))
    });
    // compaction only for disks something was deleted inside of
    let wsl_deleted: FxHashSet<&str> = job.entries.iter().filter(|e| e.on && e.mode != Clean::Command).filter_map(|e| e.linux.as_ref().map(|l| l.0.as_str())).collect();
    let disks: Vec<(String, String)> = job.compact.iter().filter(|c| c.on && wsl_deleted.contains(c.distro.as_str())).map(|c| (c.distro.clone(), c.vhdx.clone())).collect();
    if job.demo {
        std::thread::sleep(std::time::Duration::from_millis(700));
        for t in targets {
            let dest = match &t.linux {
                Some((d, _)) => {
                    rep.add_wsl(d, t.bytes);
                    Dest::InsideWsl
                }
                None if job.permanent || t.permanent => {
                    rep.freed += t.bytes;
                    Dest::Freed
                }
                None => {
                    rep.recycled += t.bytes;
                    Dest::Recycled
                }
            };
            rep.removed.push(Removed { vol: t.vol, node: t.node, path: t.path, dest });
        }
        rep.commands = cmds.len();
        rep.compacting = disks.into_iter().map(|d| d.0).collect();
        return rep;
    }
    // WSL deletions grouped per distro
    let mut by_distro: FxHashMap<String, Vec<&Target>> = FxHashMap::default();
    let mut win_perm: Vec<&Target> = Vec::new();
    let mut win_bin: Vec<&Target> = Vec::new();
    for t in &targets {
        match &t.linux {
            Some((d, _)) => by_distro.entry(d.clone()).or_default().push(t),
            None if t.admin && !elevated => rep.errors.push((t.path.clone(), "needs administrator rights (restart Strata as admin)".into())),
            None if job.permanent || t.permanent => win_perm.push(t),
            None => win_bin.push(t),
        }
    }
    for (distro, list) in by_distro {
        // age picks are checked again inside the distro before they go
        let paths: Vec<(String, Option<i64>)> = list.iter().map(|t| (t.linux.as_ref().unwrap().1.clone(), t.unchanged_since.map(|m| m as i64 * 60 + 59))).collect();
        let res = platform::wsl_rm(&distro, &paths);
        for t in list {
            let lp = &t.linux.as_ref().unwrap().1;
            match res.iter().find(|(p, _)| p == lp).map(|x| &x.1) {
                Some(Ok(freed)) => {
                    rep.add_wsl(&distro, if *freed > 0 { *freed } else { t.bytes });
                    rep.removed.push(Removed { vol: t.vol, node: t.node, path: t.path.clone(), dest: Dest::InsideWsl });
                }
                Some(Err(e)) => rep.errors.push((t.path.clone(), e.clone())),
                None => rep.errors.push((t.path.clone(), "no answer from WSL".into())),
            }
        }
    }
    for (list, permanent) in [(win_perm, true), (win_bin, false)] {
        if list.is_empty() {
            continue;
        }
        // a path that is not there is reported, never counted as cleaned
        let (list, missing): (Vec<&Target>, Vec<&Target>) = list.into_iter().partition(|t| platform::exists_exact(&t.path));
        for t in missing {
            rep.errors.push((t.path.clone(), "not found; it was moved or deleted in the meantime".into()));
            rep.removed.push(Removed { vol: t.vol, node: t.node, path: t.path.clone(), dest: Dest::Gone });
        }
        // picked for being old, but written to since the scan: kept
        let mut old = Vec::with_capacity(list.len());
        for t in list {
            match t.unchanged_since.map(|m| platform::changed_after(&t.path, m, 200_000)) {
                None | Some(Ok(false)) => old.push(t),
                Some(Ok(true)) => rep.errors.push((t.path.clone(), "changed since the scan, so it is no longer old; kept".into())),
                Some(Err(why)) => rep.errors.push((t.path.clone(), format!("{why}; kept"))),
            }
        }
        let list = old;
        if list.is_empty() {
            continue;
        }
        let paths: Vec<String> = list.iter().map(|t| t.path.clone()).collect();
        let mut res = if permanent { platform::delete_permanent(&paths) } else { platform::recycle(&paths) };
        res.resize(list.len(), Some("no result from Windows".into()));
        for (t, r) in list.iter().zip(res) {
            let gone = r.is_none() || !platform::exists_exact(&t.path);
            if gone {
                if permanent {
                    rep.freed += t.bytes;
                } else {
                    rep.recycled += t.bytes;
                }
                rep.removed.push(Removed { vol: t.vol, node: t.node, path: t.path.clone(), dest: if permanent { Dest::Freed } else { Dest::Recycled } });
            } else if let Some(e) = r {
                rep.errors.push((t.path.clone(), e));
            }
        }
    }
    // links (steam://uninstall/…) open one by one; the app behind them asks itself
    for c in cmds.iter().filter(|c| c.shell == "url") {
        match platform::run_command(c) {
            Ok(()) => rep.commands += 1,
            Err(e) => rep.errors.push((c.text.clone(), e)),
        }
    }
    cmds.retain(|c| c.shell != "url");
    // commands grouped per shell (and elevation level), in the order they came
    let mut groups: Vec<((String, bool), Vec<String>)> = Vec::new();
    // compaction and anything else that shuts WSL down goes last
    let (late, early): (Vec<&Cmd>, Vec<&Cmd>) = cmds.iter().partition(|c| c.text.contains("wsl --shutdown"));
    for c in &early {
        let key = (c.shell.clone(), c.admin);
        match groups.iter_mut().find(|g| g.0 == key) {
            Some(g) => g.1.push(c.text.clone()),
            None => groups.push((key, vec![c.text.clone()])),
        }
    }
    let wsl_body = |texts: &[String]| texts.iter().map(|t| format!("echo; echo '$ {}'; {}", t.replace('\'', ""), t)).collect::<Vec<_>>().join("\n");
    let ps_body = |texts: &[String]| {
        texts.iter().map(|t| format!("Write-Host ''; Write-Host {} -ForegroundColor Cyan\n{}", insights::ps_single_quoted(&format!("> {t}")), t)).collect::<Vec<_>>().join("\n")
    };
    if disks.is_empty() && late.is_empty() {
        for ((shell, admin), texts) in groups {
            let joined = if shell.starts_with("wsl:") { wsl_body(&texts) } else { ps_body(&texts) };
            if let Err(err) = platform::run_command(&Cmd { text: joined, shell, admin }) {
                rep.errors.push((texts.join("; "), err));
                continue;
            }
            rep.commands += texts.len();
        }
        return rep;
    }
    // WSL and Docker Desktop get shut down: everything runs in one window, in order,
    // so nothing is cut off and the disks are compacted after the space is freed
    let mut ps = String::new();
    let mut n = 0usize;
    for ((shell, admin), texts) in &groups {
        match shell.strip_prefix("wsl:") {
            Some(d) => match platform::write_wsl_script(&wsl_body(texts), false) {
                Ok((dir, name)) => {
                    ps.push_str(&format!("wsl -d {} {}--cd {} -- bash {name}\n", insights::ps_arg(d), if *admin { "-u root " } else { "" }, insights::ps_single_quoted(&dir)))
                }
                Err(err) => {
                    rep.errors.push((texts.join("; "), err));
                    continue;
                }
            },
            None => {
                ps.push_str(&ps_body(texts));
                ps.push('\n');
            }
        }
        n += texts.len();
    }
    let late_texts: Vec<String> = late.iter().map(|c| c.text.clone()).collect();
    if !late_texts.is_empty() {
        ps.push_str(&ps_body(&late_texts));
        ps.push('\n');
        n += late_texts.len();
    }
    let names: Vec<String> = disks.iter().map(|d| d.0.clone()).collect();
    if !disks.is_empty() {
        ps.push_str(&format!("Write-Host ''; Write-Host {} -ForegroundColor Cyan\n", insights::ps_single_quoted(&format!("> compacting {}", names.join(", ")))));
        ps.push_str(&insights::compact_script_all(&disks));
    }
    let admin = !disks.is_empty() || cmds.iter().any(|c| c.admin);
    match platform::run_command(&Cmd { text: ps, shell: "powershell".into(), admin }) {
        Ok(()) => {
            rep.commands += n;
            rep.compacting = names;
        }
        Err(e) => rep.errors.push((if disks.is_empty() { "commands".into() } else { "compacting the WSL disk".into() }, e)),
    }
    rep
}

/// Sampled then full hashing (within a read budget) of size-matched files,
/// on Windows directly and inside WSL through the helper.
type HashKey = (String, u64, u32, bool);

/// Content hashes keyed by (path, size, mtime, full) so rescans and new
/// analysis passes do not read the same files again. Persisted between runs.
static HASHES: parking_lot::Mutex<Option<FxHashMap<HashKey, String>>> = parking_lot::Mutex::new(None);

fn hash_cache_path() -> std::path::PathBuf {
    platform::data_dir().join("hashes.lz4")
}

fn with_cache<R>(f: impl FnOnce(&mut FxHashMap<HashKey, String>) -> R) -> R {
    let mut g = HASHES.lock();
    let m = g.get_or_insert_with(|| {
        std::fs::read(hash_cache_path())
            .ok()
            .and_then(|b| lz4_flex::decompress_size_prepended(&b).ok())
            .and_then(|b| serde_json::from_slice::<Vec<(HashKey, String)>>(&b).ok())
            .map(|v| v.into_iter().collect())
            .unwrap_or_default()
    });
    f(m)
}

fn save_hash_cache() {
    with_cache(|m| {
        if m.len() > 200_000 {
            m.clear();
        }
        let v: Vec<(&HashKey, &String)> = m.iter().collect();
        if let Ok(js) = serde_json::to_vec(&v) {
            let p = hash_cache_path();
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(p, lz4_flex::compress_prepend_size(&js));
        }
    });
}

pub fn find_duplicates(t: &Tree, groups: &[Vec<u32>], cancel: &std::sync::atomic::AtomicBool) -> Vec<strata_core::dupes::DupGroup> {
    use strata_core::dupes::DupGroup;
    let hash_nodes = |nodes: &[u32], full: bool| -> FxHashMap<u32, String> {
        let mut out = FxHashMap::default();
        let mut local: Vec<(u32, String)> = Vec::new();
        let mut linux: FxHashMap<String, Vec<(u32, String)>> = FxHashMap::default();
        let key = |n: u32, p: &str| -> HashKey { (p.to_string(), t.node(n).size, t.node(n).mtime, full) };
        with_cache(|m| {
            for &n in nodes {
                let p = t.path(n);
                if let Some(h) = m.get(&key(n, &p)) {
                    out.insert(n, h.clone());
                    continue;
                }
                match t.graft_of(n) {
                    Some(g) => linux.entry(g.distro.clone()).or_default().push((n, t.linux_path(n).unwrap_or_default())),
                    None => local.push((n, p)),
                }
            }
        });
        let mut fresh: Vec<(u32, String)> = Vec::new();
        let paths: Vec<String> = local.iter().map(|x| x.1.clone()).collect();
        for ((n, _), h) in local.iter().zip(platform::hash_local(&paths, full, cancel)) {
            if let Some(h) = h {
                fresh.push((*n, h));
            }
        }
        for (distro, list) in linux {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            let paths: Vec<String> = list.iter().map(|x| x.1.clone()).collect();
            for ((n, _), h) in list.iter().zip(platform::wsl_hash(&distro, &paths, full)) {
                if let Some(h) = h {
                    fresh.push((*n, h));
                }
            }
        }
        with_cache(|m| {
            for (n, h) in fresh {
                m.insert(key(n, &t.path(n)), h.clone());
                out.insert(n, h);
            }
        });
        out
    };
    let all: Vec<u32> = groups.iter().flatten().copied().collect();
    let partial = hash_nodes(&all, false);
    let mut cands: Vec<Vec<u32>> = Vec::new();
    for g in groups {
        let mut by: FxHashMap<&str, Vec<u32>> = FxHashMap::default();
        for n in g {
            if let Some(h) = partial.get(n) {
                by.entry(h.as_str()).or_default().push(*n);
            }
        }
        cands.extend(by.into_values().filter(|v| v.len() >= 2));
    }
    cands.sort_by_key(|g| std::cmp::Reverse(t.node(g[0]).size * (g.len() as u64 - 1)));
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Vec::new();
    }
    // full hashes for the most wasteful groups within a read budget, in one batch
    // (one helper start per distro instead of one per group)
    let mut budget: u64 = 24 << 30;
    let mut chosen: Vec<Vec<u32>> = Vec::new();
    let mut out = Vec::new();
    for g in cands {
        let cost = t.node(g[0]).size * g.len() as u64;
        if cost <= budget {
            budget -= cost;
            chosen.push(g);
        } else {
            out.push(DupGroup { size: t.node(g[0]).size, nodes: g, verified: false });
        }
    }
    let all: Vec<u32> = chosen.iter().flatten().copied().collect();
    let full = hash_nodes(&all, true);
    for g in chosen {
        let mut by: FxHashMap<&str, Vec<u32>> = FxHashMap::default();
        for n in &g {
            if let Some(h) = full.get(n) {
                by.entry(h.as_str()).or_default().push(*n);
            }
        }
        for v in by.into_values().filter(|v| v.len() >= 2) {
            out.push(DupGroup { size: t.node(v[0]).size, nodes: v, verified: true });
        }
    }
    save_hash_cache();
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Vec::new();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use strata_core::tree::{TreeBuilder, TreeInfo, NONE};

    const NOW: u32 = 100_000_000;
    const DAY: u32 = 1440;

    fn entry(t: &Tree, path: &str, mode: Clean, on: bool) -> CleanEntry {
        let n = t.resolve(path).unwrap();
        CleanEntry {
            vol: 0,
            node: n,
            path: t.path(n),
            linux: None,
            bytes: t.exclusive_alloc(n),
            label: path.into(),
            mode,
            cmd: None,
            admin: false,
            group: String::new(),
            on,
            danger: None,
        }
    }

    fn job(t: &Arc<Tree>, entries: Vec<CleanEntry>, keep: &[u32], permanent: bool, sid: Option<&str>) -> Job {
        let mut snap = FxHashMap::default();
        snap.insert(0, (1u64, t.clone()));
        let mut k = FxHashMap::default();
        k.insert(0, Arc::new(keep.iter().copied().collect::<FxHashSet<u32>>()));
        Job { entries, permanent, compact: vec![], snap, keep: k, disks: vec![], user_sid: sid.map(String::from), now: NOW, demo: true }
    }

    fn removed(rep: &CleanReport) -> Vec<String> {
        let mut v: Vec<String> = rep.removed.iter().map(|r| r.path.clone()).collect();
        v.sort();
        v
    }

    #[test]
    fn age_cleanup_goes_around_other_items() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let temp = b.push(root, "Temp", flags::DIR, 0, 0, 0);
        b.push(temp, "old.tmp", 0, 1000, 4096, NOW - 30 * DAY);
        b.push(temp, "new.tmp", 0, 1000, 4096, NOW - DAY);
        for d in ["gradio", "keepme", "listed-elsewhere"] {
            let x = b.push(temp, d, flags::DIR, 0, 0, 0);
            b.push(x, "f.bin", 0, 8192, 8192, NOW - 20 * DAY);
        }
        let t = Arc::new(b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() }));
        let entries = vec![
            entry(&t, "Temp", Clean::OlderThan(7), true),
            // ticked on its own as well: removed once, counted once
            entry(&t, "Temp\\gradio", Clean::Delete, true),
            // unticked: stays, although it is old
            entry(&t, "Temp\\keepme", Clean::Delete, false),
        ];
        let elsewhere = t.resolve("Temp\\listed-elsewhere").unwrap();
        let rep = execute(&job(&t, entries, &[elsewhere], true, None));
        assert_eq!(removed(&rep), vec!["C:\\Temp\\gradio".to_string(), "C:\\Temp\\old.tmp".to_string()]);
        assert_eq!(rep.freed, 4096 + 8192);
        assert_eq!(rep.gens.get(&0), Some(&1));
    }

    #[test]
    fn recycle_bins_are_per_account() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let bin = b.push(root, "$Recycle.Bin", flags::DIR, 0, 0, 0);
        let me = b.push(bin, "S-1-5-21-1-2-3-1001", flags::DIR, 0, 0, 0);
        b.push(me, "$R1.bin", 0, 4096, 4096, NOW);
        let other = b.push(bin, "S-1-5-21-1-2-3-1002", flags::DIR, 0, 0, 0);
        b.push(other, "$R2.bin", 0, 8192, 8192, NOW);
        let t = Arc::new(b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() }));
        let entries = vec![entry(&t, "$Recycle.Bin\\S-1-5-21-1-2-3-1001", Clean::Contents, true), entry(&t, "$Recycle.Bin\\S-1-5-21-1-2-3-1002", Clean::Contents, true)];
        // the plan recycles, but nothing from a Recycle Bin goes back into one
        let rep = execute(&job(&t, entries, &[], false, Some("S-1-5-21-1-2-3-1001")));
        assert_eq!(rep.recycled, 0);
        assert_eq!(rep.freed, 4096 + 8192);
        assert_eq!(removed(&rep), vec!["C:\\$Recycle.Bin\\S-1-5-21-1-2-3-1001\\$R1.bin".to_string(), "C:\\$Recycle.Bin\\S-1-5-21-1-2-3-1002\\$R2.bin".to_string()]);
    }

    #[test]
    fn wsl_disks_are_never_swept() {
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = root;
        let d = b.push(root, "Distros", flags::DIR, 0, 0, 0);
        b.push(d, "ext4.vhdx", 0, 1 << 30, 1 << 30, NOW - 400 * DAY);
        b.push(d, "notes.txt", 0, 100, 4096, NOW - 400 * DAY);
        let t = Arc::new(b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() }));
        let mut j = job(&t, vec![entry(&t, "Distros", Clean::Delete, true)], &[], true, None);
        j.disks = vec!["C:\\Distros\\ext4.vhdx".into()];
        let rep = execute(&j);
        assert_eq!(removed(&rep), vec!["C:\\Distros\\notes.txt".to_string()]);
    }

    /// Real files, a real folder scan: only what was reviewed goes, next to a
    /// decoy whose path starts like the scanned folder.
    #[cfg(windows)]
    #[test]
    fn folder_scan_deletes_exactly_the_reviewed_paths() {
        let base = std::env::temp_dir().join(format!("strata-e2e-{}", std::process::id()));
        let root = base.join("proj");
        let decoy = base.join("projweb").join("node_modules");
        for d in [root.join("web").join("node_modules").join("pkg"), root.join("keep"), decoy.clone()] {
            std::fs::create_dir_all(&d).unwrap();
        }
        std::fs::write(root.join("web").join("node_modules").join("pkg").join("a.js"), vec![1u8; 300_000]).unwrap();
        std::fs::write(root.join("keep").join("b.txt"), vec![2u8; 50_000]).unwrap();
        std::fs::write(root.join("gone.txt"), vec![3u8; 10_000]).unwrap();
        std::fs::write(decoy.join("c.js"), vec![4u8; 20_000]).unwrap();
        let prog = strata_core::walk::Progress::default();
        let t = Arc::new(platform::scan_folder(&root.to_string_lossy(), &prog).unwrap());
        let nm = t.resolve_from(t.root, &["web", "node_modules"]).unwrap();
        assert_eq!(t.path(nm), root.join("web").join("node_modules").to_string_lossy());
        let gone = t.resolve_from(t.root, &["gone.txt"]).unwrap();
        // removed behind Strata's back after the scan
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        let e = |n: u32| CleanEntry {
            vol: 0,
            node: n,
            path: t.path(n),
            linux: None,
            bytes: t.exclusive_alloc(n),
            label: t.name(n).into(),
            mode: Clean::Delete,
            cmd: None,
            admin: false,
            group: String::new(),
            on: true,
            danger: None,
        };
        let mut j = job(&t, vec![e(nm), e(gone)], &[], true, None);
        j.demo = false;
        let rep = execute(&j);
        assert!(!root.join("web").join("node_modules").exists());
        assert!(root.join("keep").join("b.txt").exists());
        assert!(decoy.join("c.js").exists());
        assert!(rep.freed >= 300_000, "{}", rep.freed);
        assert!(rep.freed < 400_000, "missing file must not count: {}", rep.freed);
        assert_eq!(rep.errors.len(), 1, "{:?}", rep.errors);
        assert!(rep.removed.iter().any(|r| r.node == gone && r.dest == Dest::Gone));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Neighbouring files are separate files, not hard links of each other.
    #[cfg(windows)]
    #[test]
    fn folder_scan_counts_every_file_once() {
        let base = std::env::temp_dir().join(format!("strata-links-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        for i in 0..12 {
            std::fs::write(base.join(format!("f{i}.bin")), vec![i as u8; 8192]).unwrap();
        }
        let prog = strata_core::walk::Progress::default();
        let t = platform::scan_folder(&base.to_string_lossy(), &prog).unwrap();
        assert_eq!(t.node(t.root).files, 12);
        assert!(t.used() >= 12 * 8192, "{}", t.used());
        assert!(t.nodes.iter().all(|n| n.flags & flags::LINK_DUP == 0));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// "report." and "report" are different files; deleting one leaves the other.
    #[cfg(windows)]
    #[test]
    fn trailing_dot_names_are_deleted_exactly() {
        let base = std::env::temp_dir().join(format!("strata-dots-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let plain = base.join("report");
        let dotted = format!("{}\\report.", base.to_string_lossy());
        std::fs::write(&plain, vec![1u8; 9000]).unwrap();
        std::fs::write(platform::exact_path(&dotted), vec![2u8; 9000]).unwrap();
        let res = platform::delete_permanent(std::slice::from_ref(&dotted));
        assert_eq!(res, vec![None]);
        assert!(plain.exists(), "the sibling without the dot must stay");
        assert!(!platform::exists_exact(&dotted));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A file picked for being old but rewritten before the cleanup runs stays.
    #[cfg(windows)]
    #[test]
    fn age_picks_are_checked_again_before_deleting() {
        let base = std::env::temp_dir().join(format!("strata-age-{}", std::process::id()));
        let tmp = base.join("Temp");
        std::fs::create_dir_all(&tmp).unwrap();
        let month_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 86400);
        std::fs::create_dir_all(tmp.join("cache\\a\\b")).unwrap();
        for n in ["old.log", "rewritten.log", "cache\\a\\b\\old.bin"] {
            let f = std::fs::File::create(tmp.join(n)).unwrap();
            f.set_len(8192).unwrap();
            f.set_modified(month_ago).unwrap();
        }
        let set_dir_time = |d: &std::path::Path| {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_WRITE_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS
            let f = std::fs::OpenOptions::new().access_mode(0x100).custom_flags(0x0200_0000).open(d).unwrap();
            f.set_modified(month_ago).unwrap();
        };
        for d in ["cache\\a\\b", "cache\\a", "cache"] {
            set_dir_time(&tmp.join(d));
        }
        let prog = strata_core::walk::Progress::default();
        let t = Arc::new(platform::scan_folder(&base.to_string_lossy(), &prog).unwrap());
        let temp = t.resolve_from(t.root, &["Temp"]).unwrap();
        assert!(strata_core::insights::older_than(&t, temp, 7, strata_core::fmt::now_minutes()).len() == 3, "the old folder is one pick");
        // written to after the scan, also three folders down in an old folder
        std::fs::write(tmp.join("rewritten.log"), b"fresh").unwrap();
        std::fs::write(tmp.join("cache\\a\\b\\new.bin"), b"fresh").unwrap();
        set_dir_time(&tmp.join("cache\\a\\b"));
        let e = CleanEntry {
            vol: 0,
            node: temp,
            path: t.path(temp),
            linux: None,
            bytes: 16384,
            label: "Temp".into(),
            mode: Clean::OlderThan(7),
            cmd: None,
            admin: false,
            group: String::new(),
            on: true,
            danger: None,
        };
        let mut j = job(&t, vec![e], &[], true, None);
        j.demo = false;
        j.now = strata_core::fmt::now_minutes();
        let rep = execute(&j);
        assert!(!tmp.join("old.log").exists());
        assert!(tmp.join("rewritten.log").exists());
        assert!(tmp.join("cache\\a\\b\\new.bin").exists());
        assert_eq!(rep.errors.len(), 2, "{:?}", rep.errors);
        let _ = std::fs::remove_dir_all(&base);
    }
}
