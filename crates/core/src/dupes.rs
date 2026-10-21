//! Duplicate detection: size groups → sampled hash → full hash (within a
//! read budget). Works across grafted WSL disks so the same model weights
//! downloaded on Windows and inside Linux are found.

use crate::fmt;
use crate::insights::{Category, Clean, Cmd, Insight, Item, Safety};
use crate::tree::{flags, Tree};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DupGroup {
    pub size: u64,
    pub nodes: Vec<u32>,
    /// Full-content hash verified (otherwise a sampled-hash match).
    pub verified: bool,
}

/// Groups of at least two files with the same logical size, largest waste first.
pub fn size_groups(t: &Tree, min: u64, max_files: usize) -> Vec<Vec<u32>> {
    let mut by: FxHashMap<u64, Vec<u32>> = FxHashMap::default();
    // Skip OS and app install locations: duplicates there are owned by installers.
    let deny_win = ["windows", "program files", "program files (x86)", "$recycle.bin", "system volume information", "programdata", "recovery", "$winreagent"];
    let deny_linux = ["usr", "lib", "lib64", "bin", "sbin", "snap", "boot", "etc", "proc", "sys"];
    let mut skip: rustc_hash::FxHashSet<u32> = rustc_hash::FxHashSet::default();
    for &c in t.children(t.root) {
        if deny_win.contains(&t.name(c).to_ascii_lowercase().as_str()) {
            skip.insert(c);
        }
    }
    for g in &t.grafts {
        for &c in t.children(g.fs_root) {
            if deny_linux.contains(&t.name(c)) {
                skip.insert(c);
            }
        }
        if let Some(d) = t.resolve_from(g.fs_root, &["var", "lib", "docker"]) {
            skip.insert(d);
        }
    }
    let mut stack = vec![t.root];
    let mut files: Vec<u32> = Vec::new();
    while let Some(d) = stack.pop() {
        for &c in t.children(d) {
            if skip.contains(&c) {
                continue;
            }
            let nd = t.node(c);
            if nd.flags & flags::DELETED != 0 {
                continue;
            }
            if nd.child_count > 0 {
                stack.push(c);
            }
            if !nd.is_dir() {
                files.push(c);
            }
        }
    }
    for id in files {
        let nd = t.node(id);
        if nd.size < min {
            continue;
        }
        // reading an online-only or offline file would recall it
        if nd.flags & (flags::LINK_DUP | flags::CLOUD | flags::OFFLINE | flags::VIRTUAL | flags::SYSTEM | flags::SPARSE | flags::SYMLINK | flags::CONTAINER) != 0 {
            continue;
        }
        by.entry(nd.size).or_default().push(id);
    }
    let mut groups: Vec<Vec<u32>> = by.into_values().filter(|v| v.len() >= 2).collect();
    groups.sort_by_key(|g| std::cmp::Reverse(t.node(g[0]).size * (g.len() as u64 - 1)));
    let mut total = 0usize;
    groups.retain(|g| {
        total += g.len();
        total <= max_files
    });
    groups
}

/// The folder a duplicate belongs to as a whole: a Hugging Face repo
/// (`models--org--name`) or an LM Studio repo. `None` for loose files.
struct Unit {
    node: u32,
    label: String,
    /// `hf cache rm` id for Hugging Face repos.
    hf: Option<String>,
}

fn unit_of(t: &Tree, n: u32) -> Option<Unit> {
    let mut cur = t.parent(n);
    let mut depth = 0;
    while let Some(c) = cur {
        let nm = t.name(c);
        for (prefix, kind) in [("models--", "model"), ("datasets--", "dataset")] {
            if let Some(rest) = nm.strip_prefix(prefix) {
                let repo = rest.replacen("--", "/", 1);
                return Some(Unit { node: c, label: repo.clone(), hf: Some(format!("{kind}/{repo}")) });
            }
        }
        if nm.eq_ignore_ascii_case(".lmstudio") || nm.eq_ignore_ascii_case("lm-studio") {
            let repo = t.parent(n)?;
            let publisher = t.parent(repo)?;
            return Some(Unit { node: repo, label: format!("{}/{}", t.name(publisher), t.name(repo)), hf: None });
        }
        depth += 1;
        if depth > 16 {
            break;
        }
        cur = t.parent(c);
    }
    None
}

fn side(t: &Tree, n: u32) -> String {
    match t.graft_of(n) {
        Some(g) => format!("WSL {}", g.distro),
        None if t.info.linux => "Linux".into(),
        None => "Windows".into(),
    }
}

/// Turns confirmed groups into an insight. The copy kept is the oldest
/// Windows copy (or the oldest overall). Copies inside a Hugging Face or
/// LM Studio repo are listed per repo, since deleting single shards only
/// makes the tool download them again.
pub fn insight(t: &Tree, groups: &[DupGroup], now: u32, min: u64) -> Option<Insight> {
    let mut items: Vec<Item> = Vec::new();
    // item node -> (extra copies in it, its group has copies on both sides of WSL)
    let mut copies: FxHashMap<u32, (usize, bool)> = FxHashMap::default();
    // unit node -> (item index)
    let mut unit_items: FxHashMap<u32, usize> = FxHashMap::default();
    for g in groups {
        let mut nodes: Vec<u32> = g.nodes.iter().copied().filter(|&n| t.node(n).flags & flags::DELETED == 0).collect();
        if nodes.len() < 2 {
            continue;
        }
        let has_linux = nodes.iter().any(|&n| t.node(n).flags & flags::LINUX != 0);
        let has_win = nodes.iter().any(|&n| t.node(n).flags & flags::LINUX == 0);
        // the copy kept: one a cloud provider syncs (deleting it there deletes it everywhere),
        // then the Windows one, the oldest, the shortest path
        nodes.sort_by_key(|&n| (t.node(n).flags & flags::SYNCED == 0, t.node(n).flags & flags::LINUX != 0, t.node(n).mtime, t.path(n).len()));
        let keep = nodes[0];
        let keep_side = side(t, keep);
        let how_sure = if g.verified { "identical content" } else { "same size and sampled content" };
        for &n in &nodes[1..] {
            let nd = t.node(n);
            let n_side = side(t, n);
            let unit = unit_of(t, n);
            let c = copies.entry(unit.as_ref().map_or(n, |u| u.node)).or_default();
            *c = (c.0 + 1, c.1 || (has_linux && has_win));
            if let Some(u) = unit {
                if let Some(&ix) = unit_items.get(&u.node) {
                    let it = &mut items[ix];
                    it.bytes += nd.alloc;
                    it.size = it.bytes;
                    continue;
                }
                let where_keep = if keep_side == n_side { "another folder".to_string() } else { keep_side.clone() };
                let mut it = Item {
                    node: u.node,
                    bytes: nd.alloc,
                    size: nd.alloc,
                    label: format!("{} · {n_side}", u.label),
                    note: format!("{how_sure} with the copy on {where_keep}"),
                    mtime: t.node(u.node).mtime,
                    selected: false,
                    clean: Clean::Delete,
                    cmd: None,
                    admin: false,
                    shared: 0,
                    mode_label: String::new(),
                    alts: Vec::new(),
                    keep: Vec::new(),
                };
                if let Some(id) = u.hf.as_ref().filter(|id| crate::insights::plain_token(id)) {
                    // HF_HUB_CACHE names the hub this copy is in, which need not be the default one
                    let linux = t.graft_of(n).map(|g| g.distro.clone());
                    let hub = t.parent(u.node).map(|h| if linux.is_some() { t.linux_path(h).unwrap_or_default() } else { t.path(h) }).unwrap_or_default();
                    let text = match linux {
                        Some(_) => "HF_HUB_CACHE={envpath} hf cache rm {id} -y",
                        None => "$env:HF_HUB_CACHE = {envpath}; hf cache rm {id} -y; Remove-Item Env:HF_HUB_CACHE",
                    };
                    if let Some(text) = crate::insights::fill_cmd(text, linux.is_some(), &[("envpath", &hub), ("id", id)]) {
                        it.clean = Clean::Command;
                        let shell = match linux {
                            Some(d) => format!("wsl:{d}"),
                            None => "powershell".into(),
                        };
                        it.cmd = Some(Cmd { text, shell, admin: false });
                    }
                }
                unit_items.insert(u.node, items.len());
                items.push(it);
                continue;
            }
            let parent = t.parent(n).map(|p| t.name(p).to_string()).unwrap_or_default();
            let mut note = if n_side != keep_side { format!("{how_sure} with the copy on {keep_side}") } else { format!("{how_sure} with {}", t.rel_path(t.root, keep)) };
            if nd.flags & flags::SYNCED != 0 {
                note.push_str(" · synced: deleting it deletes it in the cloud too");
            }
            items.push(Item {
                node: n,
                bytes: nd.alloc,
                size: nd.alloc,
                label: format!("{parent} \u{203a} {}", t.name(n)),
                note,
                mtime: nd.mtime,
                selected: false,
                clean: Clean::Delete,
                cmd: None,
                admin: false,
                shared: 0,
                mode_label: String::new(),
                alts: Vec::new(),
                keep: Vec::new(),
            });
        }
    }
    // the size threshold as on every card; copies are never split per side
    crate::insights::hide_small(&mut items, min, |_| ());
    if items.is_empty() {
        return None;
    }
    items.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    let _ = now;
    let waste: u64 = items.iter().map(|i| i.bytes).sum();
    let files: usize = items.iter().filter_map(|i| copies.get(&i.node)).map(|c| c.0).sum();
    let cross = items.iter().any(|i| copies.get(&i.node).is_some_and(|c| c.1));
    let repos = items.iter().filter(|i| unit_items.contains_key(&i.node)).count();
    let mut summary = format!("{} wasted by {files} extra cop{}", fmt::size(waste), if files == 1 { "y" } else { "ies" });
    if repos > 0 {
        summary.push_str(&format!(" · {repos} model repo{} stored twice", if repos == 1 { "" } else { "s" }));
    }
    if cross {
        summary.push_str(" · on both Windows and WSL");
    }
    Some(Insight {
        id: "duplicates".into(),
        title: "Duplicate files".into(),
        summary,
        what: "Files with identical content stored more than once. Hard links are not counted: they already share their bytes.".into(),
        how: "Keep one copy. For models used from both Windows and WSL, keep them on one side and point the other side's cache there (for example HF_HOME); reading Windows files from WSL through /mnt/c is slower than the Linux disk. On the same NTFS volume, a hard link (`New-Item -ItemType HardLink`) keeps both paths with one copy of the bytes.".into(),
        category: Category::Duplicates,
        safety: Safety::Review,
        bytes: waste,
        items,
        cmd: None,
        cmds: Vec::new(),
        link: None,
        score: waste as f64 * 0.5,
        // copies on both sides of the WSL boundary are the point: never split per distro
        distro: None,
    })
}

/// Demo / fallback: groups by identical name and size (no file access).
pub fn by_name_and_size(t: &Tree, groups: &[Vec<u32>]) -> Vec<DupGroup> {
    let mut out = Vec::new();
    for g in groups {
        let mut by: FxHashMap<&str, Vec<u32>> = FxHashMap::default();
        for &n in g {
            by.entry(t.name(n)).or_default().push(n);
        }
        for (_, v) in by {
            if v.len() >= 2 {
                out.push(DupGroup { size: t.node(v[0]).size, nodes: v, verified: false });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_copies_are_removed_from_their_own_hub() {
        let (t, e) = crate::demo::build(42);
        let g = size_groups(&t, 32 << 20, 6000);
        let ins = insight(&t, &by_name_and_size(&t, &g), e.now, e.min_bytes).expect("duplicates");
        let it = ins.items.iter().find(|i| i.label.starts_with("Qwen/Qwen3-8B")).expect("model copy");
        let c = it.cmd.as_ref().unwrap();
        assert_eq!((c.text.as_str(), c.shell.as_str()), ("HF_HUB_CACHE=/home/sam/.cache/huggingface/hub hf cache rm model/Qwen/Qwen3-8B -y", "wsl:Ubuntu-24.04"));
    }

    #[test]
    fn the_synced_copy_is_kept_and_small_copies_follow_the_threshold() {
        use crate::tree::{TreeBuilder, TreeInfo, NONE};
        const MB: u64 = 1 << 20;
        let mut b = TreeBuilder::new(true);
        let r = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        let me = b.push(r, "Users", flags::DIR, 0, 0, 0);
        let me = b.push(me, "me", flags::DIR, 0, 0, 0);
        let synced = flags::REPARSE | flags::SYNCED;
        let od = b.push(me, "OneDrive", flags::DIR | synced, 0, 0, 0);
        let dl = b.push(me, "Downloads", flags::DIR, 0, 0, 0);
        // the OneDrive copy is the newer one, yet the one kept
        b.push(dl, "a.iso", 0, 100 * MB, 100 * MB, 10);
        b.push(od, "a.iso", synced, 100 * MB, 100 * MB, 20);
        b.push(dl, "b.zip", 0, 80 * MB, 80 * MB, 10);
        b.push(od, "b.zip", synced, 80 * MB, 80 * MB, 20);
        let old = b.push(od, "old", flags::DIR | synced, 0, 0, 0);
        b.push(old, "b.zip", synced, 80 * MB, 80 * MB, 30);
        b.push(dl, "x.bin", 0, 40 * MB, 40 * MB, 10);
        b.push(od, "x.bin", 0, 40 * MB, 40 * MB, 20);
        let t = b.finalize(TreeInfo { root_path: "C:\\".into(), ..Default::default() });
        let groups: Vec<DupGroup> = ["a.iso", "b.zip", "x.bin"]
            .iter()
            .map(|n| {
                let nodes: Vec<u32> = (0..t.nodes.len() as u32).filter(|&i| t.name(i) == *n).collect();
                DupGroup { size: t.node(nodes[0]).size, nodes, verified: true }
            })
            .collect();
        let rows = |ins: &Insight| {
            let mut v = ins.items.iter().map(|i| t.rel_path(t.root, i.node)).collect::<Vec<_>>();
            v.sort();
            v
        };
        let ins = insight(&t, &groups, 0, 64 * MB).unwrap();
        // the 40 MB copy alone is under the threshold
        assert_eq!(rows(&ins), ["Users\\me\\Downloads\\a.iso", "Users\\me\\Downloads\\b.zip", "Users\\me\\OneDrive\\old\\b.zip"]);
        assert!(ins.summary.starts_with("260 MB wasted by 3 extra copies"), "{}", ins.summary);
        // a second synced copy says what deleting it does
        for it in &ins.items {
            assert_eq!(it.note.ends_with("deletes it in the cloud too"), t.name(t.parent(it.node).unwrap()) == "old", "{}", it.note);
        }
        let ins = insight(&t, &groups, 0, MB).unwrap();
        assert_eq!(ins.items.len(), 4);
        assert!(ins.summary.starts_with("300 MB wasted by 4 extra copies"), "{}", ins.summary);
        assert!(insight(&t, &groups, 0, 400 * MB).is_none());
    }
}
