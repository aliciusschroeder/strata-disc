//! Explorer's right-click entry "Analyze with Strata" on folders, the
//! background of an open folder, drives and virtual disk files (VHDX, VMDK).
//! The entries are verbs below
//! HKEY_CURRENT_USER, which need no administrator rights; Windows 11 lists
//! such entries under "Show more options". The registry says whether they
//! are there, not a setting.

use strata_core::launch::{self, MenuState};

/// This program's path, as Explorer is to start it.
pub fn exe() -> Option<String> {
    let p = std::env::current_exe().ok()?;
    let s = p.to_string_lossy();
    Some(s.strip_prefix("\\\\?\\").unwrap_or(&s).to_string())
}

/// What the registry holds, seen from this copy of the program.
pub fn state() -> MenuState {
    let Some(exe) = exe() else {
        return MenuState::Off;
    };
    let found: Vec<Option<String>> = launch::MENU_CLASSES.iter().map(|(class, _)| reg::get(&format!("{}\\command", launch::menu_key(class)), "")).collect();
    launch::menu_state(&found, &exe)
}

/// Writes the entries for this copy, over whatever was there.
pub fn register() -> Result<(), String> {
    let exe = exe().ok_or("the program's own path is not known")?;
    for (class, place) in launch::MENU_CLASSES {
        let key = launch::menu_key(class);
        reg::delete(&key)?;
        reg::set(&key, &[("MUIVerb", launch::MENU_TEXT), ("Icon", &launch::menu_icon(&exe))])?;
        reg::set(&format!("{key}\\command"), &[("", &launch::menu_command(&exe, place))])?;
    }
    reg::changed();
    Ok(())
}

pub fn unregister() -> Result<(), String> {
    for (class, _) in launch::MENU_CLASSES {
        reg::delete(&launch::menu_key(class))?;
    }
    reg::changed();
    Ok(())
}

/// At start: entries that start this copy are brought up to date, and so are
/// entries whose copy is gone (the program was moved, renamed, or replaced
/// by a newer download). Entries of a copy that still exists stay its own.
pub fn repair() {
    match state() {
        MenuState::Stale => {
            let _ = register();
        }
        MenuState::Elsewhere(other) if !std::path::Path::new(&other).exists() => {
            let _ = register();
        }
        _ => {}
    }
}

/// `--register-shell` and `--unregister-shell`: the same from a script, and
/// the way to remove the entries with the program about to go.
pub fn cli(on: bool) {
    crate::platform::attach_console();
    match if on { register() } else { unregister() } {
        Ok(()) if on => println!("\"{}\" added to Explorer's right-click menu of folders, drives and virtual disks.", launch::MENU_TEXT),
        Ok(()) => println!("\"{}\" removed from Explorer's right-click menu.", launch::MENU_TEXT),
        Err(e) => {
            eprintln!("Explorer's right-click menu was not changed: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(windows)]
mod reg {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
    };
    use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};

    fn why(what: &str, key: &str, e: WIN32_ERROR) -> String {
        format!("{what} HKEY_CURRENT_USER\\{key}: {}", e.to_hresult().message())
    }

    /// A string value below HKEY_CURRENT_USER; `""` names a key's default value.
    pub fn get(key: &str, value: &str) -> Option<String> {
        let mut buf = vec![0u16; 1 << 15];
        let mut len = (buf.len() * 2) as u32;
        let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(value), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)) };
        if r != ERROR_SUCCESS {
            return None;
        }
        let n = (len as usize / 2).saturating_sub(1).min(buf.len());
        Some(String::from_utf16_lossy(&buf[..n]))
    }

    /// Creates `key` as needed and sets string values in it.
    pub fn set(key: &str, values: &[(&str, &str)]) -> Result<(), String> {
        unsafe {
            let mut h = HKEY::default();
            let r = RegCreateKeyExW(HKEY_CURRENT_USER, &HSTRING::from(key), None, None, REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut h, None);
            if r != ERROR_SUCCESS {
                return Err(why("cannot create", key, r));
            }
            let mut out = Ok(());
            for (name, text) in values {
                let wide: Vec<u8> = text.encode_utf16().chain(std::iter::once(0)).flat_map(|c| c.to_le_bytes()).collect();
                let r = RegSetValueExW(h, &HSTRING::from(*name), None, REG_SZ, Some(&wide));
                if r != ERROR_SUCCESS {
                    out = Err(why("cannot write to", key, r));
                    break;
                }
            }
            let _ = RegCloseKey(h);
            out
        }
    }

    /// Deletes `key` and everything below it. A key that is not there is fine.
    pub fn delete(key: &str) -> Result<(), String> {
        let r = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key)) };
        if r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND || r == ERROR_PATH_NOT_FOUND {
            Ok(())
        } else {
            Err(why("cannot delete", key, r))
        }
    }

    /// Tells Explorer to read the entries again.
    pub fn changed() {
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }
}

#[cfg(not(windows))]
mod reg {
    pub fn get(_key: &str, _value: &str) -> Option<String> {
        None
    }

    pub fn set(_key: &str, _values: &[(&str, &str)]) -> Result<(), String> {
        Err("Explorer's menu is a Windows feature".into())
    }

    pub fn delete(_key: &str) -> Result<(), String> {
        Err("Explorer's menu is a Windows feature".into())
    }

    pub fn changed() {}
}
