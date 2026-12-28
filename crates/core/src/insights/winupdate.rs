//! Windows Update's download folder: which downloaded cumulative updates the
//! running Windows already has, and which it has yet to install.
//!
//! Each update is a folder named by a hash in `SoftwareDistribution\Download`.
//! A cumulative update leaves `Package_for_RollupFix~~amd64~~26100.9711.1.30`
//! in it, named after the build and revision it brings Windows to, next to the
//! `Windows11.0-KB…` files it came as.

use crate::tree::{flags, Tree};

/// The Windows Strata runs on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunningWindows {
    /// Its folder ("C:\\Windows").
    pub dir: String,
    pub build: u32,
    /// Update build revision: the 9711 of 26300.9711.
    pub ubr: u32,
}

/// Builds serviced by the same updates: the later ones are the first with an
/// enablement package, so their updates carry the first one's build number.
const SAME_UPDATES: &[&[u32]] = &[&[19041, 19042, 19043, 19044, 19045], &[22621, 22631], &[26100, 26200, 26300]];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    /// Windows is at the update's revision or a later one.
    Installed,
    /// It would take Windows to a later revision or build.
    Pending,
}

/// A downloaded cumulative update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Update {
    pub node: u32,
    /// Build and revision it brings Windows to.
    pub version: (u32, u32),
    /// Its KB numbers, as the files name them.
    pub kbs: Vec<String>,
    pub state: State,
}

impl RunningWindows {
    /// Whether an update to `version` is installed; None when its build number
    /// does not tell (another Windows version's update).
    fn state(&self, (build, revision): (u32, u32)) -> Option<State> {
        let same = build == self.build || SAME_UPDATES.iter().any(|f| f.contains(&build) && f.contains(&self.build));
        match same {
            true if revision <= self.ubr => Some(State::Installed),
            true => Some(State::Pending),
            false if build > self.build => Some(State::Pending),
            false => None,
        }
    }
}

/// Build and revision in the name of a cumulative update's package:
/// `Package_for_RollupFix~~amd64~~26100.9711.1.30`, also with the publisher's
/// key between the first two `~`.
fn rollup_version(name: &str) -> Option<(u32, u32)> {
    const PRE: &str = "Package_for_RollupFix~";
    if !name.get(..PRE.len())?.eq_ignore_ascii_case(PRE) {
        return None;
    }
    let mut v = name.rsplit('~').next()?.split('.');
    Some((v.next()?.parse().ok()?, v.next()?.parse().ok()?))
}

/// The KB number in `Windows11.0-KB5127648-x64.mumx.esd`.
fn kb_number(name: &str) -> Option<String> {
    let rest = name.get(..7).filter(|p| p.eq_ignore_ascii_case("windows")).map(|_| &name[7..])?;
    let at = rest.to_ascii_lowercase().find("-kb")? + 3;
    let digits: String = rest[at..].chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then(|| format!("KB{digits}"))
}

/// The cumulative updates in the download folder `dir`. A folder that holds
/// several (an update and the checkpoint it builds on) counts as its latest.
/// Other downloads, and updates `RunningWindows::state` cannot place, are left out.
pub(super) fn updates(t: &Tree, dir: u32, win: &RunningWindows) -> Vec<Update> {
    let live = |n: u32| t.node(n).flags & (flags::DELETED | flags::VIRTUAL) == 0;
    let mut out = Vec::new();
    for &node in t.children(dir).iter().filter(|&&c| t.is_dir(c) && live(c)) {
        let inside = || t.children(node).iter().copied().filter(|&c| live(c));
        let Some(version) = inside().filter_map(|c| rollup_version(t.name(c))).max() else { continue };
        let Some(state) = win.state(version) else { continue };
        // unpacked updates name themselves in Metadata, packed ones by their files
        let meta = t.find_child_ci(node, "Metadata");
        let mut kbs: Vec<String> = inside().chain(meta.iter().flat_map(|&m| t.children(m).iter().copied().filter(|&c| live(c)))).filter_map(|c| kb_number(t.name(c))).collect();
        kbs.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then(b.cmp(a)));
        kbs.dedup();
        out.push(Update { node, version, kbs, state });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_packages_and_files() {
        assert_eq!(rollup_version("Package_for_RollupFix~~amd64~~26100.9711.1.30"), Some((26100, 9711)));
        assert_eq!(rollup_version("package_for_rollupfix~31bf3856ad364e35~arm64~~22621.4317.1.6"), Some((22621, 4317)));
        for n in ["Package_for_DotNetRollup~~amd64~~10.0.9277.1", "Package_for_RollupFix", "Package_for_RollupFix~~amd64~~", "Metadata", "Päckage_for_RollupFix~1.2", ""] {
            assert_eq!(rollup_version(n), None, "{n}");
        }
        assert_eq!(kb_number("Windows11.0-KB5127648-x64.mumx.esd").as_deref(), Some("KB5127648"));
        assert_eq!(kb_number("windows10.0-kb5031356-x64_cab").as_deref(), Some("KB5031356"));
        for n in ["SSU-26100.1738-x64.cab", "Windows11.0-KB-x64", "KB5127648", "Wïndows-KB1", ""] {
            assert_eq!(kb_number(n), None, "{n}");
        }
    }

    #[test]
    fn revisions_compare_within_builds_that_share_updates() {
        let win = |build, ubr| RunningWindows { dir: "C:\\Windows".into(), build, ubr };
        // 26H2 (26300) gets the updates of 24H2 (26100)
        assert_eq!(win(26300, 9711).state((26100, 9711)), Some(State::Installed));
        assert_eq!(win(26300, 9711).state((26100, 1742)), Some(State::Installed));
        assert_eq!(win(26300, 9711).state((26100, 10251)), Some(State::Pending));
        assert_eq!(win(19045, 5000).state((19041, 4999)), Some(State::Installed));
        // a build of its own, and an upgrade to a later one
        assert_eq!(win(28000, 100).state((28000, 100)), Some(State::Installed));
        assert_eq!(win(22631, 9000).state((26100, 1742)), Some(State::Pending));
        // an earlier version's update: its revision says nothing about this one
        assert_eq!(win(26100, 1742).state((22621, 1000)), None);
    }
}
