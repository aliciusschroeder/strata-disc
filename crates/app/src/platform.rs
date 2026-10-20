//! OS integration: drives, scanning entry points, WSL, shell actions.
//! Windows is the real target; the Linux build exists for development.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;
use strata_core::codec::HelperInfo;
use strata_core::insights::{Cmd, DockerDf, WslDistro};
use strata_core::tree::{flags, ScanMethod, Tree, TreeBuilder, TreeInfo};
use strata_core::walk::{self, Progress};

pub static HELPER: &[u8] = include_bytes!(env!("STRATA_WSL_HELPER_PATH"));

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Other,
}

#[derive(Clone, Debug)]
pub struct Drive {
    pub letter: char,
    pub root: String,
    pub label: String,
    pub fs: String,
    pub total: u64,
    pub free: u64,
    pub kind: DriveKind,
    pub serial: u64,
}

impl Drive {
    pub fn name(&self) -> String {
        if cfg!(windows) {
            format!("{}:", self.letter)
        } else {
            self.root.clone()
        }
    }
}

pub fn data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        base.join("Strata")
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        base.join(".local/share/strata")
    }
}

pub fn user_name() -> Option<String> {
    #[cfg(windows)]
    {
        std::env::var("USERPROFILE").ok().and_then(|p| p.rsplit(['\\', '/']).next().map(|s| s.to_string())).or_else(|| std::env::var("USERNAME").ok())
    }
    #[cfg(not(windows))]
    {
        std::env::var("USER").ok()
    }
}

/// String SID of the current user, e.g. S-1-5-21-…-1001.
pub fn user_sid() -> Option<String> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
        use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
        use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        let mut tok = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).ok()?;
        let mut buf = vec![0u8; 256];
        let mut len = 0u32;
        let ok = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr() as *mut _), buf.len() as u32, &mut len).is_ok();
        let _ = CloseHandle(tok);
        if !ok {
            return None;
        }
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s = windows::core::PWSTR::null();
        ConvertSidToStringSidW(tu.User.Sid, &mut s).ok()?;
        let out = s.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(s.0 as *mut _)));
        out
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Post-processing shared by all scan methods: free-space and unaccounted
/// pseudo nodes so the root reflects the whole volume.
fn finish_volume(mut tree: Tree, total: u64, free: u64) -> Tree {
    tree.info.total_bytes = total;
    tree.info.free_bytes = free;
    let used = total.saturating_sub(free);
    let counted = tree.used();
    if used > counted {
        let gap = used - counted;
        if gap > (256 << 20) && gap * 100 > used {
            tree.add_virtual_child(tree.root, "Unaccounted space", flags::UNACCOUNTED, 0, gap);
        }
    }
    if free > 0 {
        tree.add_virtual_child(tree.root, "Free space", flags::FREE, 0, free);
    }
    tree
}

pub fn now_secs() -> i64 {
    strata_core::fmt::now_secs()
}

// ---------------------------------------------------------------------------
#[cfg(windows)]
mod win {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ};
    use windows::Win32::UI::Shell::{ShellExecuteExW, ShellExecuteW, SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    pub fn reg_dword(path: &str, value: &str) -> Option<u32> {
        let mut data = 0u32;
        let mut len = 4u32;
        let r =
            unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(path), &HSTRING::from(value), RRF_RT_REG_DWORD, None, Some(&mut data as *mut u32 as *mut _), Some(&mut len)) };
        r.is_ok().then_some(data)
    }

    pub fn reg_string(path: &str, value: &str) -> Option<String> {
        let mut buf = vec![0u16; 1024];
        let mut len = (buf.len() * 2) as u32;
        let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(path), &HSTRING::from(value), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)) };
        if r.is_err() {
            return None;
        }
        let n = (len as usize / 2).saturating_sub(1).min(buf.len());
        Some(String::from_utf16_lossy(&buf[..n]))
    }

    pub fn reg_subkeys(path: &str) -> Vec<String> {
        let mut out = Vec::new();
        unsafe {
            let mut h = HKEY::default();
            if RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(path), None, KEY_READ, &mut h).is_err() {
                return out;
            }
            let mut i = 0u32;
            loop {
                let mut name = vec![0u16; 256];
                let mut len = name.len() as u32;
                let r = RegEnumKeyExW(h, i, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None);
                if r.is_err() {
                    break;
                }
                out.push(String::from_utf16_lossy(&name[..len as usize]));
                i += 1;
            }
            let _ = RegCloseKey(h);
        }
        out
    }

    pub fn shell_open(verb: &str, file: &str, params: Option<&str>) -> bool {
        unsafe {
            let p = params.map(HSTRING::from);
            let r =
                ShellExecuteW(None, &HSTRING::from(verb), &HSTRING::from(file), p.as_ref().map(|h| PCWSTR(h.as_ptr())).unwrap_or(PCWSTR::null()), PCWSTR::null(), SW_SHOWNORMAL);
            r.0 as isize > 32
        }
    }

    pub fn shell_exec(verb: &str, file: &str, params: &str, mask: u32) -> bool {
        let v = HSTRING::from(verb);
        let f = HSTRING::from(file);
        let p = HSTRING::from(params);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: mask,
            hwnd: HWND::default(),
            lpVerb: PCWSTR(v.as_ptr()),
            lpFile: PCWSTR(f.as_ptr()),
            lpParameters: PCWSTR(p.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        unsafe { ShellExecuteExW(&mut info).is_ok() }
    }

    pub fn properties(path: &str) {
        shell_exec("properties", path, "", SEE_MASK_INVOKEIDLIST);
    }

    pub fn command(program: &str) -> Command {
        let mut c = Command::new(program);
        c.creation_flags(CREATE_NO_WINDOW);
        c
    }

    pub fn has_program(name: &str) -> bool {
        if let Some(paths) = std::env::var_os("PATH") {
            for p in std::env::split_paths(&paths) {
                if p.join(name).exists() {
                    return true;
                }
            }
        }
        false
    }
}

#[cfg(windows)]
pub use win::properties;

pub fn accent_color() -> Option<egui::Color32> {
    #[cfg(windows)]
    {
        let v = win::reg_dword("Software\\Microsoft\\Windows\\DWM", "AccentColor")?;
        let r = (v & 0xFF) as u8;
        let g = ((v >> 8) & 0xFF) as u8;
        let b = ((v >> 16) & 0xFF) as u8;
        Some(egui::Color32::from_rgb(r, g, b))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn prefers_dark() -> Option<bool> {
    #[cfg(windows)]
    {
        win::reg_dword("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize", "AppsUseLightTheme").map(|v| v == 0)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn is_elevated() -> bool {
    #[cfg(windows)]
    {
        strata_core::win::is_elevated()
    }
    #[cfg(not(windows))]
    {
        unsafe { libc_geteuid() == 0 }
    }
}

#[cfg(not(windows))]
unsafe fn libc_geteuid() -> u32 {
    extern "C" {
        fn geteuid() -> u32;
    }
    unsafe { geteuid() }
}

/// Starts an elevated copy of this process. True if it launched.
pub fn relaunch_elevated() -> bool {
    #[cfg(windows)]
    {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let mut args: Vec<String> = std::env::args().skip(1).filter(|a| a != "--elevated").map(|a| win_quote(&a)).collect();
        args.push("--elevated".into());
        win::shell_exec("runas", &exe.to_string_lossy(), &args.join(" "), 0)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn enable_backup_privilege() {
    #[cfg(windows)]
    {
        strata_core::win::enable_privilege("SeBackupPrivilege");
    }
}

pub fn ram_bytes() -> u64 {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        if unsafe { GlobalMemoryStatusEx(&mut m) }.is_ok() {
            return m.ullTotalPhys;
        }
        0
    }
    #[cfg(not(windows))]
    {
        std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| s.lines().next().and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()))
            .map(|kb| kb * 1024)
            .unwrap_or(0)
    }
}

pub fn drives() -> Vec<Drive> {
    #[cfg(windows)]
    {
        use strata_core::win;
        win::list_volumes()
            .into_iter()
            .filter(|v| v.total > 0)
            .map(|v| Drive {
                letter: v.letter,
                root: v.root.clone(),
                label: v.label.clone(),
                fs: v.fs.clone(),
                total: v.total,
                free: v.free,
                kind: match v.drive_type {
                    win::DRIVE_FIXED => DriveKind::Fixed,
                    win::DRIVE_REMOVABLE => DriveKind::Removable,
                    win::DRIVE_REMOTE => DriveKind::Network,
                    _ => DriveKind::Other,
                },
                serial: v.serial as u64,
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        let (total, free) = statvfs("/").unwrap_or((0, 0));
        vec![Drive { letter: '/', root: "/".into(), label: "root".into(), fs: "ext4".into(), total, free, kind: DriveKind::Fixed, serial: 1 }]
    }
}

#[cfg(not(windows))]
fn statvfs(p: &str) -> Option<(u64, u64)> {
    #[repr(C)]
    struct StatVfs {
        f_bsize: u64,
        f_frsize: u64,
        f_blocks: u64,
        f_bfree: u64,
        f_bavail: u64,
        f_files: u64,
        f_ffree: u64,
        f_favail: u64,
        f_fsid: u64,
        f_flag: u64,
        f_namemax: u64,
        spare: [i32; 6],
    }
    extern "C" {
        fn statvfs(path: *const std::os::raw::c_char, buf: *mut StatVfs) -> i32;
    }
    let c = std::ffi::CString::new(p).ok()?;
    let mut s: StatVfs = unsafe { std::mem::zeroed() };
    if unsafe { statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    Some((s.f_blocks * s.f_frsize, s.f_bfree * s.f_frsize))
}

/// Scans a drive: raw MFT when possible, parallel directory walk otherwise.
pub fn scan_drive(d: &Drive, elevated: bool, prog: &Progress) -> Result<Tree, String> {
    let t0 = Instant::now();
    let threads = walk::default_threads();
    let name = d.name();
    let mut info = TreeInfo {
        label: name.clone(),
        root_path: d.root.clone(),
        fs: d.fs.clone(),
        method: ScanMethod::Walk,
        serial: d.serial,
        scanned_at: now_secs(),
        linux: !cfg!(windows),
        ..Default::default()
    };
    #[cfg(windows)]
    let builder: TreeBuilder = {
        let mut b: Option<TreeBuilder> = None;
        if d.fs.eq_ignore_ascii_case("NTFS") && elevated {
            if let Ok(vol) = strata_core::win::WinVolume::open(d.letter) {
                use strata_core::ntfs::VolumeReader;
                let io = if vol.rotational() { 1 } else { 8 };
                let parse = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
                match strata_core::ntfs::scan(&vol, &name, prog, io, parse) {
                    Ok(s) => {
                        info.method = ScanMethod::Mft;
                        info.records = s.records;
                        info.bytes_read = s.bytes_read;
                        info.serial = s.serial;
                        b = Some(s.builder);
                    }
                    Err(e) => {
                        if e.kind() == std::io::ErrorKind::Interrupted {
                            return Err("cancelled".into());
                        }
                        prog.cancel.store(false, Ordering::Relaxed);
                    }
                }
            }
        }
        match b {
            Some(b) => b,
            None => {
                prog.total.store(0, Ordering::Relaxed);
                // server file ids on network drives are not unique enough to merge links
                let be = walk::windows::WinFs::new(d.kind != DriveKind::Network);
                walk::walk(&be, walk::windows::wide_path(&d.root), &name, true, prog, threads)
            }
        }
    };
    #[cfg(not(windows))]
    let builder: TreeBuilder = {
        let _ = elevated;
        let be = walk::linux::LinuxFs::for_path(&d.root).map_err(|e| e.to_string())?;
        walk::walk(&be, walk::linux::dir_path(&d.root), &name, false, prog, threads)
    };
    if prog.cancelled() {
        return Err("cancelled".into());
    }
    info.errors = prog.errors.load(Ordering::Relaxed);
    let mut tree = builder.finalize(info);
    tree.info.scan_ms = t0.elapsed().as_millis() as u64;
    if tree.info.records == 0 {
        tree.info.records = tree.nodes.len() as u64;
    }
    Ok(finish_volume(tree, d.total, d.free))
}

/// Scans an arbitrary folder with the directory walker.
pub fn scan_folder(path: &str, prog: &Progress) -> Result<Tree, String> {
    if !std::path::Path::new(path).is_dir() {
        return Err(format!("folder not found: {path}"));
    }
    let t0 = Instant::now();
    let threads = walk::default_threads();
    let label = path.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or(path).to_string();
    let info = TreeInfo { label: label.clone(), root_path: path.to_string(), method: ScanMethod::Walk, scanned_at: now_secs(), linux: !cfg!(windows), ..Default::default() };
    // file ids on network and WSL shares (\\server\…, \\wsl.localhost\…) are not
    // unique across the mounts below them, so files there are never merged as hard links
    #[cfg(windows)]
    let b = {
        // the drive letter of a mapped network share counts as a share too
        let remote =
            path.starts_with("\\\\") || strata_core::win::volume_info(&path.chars().take(3).collect::<String>()).is_some_and(|v| v.drive_type == strata_core::win::DRIVE_REMOTE);
        walk::walk(&walk::windows::WinFs::new(!remote), walk::windows::wide_path(path), &label, true, prog, threads)
    };
    #[cfg(not(windows))]
    let b = {
        let be = walk::linux::LinuxFs::for_path(path).map_err(|e| e.to_string())?;
        walk::walk(&be, walk::linux::dir_path(path), &label, false, prog, threads)
    };
    if prog.cancelled() {
        return Err("cancelled".into());
    }
    let mut t = b.finalize(info);
    t.info.scan_ms = t0.elapsed().as_millis() as u64;
    t.info.records = t.nodes.len() as u64;
    Ok(t)
}

// ---------------------------------------------------------------------------
// WSL

pub fn wsl_distros() -> Vec<WslDistro> {
    #[cfg(windows)]
    {
        let root = "Software\\Microsoft\\Windows\\CurrentVersion\\Lxss";
        let default = win::reg_string(root, "DefaultDistribution").unwrap_or_default();
        let running = wsl_running();
        let mut out = Vec::new();
        for k in win::reg_subkeys(root) {
            let p = format!("{root}\\{k}");
            let Some(name) = win::reg_string(&p, "DistributionName") else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            let base = win::reg_string(&p, "BasePath").unwrap_or_default().replace("\\\\?\\", "");
            let ver = win::reg_dword(&p, "Version").unwrap_or(2);
            let flags = win::reg_dword(&p, "Flags").unwrap_or(0);
            let is_v2 = ver == 2 || flags & 0x8 != 0;
            let file = win::reg_string(&p, "VhdFileName").unwrap_or_else(|| "ext4.vhdx".into());
            let vhdx = if is_v2 { format!("{}\\{}", base.trim_end_matches('\\'), file) } else { String::new() };
            let sparse = if vhdx.is_empty() { None } else { file_is_sparse(&vhdx) };
            out.push(WslDistro {
                running: running.iter().any(|r| r.eq_ignore_ascii_case(&name)),
                default: k.eq_ignore_ascii_case(&default),
                name,
                vhdx,
                version: if is_v2 { 2 } else { 1 },
                sparse,
            });
        }
        out
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(windows)]
fn file_is_sparse(path: &str) -> Option<bool> {
    use windows::Win32::Storage::FileSystem::GetFileAttributesW;
    let a = unsafe { GetFileAttributesW(&windows::core::HSTRING::from(path)) };
    if a == u32::MAX {
        None
    } else {
        Some(a & 0x200 != 0)
    }
}

#[cfg(windows)]
fn wsl_running() -> Vec<String> {
    let out = win::command("wsl.exe").args(["--list", "--running", "--quiet"]).env("WSL_UTF8", "1").output();
    match out {
        Ok(o) => strata_core::wsl::decode_wsl_output(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect(),
        Err(_) => Vec::new(),
    }
}

/// Runs the embedded helper inside a distro and returns its decoded scan.
pub fn wsl_scan(distro: &str, prog: &Progress) -> Result<(TreeBuilder, HelperInfo), String> {
    #[cfg(windows)]
    {
        use std::io::{BufRead, Read, Write};
        if HELPER.len() < 1024 {
            return Err("this build has no embedded WSL helper".into());
        }
        let script = "f=$(mktemp /tmp/.strata.XXXXXX 2>/dev/null || echo /tmp/.strata.$$); cat > \"$f\" && chmod 700 \"$f\" && exec \"$f\" scan / --self-delete";
        let mut child = win::command("wsl.exe")
            .args(["-d", distro, "-u", "root", "--exec", "/bin/sh", "-c", script])
            .env("WSL_UTF8", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start wsl.exe: {e}"))?;
        let mut stdin = child.stdin.take().unwrap();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(HELPER);
        });
        let stderr = child.stderr.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let last_err = std::sync::Arc::new(parking_lot::Mutex::new(String::new()));
        let le = last_err.clone();
        let files = &prog.files as *const _ as usize;
        let dirs = &prog.dirs as *const _ as usize;
        let bytes = &prog.bytes as *const _ as usize;
        let reader = std::thread::spawn(move || {
            let files = unsafe { &*(files as *const std::sync::atomic::AtomicU64) };
            let dirs = unsafe { &*(dirs as *const std::sync::atomic::AtomicU64) };
            let bytes = unsafe { &*(bytes as *const std::sync::atomic::AtomicU64) };
            for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Some(rest) = line.strip_prefix("P ") {
                    let v: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                    if v.len() == 3 {
                        files.store(v[0], Ordering::Relaxed);
                        dirs.store(v[1], Ordering::Relaxed);
                        bytes.store(v[2], Ordering::Relaxed);
                    }
                } else if !line.starts_with('D') {
                    *le.lock() = line;
                }
            }
        });
        // watchdog: cancel, or no sign of life for two minutes (a distro stuck starting)
        let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let killed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let pid = child.id();
        let (fin, kil) = (finished.clone(), killed.clone());
        let cancel = &prog.cancel as *const _ as usize;
        let files_ptr = files;
        let watchdog = std::thread::spawn(move || {
            let cancel = unsafe { &*(cancel as *const std::sync::atomic::AtomicBool) };
            let files = unsafe { &*(files_ptr as *const std::sync::atomic::AtomicU64) };
            let mut last = (0u64, Instant::now());
            while !fin.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(250));
                let f = files.load(Ordering::Relaxed);
                if f != last.0 {
                    last = (f, Instant::now());
                }
                if cancel.load(Ordering::Relaxed) || last.1.elapsed().as_secs() > 120 {
                    kil.store(true, Ordering::Relaxed);
                    let _ = win::command("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).status();
                    break;
                }
            }
        });
        let mut out = Vec::with_capacity(64 << 20);
        let read = stdout.read_to_end(&mut out);
        let _ = writer.join();
        let status = child.wait().map_err(|e| e.to_string());
        finished.store(true, Ordering::Relaxed);
        let _ = watchdog.join();
        let _ = reader.join();
        if killed.load(Ordering::Relaxed) {
            return Err(if prog.cancelled() { "cancelled".into() } else { "no response from WSL for two minutes".into() });
        }
        read.map_err(|e| e.to_string())?;
        let status = status?;
        if !status.success() || out.len() < 12 {
            let e = last_err.lock().clone();
            return Err(if e.is_empty() { format!("helper exited with {status}") } else { e });
        }
        strata_core::codec::decode(&out).map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = (distro, prog);
        Err("WSL is only available on Windows".into())
    }
}

/// Deletes paths inside a distro through the helper; a path given with a
/// time (Unix seconds) is kept if anything in it changed after that time.
/// `answered` hears of each path as it is done. Nothing is handed over before
/// the helper has said it speaks `rm-stream`; then at most two paths are ahead
/// of its answers, so once `stop` is set the path being deleted and at most
/// one more still go, and the paths never handed over are left out of the
/// answer. Returns (path, freed or error).
pub fn wsl_rm(distro: &str, paths: &[(String, Option<i64>)], stop: &AtomicBool, answered: &mut dyn FnMut(&str)) -> Vec<(String, Result<u64, String>)> {
    #[cfg(windows)]
    {
        use std::io::Write;
        use std::sync::mpsc::RecvTimeoutError;
        /// Paths handed to the helper ahead of its answers: the next one is
        /// ready when one is done, and a stop finds little queued.
        const IN_FLIGHT: usize = 2;
        let script = "f=$(mktemp /tmp/.strata.XXXXXX 2>/dev/null || echo /tmp/.strata.$$); head -c HELPERLEN > \"$f\" && chmod 700 \"$f\" && exec \"$f\" rm-stream --self-delete"
            .replace("HELPERLEN", &HELPER.len().to_string());
        let child = win::command("wsl.exe")
            .args(["-d", distro, "-u", "root", "--exec", "/bin/sh", "-c", &script])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => return paths.iter().map(|p| (p.0.clone(), Err(e.to_string()))).collect(),
        };
        // a distro that stops answering for ten minutes (not even reading its
        // input) is stopped, so the dialog never waits forever
        let t0 = Instant::now();
        let last = std::sync::Arc::new(AtomicU64::new(0));
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let (l2, d2, pid) = (last.clone(), done.clone(), child.id());
        let dog = std::thread::spawn(move || {
            while !d2.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(500));
                if t0.elapsed().as_secs().saturating_sub(l2.load(Ordering::Relaxed)) > 600 {
                    let _ = win::command("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).status();
                    break;
                }
            }
        });
        let sent = std::sync::atomic::AtomicUsize::new(0);
        let mut lines: Vec<String> = Vec::new();
        let mut hello = false;
        std::thread::scope(|sc| {
            let (ack, acks) = std::sync::mpsc::channel::<()>();
            // the helper and the paths go in from another thread: a blocked write
            // must not keep the answers from being read
            if let Some(mut si) = child.stdin.take() {
                let sent = &sent;
                sc.spawn(move || {
                    if si.write_all(HELPER).is_err() {
                        return;
                    }
                    // waits for the hello (the first acknowledgement, so `acked - 1` paths
                    // are answered), then keeps at most IN_FLIGHT paths unanswered
                    let mut acked = 0usize;
                    for (i, (p, t)) in paths.iter().enumerate() {
                        while acked == 0 || i + 1 >= acked + IN_FLIGHT {
                            match acks.recv_timeout(std::time::Duration::from_millis(200)) {
                                Ok(()) => acked += 1,
                                Err(RecvTimeoutError::Timeout) if !stop.load(Ordering::Relaxed) => {}
                                Err(_) => return,
                            }
                        }
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        // one write: a request is never cut between the path and its end
                        let mut req = t.map(|t| format!("@{t}@{p}")).unwrap_or_else(|| p.clone()).into_bytes();
                        req.push(0);
                        if si.write_all(&req).and_then(|_| si.flush()).is_err() {
                            break;
                        }
                        sent.store(i + 1, Ordering::Relaxed);
                    }
                    // end of input: the helper finishes what it has and exits
                });
            }
            if let Some(so) = child.stdout.take() {
                use std::io::BufRead;
                for line in std::io::BufReader::new(so).lines().map_while(Result::ok) {
                    last.store(t0.elapsed().as_secs(), Ordering::Relaxed);
                    if !hello {
                        hello = rm_hello(&line);
                        if !hello {
                            // not the helper this app was built with: nothing is handed over
                            break;
                        }
                    } else {
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                            answered(v["path"].as_str().unwrap_or(""));
                        }
                        lines.push(line);
                    }
                    let _ = ack.send(());
                }
            }
            drop(ack);
            if !hello {
                let _ = child.kill();
            }
            let _ = child.wait();
        });
        done.store(true, Ordering::Relaxed);
        let _ = dog.join();
        rm_results(hello, &lines, paths, sent.load(Ordering::Relaxed), stop.load(Ordering::Relaxed))
    }
    #[cfg(not(windows))]
    {
        let _ = (distro, stop, answered);
        paths.iter().map(|p| (p.0.clone(), Err("WSL is only available on Windows".into()))).collect()
    }
}

/// Whether a line is the helper's `rm-stream` hello.
#[cfg_attr(not(windows), allow(dead_code))]
fn rm_hello(line: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line).is_ok_and(|v| v["hello"] == "rm-stream")
}

/// The answer of `wsl_rm` from what the helper said: every path gets one,
/// except those a stop kept from being handed over.
#[cfg_attr(not(windows), allow(dead_code))]
fn rm_results(hello: bool, lines: &[String], paths: &[(String, Option<i64>)], sent: usize, stopped: bool) -> Vec<(String, Result<u64, String>)> {
    if !hello {
        let why = "the Strata helper did not start inside WSL (a missing or old helper, or /tmp not usable there); nothing was deleted there";
        return paths.iter().map(|p| (p.0.clone(), Err(why.to_string()))).collect();
    }
    let mut res = Vec::new();
    for line in lines {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
            let p = v["path"].as_str().unwrap_or("").to_string();
            let r = match v.get("error").and_then(|e| e.as_str()) {
                Some(e) => Err(e.to_string()),
                None => Ok(v["freed"].as_u64().unwrap_or(0)),
            };
            res.push((p, r));
        }
    }
    for (i, (p, _)) in paths.iter().enumerate() {
        if res.iter().any(|(q, _)| q == p) || (i >= sent && stopped) {
            continue;
        }
        let why = if i < sent { "no answer from WSL" } else { "not handed to WSL: the helper stopped answering" };
        res.push((p.clone(), Err(why.into())));
    }
    res
}

/// Hashes local files in parallel (sampled or full). None for unreadable files.
/// Pool for background hashing: few threads, background IO priority so the
/// rest of the system (and the UI) stays responsive.
fn hash_pool() -> &'static rayon::ThreadPool {
    static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| rayon::ThreadPoolBuilder::new().num_threads(4).thread_name(|i| format!("hash-{i}")).start_handler(|_| background_priority()).build().expect("hash pool"))
}

/// Lowers CPU and IO priority of the calling thread.
pub fn background_priority() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

pub fn hash_local(paths: &[String], full: bool, cancel: &std::sync::atomic::AtomicBool) -> Vec<Option<String>> {
    use rayon::prelude::*;
    hash_pool().install(|| {
        paths
            .par_iter()
            .map(|p| {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let path = std::path::Path::new(p);
                if full {
                    strata_core::hash::full(path).ok().map(|h| strata_core::hash::hex(&h))
                } else {
                    strata_core::hash::partial(path).ok().map(|h| format!("{h:032x}"))
                }
            })
            .collect()
    })
}

/// Hashes files inside a distro through the helper.
pub fn wsl_hash(distro: &str, paths: &[String], full: bool) -> Vec<Option<String>> {
    #[cfg(windows)]
    {
        use std::io::{Read, Write};
        let script = "f=$(mktemp /tmp/.strata.XXXXXX 2>/dev/null || echo /tmp/.strata.$$); head -c HELPERLEN > \"$f\" && chmod 700 \"$f\" && exec \"$f\" hash --self-delete"
            .replace("HELPERLEN", &HELPER.len().to_string());
        let Ok(mut child) = win::command("wsl.exe")
            .args(["-d", distro, "-u", "root", "--exec", "/bin/sh", "-c", &script])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            return vec![None; paths.len()];
        };
        let mut stdin = child.stdin.take().unwrap();
        let mode = if full { "f" } else { "p" };
        let list: Vec<String> = paths.to_vec();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(HELPER);
            for p in &list {
                let _ = stdin.write_all(format!("{mode}\t{p}").as_bytes());
                let _ = stdin.write_all(&[0]);
            }
        });
        let mut out = String::new();
        if let Some(mut so) = child.stdout.take() {
            let _ = so.read_to_string(&mut out);
        }
        let _ = writer.join();
        let _ = child.wait();
        let mut map: rustc_hash::FxHashMap<&str, &str> = rustc_hash::FxHashMap::default();
        for line in out.lines() {
            if let Some((p, h)) = line.rsplit_once('\t') {
                if !h.starts_with('!') {
                    map.insert(p, h);
                }
            }
        }
        paths.iter().map(|p| map.get(p.as_str()).map(|h| h.to_string())).collect()
    }
    #[cfg(not(windows))]
    {
        let _ = (distro, full);
        vec![None; paths.len()]
    }
}

/// Installed Steam games, read from the library manifests (appmanifest_*.acf).
pub fn steam_games() -> Vec<strata_core::insights::Game> {
    #[cfg(windows)]
    {
        let mut roots: Vec<String> = Vec::new();
        if let Some(p) = win::reg_string("Software\\Valve\\Steam", "SteamPath") {
            roots.push(p.replace('/', "\\"));
        }
        if let Ok(p) = std::env::var("ProgramFiles(x86)") {
            roots.push(format!("{p}\\Steam"));
        }
        let mut libs: Vec<String> = Vec::new();
        for r in &roots {
            if let Ok(text) = std::fs::read_to_string(format!("{r}\\steamapps\\libraryfolders.vdf")) {
                for (k, v) in vdf_pairs(&text) {
                    if k.eq_ignore_ascii_case("path") {
                        libs.push(format!("{}\\steamapps", v.trim_end_matches('\\')));
                    }
                }
            }
            libs.push(format!("{r}\\steamapps"));
        }
        let mut seen = std::collections::HashSet::new();
        libs.retain(|l| seen.insert(l.to_ascii_lowercase()) && std::path::Path::new(l).is_dir());
        let mut out = Vec::new();
        for lib in libs {
            let Ok(rd) = std::fs::read_dir(&lib) else { continue };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if !(name.starts_with("appmanifest_") && name.ends_with(".acf")) {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
                let mut g = strata_core::insights::Game { library: lib.clone(), ..Default::default() };
                let mut seen_keys = std::collections::HashSet::new();
                for (k, v) in vdf_pairs(&text) {
                    let k = k.to_ascii_lowercase();
                    if !seen_keys.insert(k.clone()) {
                        continue;
                    }
                    match k.as_str() {
                        "appid" => g.appid = v.parse().unwrap_or(0),
                        "name" => g.name = v,
                        "installdir" => g.installdir = v,
                        "lastplayed" => g.last_played = v.parse().unwrap_or(0),
                        _ => {}
                    }
                }
                if !g.installdir.is_empty() {
                    out.push(g);
                }
            }
        }
        out
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Quoted key/value pairs of a Valve KeyValues text (.vdf, .acf), in order.
pub fn vdf_pairs(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut q: Vec<String> = Vec::new();
        let mut cur = String::new();
        let (mut inq, mut esc) = (false, false);
        for ch in line.chars() {
            if inq {
                if esc {
                    cur.push(ch);
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == '"' {
                    q.push(std::mem::take(&mut cur));
                    inq = false;
                } else {
                    cur.push(ch);
                }
            } else if ch == '"' {
                inq = true;
            }
        }
        if let [k, v] = &q[..] {
            out.push((k.clone(), v.clone()));
        }
    }
    out
}

pub fn docker_df() -> Option<DockerDf> {
    #[cfg(windows)]
    {
        if !win::has_program("docker.exe") {
            return None;
        }
        let mut child =
            win::command("docker.exe").args(["system", "df", "--format", "{{json .}}"]).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().ok()?;
        let t0 = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if t0.elapsed().as_secs() < 8 => std::thread::sleep(std::time::Duration::from_millis(50)),
                _ => {
                    let _ = child.kill();
                    return None;
                }
            }
        }
        let mut s = String::new();
        use std::io::Read;
        child.stdout.take()?.read_to_string(&mut s).ok()?;
        parse_docker_df(&s)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn parse_docker_df(s: &str) -> Option<DockerDf> {
    fn sz(v: &str) -> u64 {
        let t = v.split_whitespace().next().unwrap_or("0");
        let num: String = t.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        let unit = &t[num.len()..];
        let n: f64 = num.parse().unwrap_or(0.0);
        let m: f64 = match unit.to_ascii_uppercase().as_str() {
            "KB" => 1e3,
            "MB" => 1e6,
            "GB" => 1e9,
            "TB" => 1e12,
            _ => 1.0,
        };
        (n * m) as u64
    }
    let mut df = DockerDf::default();
    let mut any = false;
    for line in s.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let ty = v["Type"].as_str().unwrap_or("");
        let size = sz(v["Size"].as_str().unwrap_or("0"));
        let rec = sz(v["Reclaimable"].as_str().unwrap_or("0"));
        any = true;
        match ty {
            "Images" => (df.images, df.images_reclaimable) = (size, rec),
            "Containers" => (df.containers, df.containers_reclaimable) = (size, rec),
            "Local Volumes" => (df.volumes, df.volumes_reclaimable) = (size, rec),
            "Build Cache" => (df.build_cache, df.build_cache_reclaimable) = (size, rec),
            _ => {}
        }
    }
    any.then_some(df)
}

// ---------------------------------------------------------------------------
// Shell actions

pub fn open_path(path: &str) {
    #[cfg(windows)]
    {
        win::shell_open("open", path, None);
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

pub fn show_in_explorer(path: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{path}\"")).spawn();
    }
    #[cfg(not(windows))]
    {
        let dir = std::path::Path::new(path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
}

/// Windows Terminal splits its command line at every `;`, quoted or not.
#[cfg_attr(not(windows), allow(dead_code))]
fn wt_arg(s: &str) -> String {
    s.replace(';', "\\;")
}

pub fn terminal_at(dir: &str) {
    #[cfg(windows)]
    {
        if win::has_program("wt.exe") || std::path::Path::new(&format!("{}\\Microsoft\\WindowsApps\\wt.exe", std::env::var("LOCALAPPDATA").unwrap_or_default())).exists() {
            let _ = std::process::Command::new("wt.exe").args(["-d", &wt_arg(dir)]).spawn();
        } else {
            let cmd = format!("Set-Location -LiteralPath {}", strata_core::insights::ps_single_quoted(dir));
            win::shell_exec("open", "powershell.exe", &format!("-NoExit -NoLogo -EncodedCommand {}", encode_ps(&cmd)), 0);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
    }
}

pub fn wsl_shell(distro: &str, linux_dir: &str) {
    #[cfg(windows)]
    {
        if win::has_program("wt.exe") {
            let _ = std::process::Command::new("wt.exe").args(["wsl.exe", "-d", &wt_arg(distro), "--cd", &wt_arg(linux_dir)]).spawn();
        } else {
            win::shell_exec("open", "wsl.exe", &format!("-d {} --cd {}", win_quote(distro), win_quote(linux_dir)), 0);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (distro, linux_dir);
    }
}

fn encode_ps(cmd: &str) -> String {
    let bytes: Vec<u8> = cmd.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
    base64(&bytes)
}

fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

static SCRIPT_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Writes a shell script for WSL to the Windows temp folder; returns (folder, file
/// name). Each call gets its own file, so several terminals never share one.
/// The script deletes itself; an interactive one waits for Enter at the end.
pub fn write_wsl_script(text: &str, interactive: bool) -> Result<(String, String), String> {
    let dir = std::env::temp_dir();
    let name = format!("strata-{}-{}-{}.sh", std::process::id(), strata_core::fmt::now_secs(), SCRIPT_SEQ.fetch_add(1, Ordering::Relaxed));
    let tail = if interactive { "echo\nrm -f -- \"$0\"\nread -rp 'Done. Press Enter to close.' _\n" } else { "rm -f -- \"$0\"\n" };
    let script = format!("{}\n{tail}", text.replace("\r\n", "\n"));
    std::fs::write(dir.join(&name), script).map_err(|e| e.to_string())?;
    Ok((dir.to_string_lossy().trim_end_matches('\\').to_string(), name))
}

/// One argument quoted for the Windows command-line parser (CommandLineToArgvW rules).
pub fn win_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    let mut slashes = 0usize;
    for ch in s.chars() {
        match ch {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', slashes));
                out.push(ch);
                slashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

/// Opens a terminal window running `c`. The window gets a real console, so
/// prompts work, and stays open at the end so the output can be read.
pub fn run_command(c: &Cmd) -> Result<(), String> {
    #[cfg(windows)]
    {
        // a link for another app (steam://uninstall/…): no terminal needed
        if c.shell == "url" {
            return if win::shell_open("open", &c.text, None) { Ok(()) } else { Err(format!("could not open {}", c.text)) };
        }
        if let Some(distro) = c.shell.strip_prefix("wsl:") {
            // The script goes through a temp file: no quoting through cmd.exe/wsl.exe.
            let (cd, name) = write_wsl_script(&c.text, true)?;
            let user = if c.admin { "-u root " } else { "" };
            let params = format!("-d {} {user}--cd {} -- bash {name}", win_quote(distro), win_quote(&cd));
            return if win::shell_exec("open", "wsl.exe", &params, 0) { Ok(()) } else { Err("could not start wsl.exe".into()) };
        }
        let wrapped = format!("{}\nWrite-Host ''; Write-Host 'Done.' -ForegroundColor Green", c.text);
        let enc = encode_ps(&wrapped);
        let verb = if c.admin && !is_elevated() { "runas" } else { "open" };
        if win::shell_exec(verb, "powershell.exe", &format!("-NoExit -NoProfile -EncodedCommand {enc}"), 0) {
            Ok(())
        } else if verb == "runas" {
            Err("elevation was cancelled".into())
        } else {
            Err("could not start PowerShell".into())
        }
    }
    #[cfg(not(windows))]
    {
        let _ = c;
        Err("commands run on Windows only".into())
    }
}

/// The path exactly as written (`\\?\` form on Windows): Windows would
/// otherwise drop a trailing dot or space and reach a different entry
/// ("report." would open "report").
pub fn exact_path(p: &str) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let p = p.replace('/', "\\");
        if p.starts_with("\\\\?\\") {
            return p.into();
        }
        if let Some(rest) = p.strip_prefix("\\\\") {
            return format!("\\\\?\\UNC\\{rest}").into();
        }
        if p.len() >= 2 && p.as_bytes()[1] == b':' {
            return format!("\\\\?\\{p}").into();
        }
        p.into()
    }
    #[cfg(not(windows))]
    {
        p.into()
    }
}

/// Whether anything at or below `p` was modified after `minutes` (since
/// 1970), without following links. Err when that cannot be told for sure:
/// more than `cap` entries, or a folder that cannot be listed.
pub fn changed_after(p: &str, minutes: u32, cap: usize) -> Result<bool, &'static str> {
    let limit = std::time::UNIX_EPOCH + std::time::Duration::from_secs(minutes as u64 * 60 + 59);
    let mut stack = vec![exact_path(p)];
    let mut seen = 0usize;
    while let Some(d) = stack.pop() {
        let Ok(m) = std::fs::symlink_metadata(&d) else { continue };
        if m.modified().is_ok_and(|t| t > limit) {
            return Ok(true);
        }
        seen += 1;
        if seen > cap {
            return Err("too many files to check their age again");
        }
        if m.is_dir() {
            let rd = std::fs::read_dir(&d).map_err(|_| "a folder inside cannot be read to check its age again")?;
            for e in rd {
                stack.push(e.map_err(|_| "a folder inside cannot be read to check its age again")?.path());
            }
        }
    }
    Ok(false)
}

/// Whether the exact path exists (no following of links, no name trimming).
pub fn exists_exact(p: &str) -> bool {
    std::fs::symlink_metadata(exact_path(p)).is_ok()
}

/// A name anywhere in the path that ends in a dot or space: the shell trims
/// it and would act on a different file or folder.
#[cfg_attr(not(windows), allow(dead_code))]
fn shell_unsafe(p: &str) -> bool {
    p.split(['\\', '/']).any(|n| n.ends_with('.') || n.ends_with(' '))
}

/// Moves paths to the Recycle Bin. Returns per-path errors (None = ok).
pub fn recycle(paths: &[String]) -> Vec<Option<String>> {
    #[cfg(windows)]
    {
        // the shell trims a trailing dot or space and would recycle a sibling
        let ok: Vec<String> = paths.iter().filter(|p| !shell_unsafe(p)).cloned().collect();
        let res = std::thread::spawn(move || recycle_sta(&ok)).join().unwrap_or_default();
        let mut it = res.into_iter();
        paths
            .iter()
            .map(|p| {
                if shell_unsafe(p) {
                    Some("its name or a folder above it ends in a dot or space, which the Recycle Bin cannot handle; delete it permanently instead".to_string())
                } else {
                    it.next().unwrap_or(Some("no result from Windows".into()))
                }
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        delete_permanent(paths)
    }
}

#[cfg(windows)]
fn recycle_sta(paths: &[String]) -> Vec<Option<String>> {
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{
        FileOperation, IFileOperation, IShellItem, SHCreateItemFromParsingName, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI,
        FOF_SILENT, FOF_WANTNUKEWARNING,
    };
    let mut res: Vec<Option<String>> = vec![None; paths.len()];
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let op: windows::core::Result<IFileOperation> = CoCreateInstance(&FileOperation, None, CLSCTX_ALL);
        match op {
            Ok(op) => {
                let flags = FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_NOERRORUI | FOF_SILENT;
                let _ = FOFX_EARLYFAILURE;
                let _ = op.SetOperationFlags(flags);
                for (i, p) in paths.iter().enumerate() {
                    let item: windows::core::Result<IShellItem> = SHCreateItemFromParsingName(&windows::core::HSTRING::from(p.as_str()), None);
                    match item {
                        Ok(it) => {
                            if let Err(e) = op.DeleteItem(&it, None) {
                                res[i] = Some(e.message());
                            }
                        }
                        Err(e) => res[i] = Some(e.message()),
                    }
                }
                if let Err(e) = op.PerformOperations() {
                    let msg = e.message();
                    for (i, p) in paths.iter().enumerate() {
                        if res[i].is_none() && std::path::Path::new(p).exists() {
                            res[i] = Some(msg.clone());
                        }
                    }
                }
            }
            Err(e) => {
                for r in res.iter_mut() {
                    *r = Some(e.message());
                }
            }
        }
        for (i, p) in paths.iter().enumerate() {
            if res[i].is_none() && std::fs::symlink_metadata(p).is_ok() {
                res[i] = Some("not removed (in use, or cancelled)".into());
            }
        }
        CoUninitialize();
    }
    res
}

#[cfg(windows)]
fn is_dir_link(m: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::FileTypeExt;
    m.file_type().is_symlink_dir()
}

#[cfg(not(windows))]
fn is_dir_link(_: &std::fs::Metadata) -> bool {
    false
}

/// Deletes paths permanently, folders in parallel.
#[cfg(any(test, not(windows)))]
pub fn delete_permanent(paths: &[String]) -> Vec<Option<String>> {
    delete_permanent_ex(paths, &AtomicBool::new(false), &|_, _| 0, &AtomicU64::new(0))
        .into_iter()
        .map(|r| match r {
            Deleted::Done => None,
            Deleted::Failed(e) | Deleted::Stopped(Some(e)) => Some(e),
            Deleted::NotStarted | Deleted::Stopped(None) => Some("stopped".into()),
        })
        .collect()
}

/// What became of one path given to `delete_permanent_ex`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Deleted {
    /// Not started: the stop came first.
    NotStarted,
    Done,
    Failed(String),
    /// A folder stopped part-way (some of what was in it is gone), with the
    /// error of a part that could not be deleted, if any.
    Stopped(Option<String>),
}

/// Deletes paths permanently, several at once. A folder is emptied one
/// direct child at a time (several in parallel): a subfolder goes with
/// `std::fs::remove_dir_all`, which works through handles and never follows
/// links, so nothing is ever deleted by walking paths that a junction could
/// redirect. `stop` is looked at before each child: a stop waits only for
/// the children being deleted (one subfolder cannot be interrupted).
/// Before each child the folder is checked to still be a real folder, not a
/// link put in its place; on Windows it is also held open without delete
/// sharing while it is emptied, so it cannot be renamed or replaced.
/// `child_bytes(i, name)` is what the child `name` of `paths[i]` is worth (from
/// the scan); it is added to `removed` once that child is gone.
pub fn delete_permanent_ex(paths: &[String], stop: &AtomicBool, child_bytes: &(dyn Fn(usize, &str) -> u64 + Sync), removed: &AtomicU64) -> Vec<Deleted> {
    use rayon::prelude::*;
    paths
        .par_iter()
        .enumerate()
        .map(|(i, p)| {
            if stop.load(Ordering::Relaxed) {
                return Deleted::NotStarted;
            }
            let path = exact_path(p);
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) => return Deleted::Failed(e.to_string()),
            };
            if !meta.is_dir() {
                // a file, or a link: the link itself goes, never what it points to
                let r = if is_dir_link(&meta) { std::fs::remove_dir(&path) } else { remove_exact(&path, false) };
                return r.map_or_else(|e| Deleted::Failed(e.to_string()), |_| Deleted::Done);
            }
            let hold = hold_dir(&path);
            if let Err(e) = &hold {
                return Deleted::Failed(e.to_string());
            }
            let children: Vec<std::fs::DirEntry> = match std::fs::read_dir(&path) {
                Ok(rd) => rd.flatten().collect(),
                Err(e) => return Deleted::Failed(e.to_string()),
            };
            let stopped = AtomicBool::new(false);
            let errs: Vec<String> = children
                .par_iter()
                .filter_map(|c| {
                    if stop.load(Ordering::Relaxed) {
                        stopped.store(true, Ordering::Relaxed);
                        return None;
                    }
                    // the folder must still be the real folder that was checked
                    if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                        return Some("the folder was replaced while it was being emptied; nothing more was deleted".to_string());
                    }
                    match remove_child(&c.path()) {
                        Ok(()) => {
                            removed.fetch_add(child_bytes(i, &c.file_name().to_string_lossy()), Ordering::Relaxed);
                            None
                        }
                        // gone in the meantime: nothing left to do
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                        Err(e) => Some(e.to_string()),
                    }
                })
                .collect();
            drop(hold);
            if stopped.load(Ordering::Relaxed) {
                return Deleted::Stopped(errs.into_iter().next());
            }
            if let Some(e) = errs.into_iter().next() {
                return Deleted::Failed(e);
            }
            remove_exact(&path, true).map_or_else(|e| Deleted::Failed(e.to_string()), |_| Deleted::Done)
        })
        .collect()
}

/// Removes one entry of a folder being emptied, without following links.
fn remove_child(p: &std::path::Path) -> std::io::Result<()> {
    let m = std::fs::symlink_metadata(p)?;
    if m.is_dir() {
        std::fs::remove_dir_all(p)
    } else if is_dir_link(&m) {
        std::fs::remove_dir(p)
    } else {
        remove_exact(p, false)
    }
}

/// Keeps a folder from being renamed or replaced while it is emptied (Windows:
/// open without delete sharing; a folder that is a link is refused).
#[cfg(windows)]
fn hold_dir(p: &std::path::Path) -> std::io::Result<Option<std::fs::File>> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_LIST_DIRECTORY: an access that takes part in sharing; FILE_SHARE_READ | WRITE
    // (no DELETE); FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
    match std::fs::OpenOptions::new().access_mode(0x0001 | 0x0080).share_mode(0x1 | 0x2).custom_flags(0x0200_0000 | 0x0020_0000).open(p) {
        Ok(f) if f.metadata()?.is_dir() => Ok(Some(f)),
        Ok(_) => Err(std::io::Error::other("it is a link, not a folder")),
        // opened elsewhere for deleting: emptied without the hold, still checked before each part
        Err(e) if e.raw_os_error() == Some(32) => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(not(windows))]
fn hold_dir(_: &std::path::Path) -> std::io::Result<Option<std::fs::File>> {
    Ok(None)
}

/// Deletes one file or empty folder. A read-only one goes without its
/// attributes being touched where Windows allows it (NTFS, 10 1809+);
/// otherwise read-only is cleared on that entry alone and put back when
/// deleting fails. A read-only file with other hard links is then kept, as
/// clearing it would change the file those links still show.
fn remove_exact(p: &std::path::Path, dir: bool) -> std::io::Result<()> {
    let r = if dir { std::fs::remove_dir(p) } else { std::fs::remove_file(p) };
    match r {
        #[cfg(windows)]
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => delete_read_only(p).map_err(|x| if x.kind() == std::io::ErrorKind::Other { x } else { e }),
        r => r,
    }
}

#[cfg(windows)]
fn delete_read_only(p: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::*;
    // DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, all sharing, the entry itself (no link following)
    let f = std::fs::OpenOptions::new().access_mode(0x0001_0000 | 0x0080 | 0x0100).share_mode(0x7).custom_flags(0x0200_0000 | 0x0020_0000).open(p)?;
    let h = HANDLE(f.as_raw_handle());
    let set = |class, info: *const std::ffi::c_void, size: usize| unsafe { SetFileInformationByHandle(h, class, info, size as u32) };
    let ex = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_INFO_EX_FLAGS(FILE_DISPOSITION_FLAG_DELETE.0 | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0 | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0),
    };
    if set(FileDispositionInfoEx, &ex as *const _ as _, std::mem::size_of_val(&ex)).is_ok() {
        return Ok(());
    }
    let mut basic = FILE_BASIC_INFO::default();
    unsafe { GetFileInformationByHandleEx(h, FileBasicInfo, &mut basic as *mut _ as _, std::mem::size_of_val(&basic) as u32) }.map_err(|e| std::io::Error::other(e.message()))?;
    if basic.FileAttributes & FILE_ATTRIBUTE_READONLY.0 == 0 {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(h, &mut info) }.is_err() || info.nNumberOfLinks > 1 {
        return Err(std::io::Error::other("read-only, with other hard links that would lose it; kept"));
    }
    // times 0: left as they are
    let attrs = |a: u32| FILE_BASIC_INFO { FileAttributes: if a == 0 { FILE_ATTRIBUTE_NORMAL.0 } else { a }, ..Default::default() };
    let cleared = attrs(basic.FileAttributes & !FILE_ATTRIBUTE_READONLY.0);
    set(FileBasicInfo, &cleared as *const _ as _, std::mem::size_of_val(&cleared)).map_err(|e| std::io::Error::other(e.message()))?;
    let del = FILE_DISPOSITION_INFO { DeleteFile: true };
    let r = set(FileDispositionInfo, &del as *const _ as _, std::mem::size_of_val(&del));
    if r.is_err() {
        let back = attrs(basic.FileAttributes);
        let _ = set(FileBasicInfo, &back as *const _ as _, std::mem::size_of_val(&back));
    }
    r.map_err(|e| std::io::Error::other(e.message()))
}

/// Bytes in the current account's Recycle Bin on a drive (None if unknown).
pub fn recycle_bin_size(root: &str) -> Option<u64> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};
        let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
        unsafe { SHQueryRecycleBinW(&windows::core::HSTRING::from(root), &mut info).ok()? };
        Some(info.i64Size.max(0) as u64)
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        None
    }
}

pub fn empty_recycle_bin(root: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::{SHEmptyRecycleBinW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND};
        unsafe { SHEmptyRecycleBinW(None, &windows::core::HSTRING::from(root), SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND).map_err(|e| e.message()) }
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        Err("not supported".into())
    }
}

pub fn attach_console() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

pub fn set_dark_titlebar(hwnd: isize, dark: bool) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
        let v: i32 = if dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(windows::Win32::Foundation::HWND(hwnd as *mut _), DWMWA_USE_IMMERSIVE_DARK_MODE, &v as *const i32 as *const _, 4);
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, dark);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn steam_manifest_pairs() {
        let lib = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"D:\\\\SteamLibrary\"\n\t}\n}";
        assert_eq!(super::vdf_pairs(lib), vec![("path".to_string(), "D:\\SteamLibrary".to_string())]);
        let acf = "\"AppState\"\n{\n\t\"appid\"\t\t\"1086940\"\n\t\"name\"\t\t\"Baldur's Gate 3\"\n\t\"installdir\"\t\t\"Baldurs Gate 3\"\n\t\"LastPlayed\"\t\t\"1720000000\"\n}";
        let p = super::vdf_pairs(acf);
        assert_eq!(p[0], ("appid".to_string(), "1086940".to_string()));
        assert_eq!(p[2], ("installdir".to_string(), "Baldurs Gate 3".to_string()));
        assert_eq!(p[3].1, "1720000000");
    }

    #[test]
    fn wsl_answers_cover_every_path() {
        let paths: Vec<(String, Option<i64>)> = ["/a", "/b", "/c", "/d"].iter().map(|p| (p.to_string(), None)).collect();
        let lines = vec![r#"{"path":"/a","freed":4096}"#.to_string(), r#"{"path":"/b","error":"refused: protected path"}"#.to_string()];
        assert!(super::rm_hello(r#"{"hello":"rm-stream","version":"1.0.0"}"#) && !super::rm_hello("unknown command"));
        // three handed over, then the helper went quiet: the third has no answer, the fourth was never sent
        let r = super::rm_results(true, &lines, &paths, 3, false);
        assert_eq!(r[0], ("/a".to_string(), Ok(4096)));
        assert_eq!(r[1].1, Err("refused: protected path".to_string()));
        assert_eq!(r[2].1, Err("no answer from WSL".to_string()));
        assert!(r[3].1.as_ref().is_err_and(|e| e.starts_with("not handed to WSL")));
        // stopped by the user: what was never handed over is left out (not done, no error)
        let r = super::rm_results(true, &lines, &paths, 3, true);
        assert_eq!(r.len(), 3);
        // no hello (an old helper, or none started): every path fails, nothing counts as deleted
        let r = super::rm_results(false, &lines, &paths, 0, false);
        assert!(r.len() == 4 && r.iter().all(|x| x.1.as_ref().is_err_and(|e| e.contains("did not start"))));
    }

    #[test]
    fn windows_argument_quoting() {
        assert_eq!(super::win_quote("C:\\Program Files\\x"), "\"C:\\Program Files\\x\"");
        assert_eq!(super::win_quote("C:\\"), "\"C:\\\\\"");
        assert_eq!(super::win_quote("say \"hi\""), "\"say \\\"hi\\\"\"");
    }

    #[test]
    fn recycling_refuses_names_the_shell_would_trim() {
        assert!(!super::shell_unsafe("C:\\Users\\me\\AppData\\Local\\Temp\\a.log"));
        assert!(super::shell_unsafe("C:\\data\\report."));
        assert!(super::shell_unsafe("C:\\data\\old \\a.log"));
        assert!(super::shell_unsafe("C:\\data.\\a.log"));
        assert!(!super::shell_unsafe("\\\\?\\C:\\data\\.cache\\a.log"));
    }

    #[test]
    fn docker_df_parse() {
        let s = r#"{"Active":"3","Reclaimable":"11.2GB (39%)","Size":"28.12GB","TotalCount":"25","Type":"Images"}
{"Active":"0","Reclaimable":"9.001GB","Size":"9.001GB","TotalCount":"212","Type":"Build Cache"}"#;
        let df = super::parse_docker_df(s).unwrap();
        assert_eq!(df.images, 28_120_000_000);
        assert_eq!(df.images_reclaimable, 11_200_000_000);
        assert_eq!(df.build_cache, 9_001_000_000);
        assert_eq!(super::base64(b"hi!"), "aGkh");
    }
}
