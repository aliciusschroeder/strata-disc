//! A start of Strata: its arguments as Explorer and a terminal write them,
//! what one start hands to the instance that is already running, and the
//! entry in Explorer's right-click menu. The Windows calls are in the app.

use serde::{Deserialize, Serialize};

/// Arguments as they were meant. Explorer writes a drive as `"C:\"`, which the
/// argument rules read as `C:"` with the rest of the line glued on. A `"`
/// cannot be part of a path, so it stands for the backslash that was lost, and
/// what follows it is split as the command line had it.
pub fn repair_args(raw: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(raw.len());
    for a in raw {
        match a.split_once('"') {
            None => out.push(a.clone()),
            Some((path, glued)) => {
                if !path.is_empty() {
                    out.push(format!("{path}\\"));
                }
                let rest: Vec<String> = glued.split_whitespace().map(str::to_string).collect();
                out.extend(repair_args(&rest));
            }
        }
    }
    out
}

pub fn is_flag(a: &str) -> bool {
    a.starts_with("--")
}

/// The value of `--name=value`.
pub fn flag_value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().find_map(|a| a.strip_prefix(name)?.strip_prefix('='))
}

/// The letter of a path on a lettered drive (`C:\Data`, `c:`).
pub fn drive_letter(p: &str) -> Option<char> {
    let b = p.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':').then(|| b[0].to_ascii_uppercase() as char)
}

/// `path` on a mapped network drive, written with the share the letter stands
/// for (`\\server\share`): an elevated process does not have the letter.
pub fn on_share(path: &str, share: &str) -> Option<String> {
    drive_letter(path)?;
    let share = share.trim_end_matches(['\\', '/']);
    let rest = path[2..].trim_end_matches(['\\', '/']);
    share.starts_with("\\\\").then(|| format!("{share}{rest}"))
}

// ---------------------------------------------------------------------------
// One instance

/// Version of the messages below. Later versions only add fields.
pub const PROTOCOL: u32 = 1;
/// A message is one line of JSON no longer than this.
pub const MAX_MESSAGE: usize = 1 << 20;

/// A place to scan, as the start that was asked for it sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub path: String,
    /// The same place without the letter of a mapped network drive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unc: Option<String>,
}

/// What a start hands to the running instance. No items: show the window.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Request {
    pub v: u32,
    #[serde(default)]
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Reply {
    pub ok: bool,
    #[serde(default)]
    pub pid: u32,
}

impl Request {
    pub fn new(items: Vec<Item>) -> Self {
        Request { v: PROTOCOL, items }
    }

    pub fn line(&self) -> Vec<u8> {
        line(self)
    }

    pub fn parse(line: &[u8]) -> Option<Request> {
        serde_json::from_slice::<Request>(line).ok().filter(|r| r.v >= 1)
    }
}

impl Reply {
    pub fn line(&self) -> Vec<u8> {
        line(self)
    }

    pub fn parse(line: &[u8]) -> Option<Reply> {
        serde_json::from_slice(line).ok()
    }
}

fn line<T: Serialize>(v: &T) -> Vec<u8> {
    // JSON escapes line breaks, so the one at the end is the only one
    let mut b = serde_json::to_vec(v).unwrap_or_default();
    b.push(b'\n');
    b
}

/// Whether a start with no instance to hand its paths to asks for
/// administrator rights. A start that names places always asks: it was asked
/// to scan, and the raw MFT scan needs the rights. A plain start follows the
/// setting and remembers a refusal.
pub fn should_elevate(elevated: bool, no_elevate: bool, has_paths: bool, ask_admin: bool, admin_declined: bool) -> bool {
    !elevated && !no_elevate && (has_paths || (ask_admin && !admin_declined))
}

/// A user SID in its string form, safe to put into a pipe name and an SDDL string.
pub fn valid_sid(s: &str) -> bool {
    let mut parts = s.split('-');
    if parts.next() != Some("S") || parts.next() != Some("1") {
        return false;
    }
    let rest: Vec<&str> = parts.collect();
    (2..=16).contains(&rest.len()) && rest.iter().all(|p| !p.is_empty() && p.len() <= 20 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The pipe an instance listens on: one per user and logon session.
pub fn pipe_name(sid: &str, session: u32) -> String {
    format!("\\\\.\\pipe\\Strata-{sid}-{session}")
}

/// Held by a start from before it looks for an instance until one listens.
pub fn mutex_name(sid: &str) -> String {
    format!("Local\\Strata-launch-{sid}")
}

/// Access to the pipe and the mutex: the system and the users named, from
/// medium integrity up, so a start without administrator rights reaches an
/// instance that has them. Nothing else gets in.
pub fn access_sddl(sids: &[&str], label: bool) -> String {
    let mut s = String::from("D:P(A;;GA;;;SY)");
    let mut seen: Vec<&str> = Vec::new();
    for sid in sids {
        if valid_sid(sid) && !seen.contains(sid) {
            seen.push(sid);
            s.push_str(&format!("(A;;GA;;;{sid})"));
        }
    }
    if label {
        s.push_str("S:(ML;;NW;;;ME)");
    }
    s
}

// ---------------------------------------------------------------------------
// Explorer's menu

pub const MENU_VERB: &str = "Strata.Analyze";
pub const MENU_TEXT: &str = "Analyze with Strata";

/// The classes that get the entry (a folder, the background of an open
/// folder, a drive, the disk images `image::scan` reads whatever program
/// opens them), each with what Explorer puts in for the place clicked.
pub const MENU_CLASSES: [(&str, &str); 6] = [
    ("Directory", "%1"),
    ("Directory\\Background", "%V"),
    ("Drive", "%1"),
    ("SystemFileAssociations\\.vhdx", "%1"),
    ("SystemFileAssociations\\.avhdx", "%1"),
    ("SystemFileAssociations\\.vmdk", "%1"),
];

/// The entry's key below HKEY_CURRENT_USER.
pub fn menu_key(class: &str) -> String {
    format!("Software\\Classes\\{class}\\shell\\{MENU_VERB}")
}

/// The path comes last: after a drive's `"C:\"` nothing else would be read as written.
pub fn menu_command(exe: &str, place: &str) -> String {
    format!("\"{exe}\" \"{place}\"")
}

pub fn menu_icon(exe: &str) -> String {
    format!("\"{exe}\",0")
}

/// The program a registered command starts.
pub fn command_exe(command: &str) -> Option<&str> {
    command.strip_prefix('"')?.split_once('"').map(|(exe, _)| exe)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuState {
    Off,
    On,
    /// This copy's entries, but not as this version writes them.
    Stale,
    /// The entries start another copy of Strata.
    Elsewhere(String),
}

/// What the registry holds, from the command found for each of `MENU_CLASSES`.
pub fn menu_state(found: &[Option<String>], exe: &str) -> MenuState {
    if found.iter().all(|c| c.is_none()) {
        return MenuState::Off;
    }
    for c in found.iter().flatten() {
        if let Some(other) = command_exe(c).filter(|e| !e.eq_ignore_ascii_case(exe)) {
            return MenuState::Elsewhere(other.to_string());
        }
    }
    let ours = found.len() == MENU_CLASSES.len() && found.iter().zip(MENU_CLASSES).all(|(c, (_, place))| c.as_deref() == Some(menu_command(exe, place).as_str()));
    if ours {
        MenuState::On
    } else {
        MenuState::Stale
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_drive_in_quotes_gets_its_backslash_back() {
        // what Rust's argument parser makes of the lines in the comments
        // strata.exe "C:\"
        assert_eq!(repair_args(&args(&["C:\""])), args(&["C:\\"]));
        // strata.exe "D:\My Folder"
        assert_eq!(repair_args(&args(&["D:\\My Folder"])), args(&["D:\\My Folder"]));
        // strata.exe "D:\My Folder\"
        assert_eq!(repair_args(&args(&["D:\\My Folder\""])), args(&["D:\\My Folder\\"]));
        // strata.exe "C:\" --no-elevate
        assert_eq!(repair_args(&args(&["C:\" --no-elevate"])), args(&["C:\\", "--no-elevate"]));
        // strata.exe --no-scan "C:\" "D:\"
        assert_eq!(repair_args(&args(&["--no-scan", "C:\" D:\""])), args(&["--no-scan", "C:\\", "D:\\"]));
        // strata.exe C:\ D:\src --demo
        assert_eq!(repair_args(&args(&["C:\\", "D:\\src", "--demo"])), args(&["C:\\", "D:\\src", "--demo"]));
        assert_eq!(repair_args(&args(&["\""])), Vec::<String>::new());
    }

    #[test]
    fn flags_and_drives() {
        let a = args(&["--for=S-1-5-21-1-2-3-1001", "--elevated", "C:\\"]);
        assert_eq!(flag_value(&a, "--for"), Some("S-1-5-21-1-2-3-1001"));
        assert_eq!(flag_value(&a, "--elevated"), None);
        assert_eq!(flag_value(&a, "--fo"), None);
        assert!(is_flag("--demo") && !is_flag("C:\\") && !is_flag("-x"));
        assert_eq!(drive_letter("c:\\Data"), Some('C'));
        assert_eq!(drive_letter("Z:"), Some('Z'));
        assert_eq!(drive_letter("\\\\server\\share"), None);
        assert_eq!(drive_letter("folder"), None);
        assert_eq!(on_share("Z:\\", "\\\\nas\\media").as_deref(), Some("\\\\nas\\media"));
        assert_eq!(on_share("z:\\Films\\2024\\", "\\\\nas\\media\\").as_deref(), Some("\\\\nas\\media\\Films\\2024"));
        assert_eq!(on_share("\\\\nas\\media\\Films", "\\\\nas\\media"), None);
        assert_eq!(on_share("Z:\\Films", "not a share"), None);
    }

    #[test]
    fn messages_are_one_line_and_later_versions_still_read() {
        let r = Request::new(vec![Item { path: "C:\\".into(), unc: None }, Item { path: "Z:\\a\nb".into(), unc: Some("\\\\nas\\media\\a".into()) }]);
        let l = r.line();
        assert_eq!(l.iter().filter(|&&b| b == b'\n').count(), 1);
        assert_eq!(l.last(), Some(&b'\n'));
        assert_eq!(Request::parse(&l), Some(r));
        // a plain start: nothing to scan, the window comes to the front
        assert_eq!(Request::parse(&Request::new(Vec::new()).line()), Some(Request { v: PROTOCOL, items: Vec::new() }));
        // a later version adds fields
        let later = br#"{"v":2,"items":[{"path":"D:\\x","kind":"image","extra":1}],"focus":true}"#;
        assert_eq!(Request::parse(later), Some(Request { v: 2, items: vec![Item { path: "D:\\x".into(), unc: None }] }));
        assert_eq!(Request::parse(b"{\"v\":0}"), None);
        assert_eq!(Request::parse(b"hello"), None);
        assert_eq!(Request::parse(b""), None);
        let reply = Reply { ok: true, pid: 4242 };
        assert_eq!(Reply::parse(&reply.line()), Some(reply));
        assert_eq!(Reply::parse(b"{\"ok\":false}"), Some(Reply { ok: false, pid: 0 }));
    }

    #[test]
    fn a_start_with_paths_always_asks_for_administrator_rights() {
        // (elevated, --no-elevate, paths, setting, declined before) -> asks
        let cases = [
            ((false, false, true, true, false), true),
            // neither the setting nor an earlier refusal stops a start that was asked to scan
            ((false, false, true, false, false), true),
            ((false, false, true, true, true), true),
            ((false, false, true, false, true), true),
            // a plain start follows them
            ((false, false, false, true, false), true),
            ((false, false, false, false, false), false),
            ((false, false, false, true, true), false),
            // nothing to ask for, or told not to
            ((true, false, true, true, false), false),
            ((true, false, false, true, false), false),
            ((false, true, true, true, false), false),
            ((false, true, false, true, false), false),
        ];
        for ((elevated, no_elevate, paths, ask, declined), want) in cases {
            assert_eq!(should_elevate(elevated, no_elevate, paths, ask, declined), want, "{:?}", (elevated, no_elevate, paths, ask, declined));
        }
    }

    #[test]
    fn names_and_access() {
        let sid = "S-1-5-21-1004336348-1177238915-682003330-1001";
        assert!(valid_sid(sid) && valid_sid("S-1-5-18"));
        for bad in ["", "S-1", "S-1-5", "s-1-5-18", "S-1-5-18)(A;;GA;;;WD", "S-1-5--18", "S-1-5-18-", "S-2-5-18", "S-1-5-x", "S-1-5-18 "] {
            assert!(!valid_sid(bad), "{bad}");
        }
        assert_eq!(pipe_name(sid, 2), format!("\\\\.\\pipe\\Strata-{sid}-2"));
        assert_eq!(mutex_name(sid), format!("Local\\Strata-launch-{sid}"));
        assert_eq!(access_sddl(&[sid], true), format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid})S:(ML;;NW;;;ME)"));
        // the user it is for and the account it runs as, once each; nothing that is not a SID
        assert_eq!(access_sddl(&[sid, "S-1-5-21-9-9-9-500", sid, "WD)(A;;GA;;;WD"], false), format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid})(A;;GA;;;S-1-5-21-9-9-9-500)"));
    }

    #[test]
    fn menu_entries() {
        let exe = "C:\\Tools\\strata-1.3.0-windows-x64.exe";
        assert_eq!(menu_key("Directory\\Background"), "Software\\Classes\\Directory\\Background\\shell\\Strata.Analyze");
        assert_eq!(menu_command(exe, "%V"), "\"C:\\Tools\\strata-1.3.0-windows-x64.exe\" \"%V\"");
        assert_eq!(menu_icon(exe), "\"C:\\Tools\\strata-1.3.0-windows-x64.exe\",0");
        assert_eq!(command_exe(&menu_command(exe, "%1")), Some(exe));
        assert_eq!(command_exe("notepad.exe %1"), None);
        let ours: Vec<Option<String>> = MENU_CLASSES.iter().map(|(_, place)| Some(menu_command(exe, place))).collect();
        assert_eq!(menu_key("SystemFileAssociations\\.vhdx"), "Software\\Classes\\SystemFileAssociations\\.vhdx\\shell\\Strata.Analyze");
        // every kind of image that is read has its entry
        for ext in crate::image::EXTENSIONS {
            assert!(MENU_CLASSES.iter().any(|(class, place)| class.strip_prefix("SystemFileAssociations\\.") == Some(ext) && *place == "%1"), "{ext}");
        }
        assert_eq!(menu_state(&vec![None; MENU_CLASSES.len()], exe), MenuState::Off);
        assert_eq!(menu_state(&ours, exe), MenuState::On);
        // the same file, written another way
        assert_eq!(menu_state(&ours, &exe.to_ascii_lowercase()), MenuState::Stale);
        // an entry is missing (a version before disk images wrote three), or is an older version's
        let mut before: Vec<Option<String>> = ours.clone();
        before[3..].fill(None);
        assert_eq!(menu_state(&before, exe), MenuState::Stale);
        let mut part = ours.clone();
        part[1] = None;
        assert_eq!(menu_state(&part, exe), MenuState::Stale);
        let mut old = ours.clone();
        old[2] = Some(format!("\"{exe}\" --drive \"%1\""));
        assert_eq!(menu_state(&old, exe), MenuState::Stale);
        // another copy registered them
        let other = "D:\\Downloads\\strata.exe";
        let theirs: Vec<Option<String>> = MENU_CLASSES.iter().map(|(_, place)| Some(menu_command(other, place))).collect();
        assert_eq!(menu_state(&theirs, exe), MenuState::Elsewhere(other.to_string()));
        let mut mixed = ours.clone();
        mixed[0] = theirs[0].clone();
        assert_eq!(menu_state(&mixed, exe), MenuState::Elsewhere(other.to_string()));
    }
}
