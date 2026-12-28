//! What a drive's scan counted, compared with what the system reports as used.
//!
//! The difference is signed: below zero the scan counted too little, above
//! zero too much. Each known cause takes the part of it that it accounts for;
//! what is left points to something the scan got wrong.

use crate::fmt;
use crate::tree::{flags, ScanMethod, Tree, TreeInfo};
use serde::{Deserialize, Serialize};

/// Size and free space of a volume, read at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Space {
    pub total: u64,
    pub free: u64,
}

impl Space {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }
}

/// Files whose folder is gone from the file table (`$Orphaned files`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Orphans {
    pub files: u64,
    pub bytes: u64,
}

/// The figures of one scan of a drive. None: the value could not be read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeCheck {
    /// The volume right before and right after its files were read.
    pub before: Option<Space>,
    pub after: Option<Space>,
    /// Bytes on disk of everything the scan found.
    pub counted: u64,
    pub orphans: Option<Orphans>,
    /// Shadow copy storage, which the scan counted like other files.
    pub shadow_copies: Option<u64>,
    /// Clusters the file system holds back (reserved storage of Windows among
    /// them): not free, and in no file.
    pub reserved: Option<u64>,
    pub elevated: bool,
}

/// The difference and the parts of it with a known cause; they and
/// `unexplained` add up to it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Difference {
    pub bytes: i64,
    pub reserved: i64,
    pub free_change: i64,
    pub orphans: i64,
    pub unexplained: i64,
}

/// Whether `bytes` missing from (or too much for) `used` are worth showing:
/// more than 256 MB and more than 1%.
pub fn notable(bytes: u64, used: u64) -> bool {
    bytes > (256 << 20) && bytes as u128 * 100 > used as u128
}

/// `bytes` as a signed figure. A damaged volume can claim sizes no disk has:
/// they stop where sums of a few of them still fit.
fn signed(bytes: u64) -> i64 {
    bytes.min(1 << 60) as i64
}

/// The part of `rest` that a cause worth up to `most` accounts for: never
/// more than there is, and nothing when it points the other way.
fn part(rest: i64, most: i64) -> i64 {
    if rest > 0 {
        most.clamp(0, rest)
    } else {
        most.clamp(rest, 0)
    }
}

impl SizeCheck {
    /// Used space as the system reports it, the reading after the scan first.
    pub fn used(&self) -> Option<u64> {
        self.after.or(self.before).map(|s| s.used())
    }

    /// How much the used space grew (or shrank) while the scan ran.
    pub fn used_change(&self) -> Option<i64> {
        Some(signed(self.after?.used()) - signed(self.before?.used()))
    }

    pub fn difference(&self) -> Option<Difference> {
        let bytes = signed(self.counted) - signed(self.used()?);
        // certain: used for the system, in no file
        let reserved = -signed(self.reserved.unwrap_or(0));
        let mut rest = bytes - reserved;
        // files that came or went during the scan may be on one side only
        let free_change = part(rest, -self.used_change().unwrap_or(0));
        rest -= free_change;
        // counted already, so nothing is missing because of them; but a file deleted
        // during the scan can look like one, and is then counted without being there
        let orphans = part(rest, self.orphans.map_or(0, |o| signed(o.bytes)));
        Some(Difference { bytes, reserved, free_change, orphans, unexplained: rest - orphans })
    }

    /// Bytes counted beyond the used space, when they are worth a note.
    pub fn surplus(&self) -> Option<u64> {
        let used = self.used()?;
        self.counted.checked_sub(used).filter(|&d| notable(d, used))
    }

    /// What the interface says about a surplus: how much, and what may be behind it.
    pub fn surplus_note(&self) -> Option<String> {
        let (more, used, d) = (self.surplus()?, self.used()?, self.difference()?);
        let mut s = format!("The scan counted {} more than the {} Windows reports as used, so some sizes on this drive are too high.", fmt::size(more), fmt::size(used));
        if d.free_change > 0 {
            s.push_str(&format!("\n{} may be files deleted while the scan ran.", fmt::size(d.free_change as u64)));
        }
        if d.orphans > 0 {
            s.push_str(&format!("\n{} may be orphaned files that are gone already.", fmt::size(d.orphans as u64)));
        }
        if d.reserved < 0 {
            s.push_str(&format!("\nThe real surplus is larger: {} of the used space is reserved and in no file.", fmt::size(d.reserved.unsigned_abs())));
        }
        if d.unexplained == d.bytes {
            s.push_str("\nNone of the causes Strata checks accounts for it.");
        } else if d.unexplained > 0 {
            s.push_str(&format!("\n{} has no known cause.", fmt::size(d.unexplained as u64)));
        }
        s.push_str("\nRescan the drive (F5). If it stays, Settings \u{203a} Diagnostics saves the figures for a bug report.");
        Some(s)
    }

    /// The figures for the diagnostics and reports; `info` is the scan's.
    /// What could not be read is null and named, with the reason, in `not_read`.
    pub fn json(&self, info: &TreeInfo) -> serde_json::Value {
        let d = self.difference();
        let pct = d.zip(self.used()).filter(|x| x.1 > 0).map(|(d, u)| (d.bytes as f64 / u as f64 * 10_000.0).round() / 100.0);
        let mut not_read = serde_json::Map::new();
        for (missing, what, why) in [
            (self.before.is_none(), "used_before", "the system did not report it"),
            (self.after.is_none(), "used_after", "the system did not report it"),
            (self.orphans.is_none(), "orphaned_files", "only a scan of the file table sees them"),
            (self.shadow_copies.is_none(), "shadow_copies", "System Volume Information could not be opened"),
            (self.reserved.is_none(), "reserved_storage", "the system did not report it"),
        ] {
            if missing {
                not_read.insert(what.into(), why.into());
            }
        }
        if info.errors > 0 {
            not_read.insert("unreadable_folders.bytes".into(), "the folders could not be opened".into());
        }
        serde_json::json!({
            "scan_method": format!("{:?}", info.method),
            "elevated": self.elevated,
            "used_before": self.before.map(|s| s.used()),
            "used_after": self.after.map(|s| s.used()),
            "counted": self.counted,
            "difference": d.map(|d| d.bytes),
            "difference_pct": pct,
            // `explains`: the part of the difference each accounts for
            "causes": {
                "unreadable_folders": { "count": info.errors, "bytes": (info.errors == 0).then_some(0) },
                "orphaned_files": self.orphans.map(|o| serde_json::json!({ "files": o.files, "bytes": o.bytes, "explains": d.map(|d| d.orphans) })),
                // in `counted`, so no part of the difference
                "shadow_copies": self.shadow_copies.map(|b| serde_json::json!({ "bytes": b, "explains": 0 })),
                "reserved_storage": self.reserved.map(|b| serde_json::json!({ "bytes": b, "explains": d.map(|d| d.reserved) })),
                "used_change_during_scan": self.used_change().map(|b| serde_json::json!({ "bytes": b, "explains": d.map(|d| d.free_change) })),
            },
            "unexplained": d.map(|d| d.unexplained),
            "not_read": not_read,
        })
    }
}

/// The shadow copy storage among the files of `t`. None when the folder that
/// holds it could not be opened.
pub(crate) fn shadow_copies(t: &Tree) -> Option<u64> {
    // the storage files are named {snapshot}{this}, the catalog just {this}
    const VSS: &[u8] = b"{3808876b-c176-4e48-b7ae-04046e6cc752}";
    if t.node(t.root).flags & flags::ERROR != 0 {
        return None;
    }
    let Some(dir) = t.find_child_ci(t.root, "System Volume Information") else {
        return Some(0);
    };
    if t.node(dir).flags & flags::ERROR != 0 {
        return None;
    }
    let is_vss = |n: &[u8]| n.len() >= VSS.len() && n[n.len() - VSS.len()..].eq_ignore_ascii_case(VSS);
    Some(t.children(dir).iter().filter(|&&c| !t.is_dir(c) && is_vss(t.name_bytes(c))).map(|&c| t.node(c).alloc).sum())
}

fn orphans(t: &Tree) -> Option<Orphans> {
    // the walker lists folders: a file in none of them is out of its sight
    (t.info.method == ScanMethod::Mft).then(|| {
        let at = t.children(t.root).iter().map(|&c| t.node(c)).find(|n| n.flags & flags::ORPHANS != 0);
        at.map_or(Orphans { files: 0, bytes: 0 }, |n| Orphans { files: n.files as u64, bytes: n.alloc })
    })
}

/// Completes the scan of a whole drive: records the size check and adds the
/// pseudo nodes that make the root show the whole volume (free space, and
/// used space the scan did not find). `known` is the size the drive was
/// listed with, shown when it can no longer be read.
pub fn finish_volume(mut tree: Tree, before: Option<Space>, after: Option<Space>, reserved: Option<u64>, known: Space, elevated: bool) -> Tree {
    let check = SizeCheck { before, after, counted: tree.used(), orphans: orphans(&tree), shadow_copies: shadow_copies(&tree), reserved, elevated };
    let now = after.or(before).unwrap_or(known);
    (tree.info.total_bytes, tree.info.free_bytes) = (now.total, now.free);
    // an outdated size would make up a gap
    if let Some(used) = check.used() {
        let gap = used.saturating_sub(check.counted);
        if notable(gap, used) {
            tree.add_virtual_child(tree.root, "Unaccounted space", flags::UNACCOUNTED, 0, gap);
        }
    }
    if now.free > 0 {
        tree.add_virtual_child(tree.root, "Free space", flags::FREE, 0, now.free);
    }
    tree.info.check = Some(check);
    tree
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::{TreeBuilder, NONE};

    const GB: u64 = 1 << 30;
    const MB: u64 = 1 << 20;
    const G: i64 = GB as i64;
    const TOTAL: u64 = 1000 * GB;

    fn used(b: u64) -> Option<Space> {
        Some(Space { total: TOTAL, free: TOTAL - b })
    }

    /// A drive with 90 GB of files, 6 GB of shadow copies and, for a file table scan, 4 GB of orphans.
    fn drive(method: ScanMethod, svi: u32) -> Tree {
        let mut b = TreeBuilder::new(true);
        let r = b.push(NONE, "C:", flags::DIR | flags::FS_ROOT, 0, 0, 0);
        b.root = r;
        b.push(r, "data.bin", 0, 90 * GB, 90 * GB, 0);
        let s = b.push(r, "System Volume Information", flags::DIR | svi, 0, 0, 0);
        if svi & flags::ERROR == 0 {
            b.push(s, "{0a1b}{3808876B-C176-4E48-B7AE-04046E6CC752}", 0, 6 * GB, 6 * GB, 0);
            b.push(s, "tracking.log", 0, GB, 0, 0);
        }
        if method == ScanMethod::Mft {
            let o = b.push(r, "$Orphaned files", flags::DIR | flags::VIRTUAL | flags::ORPHANS, 0, 0, 0);
            b.push(o, "lost.bin", 0, 4 * GB, 4 * GB, 0);
        }
        b.finalize(TreeInfo { root_path: "C:\\".into(), method, errors: (svi & flags::ERROR != 0) as u64, ..Default::default() })
    }

    fn child(t: &Tree, f: u32) -> Option<u64> {
        t.children(t.root).iter().map(|&c| t.node(c)).find(|n| n.flags & f != 0).map(|n| n.alloc)
    }

    fn adds_up(d: Difference) -> Difference {
        assert_eq!(d.reserved + d.free_change + d.orphans + d.unexplained, d.bytes, "{d:?}");
        d
    }

    const KNOWN: Space = Space { total: TOTAL, free: 1 };

    #[test]
    fn a_matching_drive_has_no_difference() {
        let t = finish_volume(drive(ScanMethod::Mft, 0), used(100 * GB), used(100 * GB), Some(0), KNOWN, true);
        let c = t.info.check.clone().unwrap();
        assert_eq!((c.counted, c.orphans, c.shadow_copies), (100 * GB, Some(Orphans { files: 1, bytes: 4 * GB }), Some(6 * GB)));
        assert_eq!(adds_up(c.difference().unwrap()), Difference::default());
        assert_eq!((c.surplus(), child(&t, flags::UNACCOUNTED), child(&t, flags::FREE)), (None, None, Some(900 * GB)));
        assert_eq!((t.info.total_bytes, t.info.free_bytes), (TOTAL, 900 * GB));
        let j = c.json(&t.info);
        assert_eq!((&j["difference"], &j["difference_pct"], &j["unexplained"]), (&0.into(), &0.0.into(), &0.into()));
        assert_eq!((&j["scan_method"], &j["elevated"]), (&"Mft".into(), &true.into()));
        assert_eq!(j["causes"]["unreadable_folders"], serde_json::json!({ "count": 0, "bytes": 0 }));
        assert_eq!(j["not_read"], serde_json::json!({}));
    }

    #[test]
    fn too_little_is_negative_and_shown_as_unaccounted() {
        // 20 GB missing: 7 reserved, 3 written while the scan ran
        let t = finish_volume(drive(ScanMethod::Mft, 0), used(117 * GB), used(120 * GB), Some(7 * GB), KNOWN, true);
        let c = t.info.check.clone().unwrap();
        // orphans are counted already: they explain nothing that is missing
        assert_eq!(adds_up(c.difference().unwrap()), Difference { bytes: -20 * G, reserved: -7 * G, free_change: -3 * G, orphans: 0, unexplained: -10 * G });
        assert_eq!((c.surplus_note(), child(&t, flags::UNACCOUNTED), child(&t, flags::FREE)), (None, Some(20 * GB), Some(880 * GB)));
        // the pseudo node is no part of what was counted
        assert_eq!((c.counted, t.used()), (100 * GB, 120 * GB));
        let j = c.json(&t.info);
        assert_eq!((j["difference"].as_i64(), j["difference_pct"].as_f64()), (Some(-20 * G), Some(-16.67)));
        assert_eq!((j["used_before"].as_u64(), j["used_after"].as_u64()), (Some(117 * GB), Some(120 * GB)));
        assert_eq!(j["causes"]["used_change_during_scan"], serde_json::json!({ "bytes": 3 * GB, "explains": -3 * G }));
    }

    #[test]
    fn too_much_is_positive_and_worth_a_note() {
        // 12 GB too much: 5 deleted while the scan ran, 4 perhaps in orphans
        let t = finish_volume(drive(ScanMethod::Mft, 0), used(93 * GB), used(88 * GB), Some(0), KNOWN, true);
        let c = t.info.check.clone().unwrap();
        assert_eq!(adds_up(c.difference().unwrap()), Difference { bytes: 12 * G, reserved: 0, free_change: 5 * G, orphans: 4 * G, unexplained: 3 * G });
        assert_eq!((c.surplus(), child(&t, flags::UNACCOUNTED)), (Some(12 * GB), None));
        let note = c.surplus_note().unwrap();
        for s in ["counted 12.0 GB more than the 88.0 GB", "5.00 GB may be files deleted", "4.00 GB may be orphaned", "3.00 GB has no known cause"] {
            assert!(note.contains(s), "{s}: {note}");
        }
        assert!(!note.contains("reserved"));
        let j = c.json(&t.info);
        assert_eq!((j["difference"].as_i64(), j["unexplained"].as_i64()), (Some(12 * G), Some(3 * G)));
        assert_eq!(j["causes"]["orphaned_files"], serde_json::json!({ "files": 1, "bytes": 4 * GB, "explains": 4 * G }));
        // reserved space makes a surplus larger than it looks
        let more = SizeCheck { reserved: Some(7 * GB), ..c };
        assert_eq!(adds_up(more.difference().unwrap()), Difference { bytes: 12 * G, reserved: -7 * G, free_change: 5 * G, orphans: 4 * G, unexplained: 10 * G });
        assert!(more.surplus_note().unwrap().contains("7.00 GB of the used space is reserved"));
    }

    #[test]
    fn causes_explain_no_more_than_there_is() {
        let c = SizeCheck { before: used(100 * GB), after: used(110 * GB), counted: 108 * GB, orphans: Some(Orphans { files: 1, bytes: GB }), ..Default::default() };
        // written before the scan came by, most of it
        assert_eq!(adds_up(c.difference().unwrap()), Difference { bytes: -2 * G, free_change: -2 * G, ..Default::default() });
        // growth during the scan is no reason to count too much
        let c = SizeCheck { counted: 115 * GB, orphans: None, ..c };
        assert_eq!(adds_up(c.difference().unwrap()), Difference { bytes: 5 * G, unexplained: 5 * G, ..Default::default() });
    }

    #[test]
    fn impossible_sizes_still_count_as_too_much() {
        // a damaged record: the totals of a tree stop at the top
        for counted in [u64::MAX, 1 << 63] {
            let c = SizeCheck { after: used(100 * GB), counted, orphans: Some(Orphans { files: 1, bytes: u64::MAX }), reserved: Some(u64::MAX), ..Default::default() };
            assert!(adds_up(c.difference().unwrap()).bytes > 0 && c.surplus_note().is_some());
        }
    }

    #[test]
    fn the_limits_are_the_same_both_ways() {
        assert!(!notable(256 * MB, GB) && notable(256 * MB + 1, GB));
        assert!(!notable(GB, 100 * GB) && notable(GB + 1, 100 * GB));
        assert!(notable(u64::MAX / 2, u64::MAX / 2) && notable(GB, 0));
        let c = |counted| SizeCheck { after: used(100 * GB), counted, ..Default::default() }.surplus();
        assert_eq!((c(101 * GB), c(101 * GB + 1), c(50 * GB)), (None, Some(GB + 1), None));
        let note = SizeCheck { after: used(100 * GB), counted: 150 * GB, ..Default::default() }.surplus_note().unwrap();
        assert!(note.contains("None of the causes") && !note.contains("no known cause"), "{note}");
    }

    #[test]
    fn what_could_not_be_read_is_not_zero() {
        // a walk without administrator rights
        let t = finish_volume(drive(ScanMethod::Walk, flags::ERROR), None, used(100 * GB), None, KNOWN, false);
        let c = t.info.check.clone().unwrap();
        assert_eq!((c.counted, c.orphans, c.shadow_copies, c.used_change()), (90 * GB, None, None, None));
        let j = c.json(&t.info);
        assert_eq!((j["difference"].as_i64(), j["elevated"].as_bool()), (Some(-10 * G), Some(false)));
        assert!(j["used_before"].is_null());
        for k in ["orphaned_files", "shadow_copies", "reserved_storage", "used_change_during_scan"] {
            assert!(j["causes"].as_object().unwrap().contains_key(k) && j["causes"][k].is_null(), "{k}");
        }
        assert_eq!(j["causes"]["unreadable_folders"], serde_json::json!({ "count": 1, "bytes": null }));
        let named: Vec<&str> = j["not_read"].as_object().unwrap().keys().map(|k| k.as_str()).collect();
        assert_eq!(named, ["orphaned_files", "reserved_storage", "shadow_copies", "unreadable_folders.bytes", "used_before"]);
        // the reading before the scan stands in for the one after
        let t = finish_volume(drive(ScanMethod::Walk, 0), used(96 * GB), None, None, KNOWN, false);
        let c = t.info.check.unwrap();
        assert_eq!((c.difference().unwrap().bytes, c.shadow_copies), (0, Some(6 * GB)));
    }

    #[test]
    fn without_a_reading_nothing_is_compared() {
        // the size the drive was listed with is shown, but makes no gap
        let t = finish_volume(drive(ScanMethod::Mft, 0), None, None, None, Space { total: TOTAL, free: 700 * GB }, true);
        assert_eq!((t.info.total_bytes, t.info.free_bytes), (TOTAL, 700 * GB));
        assert_eq!((child(&t, flags::UNACCOUNTED), child(&t, flags::FREE)), (None, Some(700 * GB)));
        let c = t.info.check.clone().unwrap();
        assert_eq!((c.difference(), c.surplus()), (None, None));
        let j = c.json(&t.info);
        assert!(j["difference"].is_null() && j["difference_pct"].is_null() && j["unexplained"].is_null());
        assert_eq!(j["counted"].as_u64(), Some(100 * GB));
    }
}
