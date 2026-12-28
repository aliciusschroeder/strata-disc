//! Platform-independent WSL pieces: turning a helper scan into a graftable
//! subtree and parsing `wsl.exe` output.

use crate::codec::HelperInfo;
use crate::tree::{flags, ScanMethod, Tree, TreeBuilder, TreeInfo, NONE};

/// Wraps a decoded Linux scan into a container tree whose root children are
/// `/`, the filesystem-metadata pseudo node and the trapped free space of the
/// virtual disk (`vhdx_alloc` is the file's allocation on NTFS).
pub fn wrap_for_graft(mut b: TreeBuilder, info: &HelperInfo, vhdx_alloc: u64, distro: &str) -> Tree {
    // Add the container root after the helper's nodes; finalize renumbers
    // depth-first, so it ends up at 0 with "/" as its only child.
    let fs_root = b.root;
    let off = b.names.len() as u32;
    b.names.extend_from_slice(distro.as_bytes());
    let root = b.nodes.len() as u32;
    b.nodes.push(crate::tree::Node { parent: NONE, name_off: off, name_len: distro.len() as u16, flags: flags::DIR | flags::IN_USE | flags::LINUX, ..Default::default() });
    if (fs_root as usize) < b.nodes.len() - 1 {
        let r = &mut b.nodes[fs_root as usize];
        r.parent = root;
        r.flags |= flags::FS_ROOT | flags::LINUX | flags::DIR;
    }
    b.root = root;
    let mut t = b.finalize(TreeInfo {
        label: distro.to_string(),
        root_path: "/".into(),
        fs: info.fs_type.clone(),
        method: ScanMethod::WslHelper,
        total_bytes: info.total_bytes,
        free_bytes: info.free_bytes,
        scan_ms: info.scan_ms,
        records: info.nodes,
        errors: info.errors,
        linux: true,
        diag: crate::diag::ScanDiag { unread: info.unread.clone(), ..Default::default() },
        ..Default::default()
    });
    let files_alloc = t.children(t.root).first().map(|&c| t.node(c).alloc).unwrap_or(0);
    let used = info.used_bytes.max(files_alloc);
    let meta = used.saturating_sub(files_alloc);
    if meta > 0 {
        t.add_virtual_child(t.root, "Filesystem metadata & reserved", flags::META, 0, meta);
    }
    let slack = vhdx_alloc.saturating_sub(used);
    if slack > 0 {
        t.add_virtual_child(t.root, "Unused space inside the virtual disk", flags::SLACK, 0, slack);
    }
    t
}

/// Parses `wsl.exe --list --verbose` output (UTF-8 via WSL_UTF8=1, or UTF-16LE).
pub fn parse_list_verbose(raw: &[u8]) -> Vec<(String, bool, u8, bool)> {
    let text = decode_wsl_output(raw);
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let line = line.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        let default = line.trim_start().starts_with('*');
        let l = line.trim_start().trim_start_matches('*').trim();
        let parts: Vec<&str> = l.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        let ver: u8 = parts[parts.len() - 1].parse().unwrap_or(2);
        let state = parts[parts.len() - 2];
        let name = parts[..parts.len() - 2].join(" ");
        out.push((name, state.eq_ignore_ascii_case("Running"), ver, default));
    }
    out
}

/// The script that runs helper command `cmd` inside a distro: it copies the
/// helper from stdin to a private file and runs it from there. With `len`
/// only the helper's `len` bytes are copied and the rest of stdin is the
/// helper's, written once it has said hello (a busybox `head -c` reads past
/// what it copies); without, the copy reads stdin to the end.
pub fn helper_script(cmd: &str, len: Option<usize>) -> String {
    let copy = len.map_or_else(|| "cat".to_string(), |n| format!("head -c {n}"));
    // no temp file name to fall back on: a name others can guess could be planted
    format!("f=$(mktemp /tmp/.strata.XXXXXX) || exit 1; {copy} > \"$f\" && chmod 700 \"$f\" && exec \"$f\" {cmd} --self-delete")
}

/// wsl.exe writes UTF-16LE unless WSL_UTF8=1 is set.
pub fn decode_wsl_output(raw: &[u8]) -> String {
    let looks_utf16 = raw.len() >= 4 && raw.len().is_multiple_of(2) && raw.iter().skip(1).step_by(2).take(64).filter(|&&b| b == 0).count() > 16;
    if looks_utf16 {
        let w: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
        String::from_utf16_lossy(&w).replace('\u{feff}', "")
    } else {
        String::from_utf8_lossy(raw).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_verbose() {
        let s =
            "  NAME              STATE           VERSION\n* Ubuntu-24.04      Running         2\n  docker-desktop    Stopped         2\n  Debian GNU        Stopped         1\n";
        let v = parse_list_verbose(s.as_bytes());
        assert_eq!(v.len(), 3);
        assert_eq!(v[0], ("Ubuntu-24.04".to_string(), true, 2, true));
        assert_eq!(v[2].0, "Debian GNU");
        let w: Vec<u8> = s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        assert_eq!(parse_list_verbose(&w).len(), 3);
    }
}
