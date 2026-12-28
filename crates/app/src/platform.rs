//! OS integration: drives, scanning entry points, WSL, shell actions.
//! Windows is the real target; the Linux build exists for development.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;
use strata_core::codec::HelperInfo;
use strata_core::diag::Phases;
#[cfg(windows)]
use strata_core::diag::{Cause, Fallback, Step};
use strata_core::helperlog::{self, Answer, Call};
use strata_core::insights::{DockerDf, WslDistro};
use strata_core::sizecheck::{finish_volume, Space};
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

/// The Windows this runs on: its folder and its build with the update revision.
pub fn running_windows() -> Option<strata_core::insights::RunningWindows> {
    #[cfg(windows)]
    {
        let dir = std::env::var("SystemRoot").or_else(|_| std::env::var("WINDIR")).ok()?;
        let (build, ubr) = os_build();
        Some(strata_core::insights::RunningWindows { dir, build: build?.trim().parse().ok()?, ubr: ubr? })
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Build number and update revision ("26300", 9711), from the registry.
#[cfg(windows)]
pub fn os_build() -> (Option<String>, Option<u32>) {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    let key = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
    (win::reg_string_in(HKEY_LOCAL_MACHINE, key, "CurrentBuild"), win::reg_dword_in(HKEY_LOCAL_MACHINE, key, "UBR"))
}

/// Names of the people with an account on this PC, the current user first: the
/// profile folder's name, the account's (they can differ), then every other profile.
pub fn user_names() -> Vec<String> {
    let mut out: Vec<String> = user_name().into_iter().collect();
    #[cfg(windows)]
    {
        out.extend(std::env::var("USERNAME"));
        let profiles = std::env::var_os("USERPROFILE").map(PathBuf::from).and_then(|p| std::fs::read_dir(p.parent()?).ok());
        out.extend(profiles.into_iter().flatten().flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into_owned()));
    }
    out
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
    use windows::Win32::UI::Shell::{ShellExecuteExW, ShellExecuteW, SEE_MASK_INVOKEIDLIST, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    pub fn reg_dword(path: &str, value: &str) -> Option<u32> {
        reg_dword_in(HKEY_CURRENT_USER, path, value)
    }

    pub fn reg_string(path: &str, value: &str) -> Option<String> {
        reg_string_in(HKEY_CURRENT_USER, path, value)
    }

    pub fn reg_dword_in(root: HKEY, path: &str, value: &str) -> Option<u32> {
        let mut data = 0u32;
        let mut len = 4u32;
        let r = unsafe { RegGetValueW(root, &HSTRING::from(path), &HSTRING::from(value), RRF_RT_REG_DWORD, None, Some(&mut data as *mut u32 as *mut _), Some(&mut len)) };
        r.is_ok().then_some(data)
    }

    pub fn reg_string_in(root: HKEY, path: &str, value: &str) -> Option<String> {
        let mut buf = vec![0u16; 1024];
        let mut len = (buf.len() * 2) as u32;
        let r = unsafe { RegGetValueW(root, &HSTRING::from(path), &HSTRING::from(value), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)) };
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

    /// `shell_exec` that keeps the handle of the process started (null where the shell gives none).
    pub fn shell_exec_process(verb: &str, file: &str, params: &str) -> Option<windows::Win32::Foundation::HANDLE> {
        let v = HSTRING::from(verb);
        let f = HSTRING::from(file);
        let p = HSTRING::from(params);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            hwnd: HWND::default(),
            lpVerb: PCWSTR(v.as_ptr()),
            lpFile: PCWSTR(f.as_ptr()),
            lpParameters: PCWSTR(p.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        unsafe { ShellExecuteExW(&mut info) }.ok().map(|()| info.hProcess)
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

/// A process started in a window of its own (elevated, or a terminal).
pub struct Child {
    #[cfg(windows)]
    h: windows::Win32::Foundation::HANDLE,
}

// a process handle may be used and closed from any thread
#[cfg(windows)]
unsafe impl Send for Child {}
#[cfg(windows)]
unsafe impl Sync for Child {}

impl Child {
    /// One without a handle.
    #[cfg(test)]
    pub fn unseen() -> Child {
        Child {
            #[cfg(windows)]
            h: Default::default(),
        }
    }

    /// Waits up to `ms` for the process to end. False where it cannot be told.
    pub fn exited_within(&self, ms: u32) -> bool {
        #[cfg(windows)]
        if !self.h.is_invalid() {
            use windows::Win32::Foundation::WAIT_OBJECT_0;
            return unsafe { windows::Win32::System::Threading::WaitForSingleObject(self.h, ms) } == WAIT_OBJECT_0;
        }
        std::thread::sleep(std::time::Duration::from_millis(ms as u64));
        false
    }

    /// None where it cannot be told (Windows gave no handle), Some(None) while
    /// the process runs, else its exit code.
    pub fn exited(&self) -> Option<Option<u32>> {
        #[cfg(windows)]
        if !self.h.is_invalid() {
            if !self.exited_within(0) {
                return Some(None);
            }
            let mut code = 0u32;
            let _ = unsafe { windows::Win32::System::Threading::GetExitCodeProcess(self.h, &mut code) };
            return Some(Some(code));
        }
        None
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        #[cfg(windows)]
        if !self.h.is_invalid() {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.h);
            }
        }
    }
}

/// Starts an elevated copy of this program with `args`. None if the user
/// refused or it could not start.
pub fn relaunch_elevated(args: &[String]) -> Option<Child> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().ok()?;
        let params: Vec<String> = args.iter().map(|a| win_quote(a)).collect();
        win::shell_exec_process("runas", &exe.to_string_lossy(), &params.join(" ")).map(|h| Child { h })
    }
    #[cfg(not(windows))]
    {
        let _ = args;
        None
    }
}

/// A path as the system completes it (against the working directory, `.` and
/// `..` resolved), without looking at the disk. A bare `X:` is the drive.
pub fn absolute(p: &str) -> String {
    let t = p.trim_end_matches(['\\', '/']);
    if t.len() == 2 && strata_core::launch::drive_letter(t).is_some() {
        return format!("{t}\\");
    }
    std::path::absolute(p).map(|a| a.to_string_lossy().into_owned()).unwrap_or_else(|_| p.to_string())
}

/// `path` on a mapped network drive, written with its share (`\\server\share\…`).
pub fn share_path(path: &str) -> Option<String> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::NO_ERROR;
        use windows::Win32::NetworkManagement::WNet::WNetGetConnectionW;
        let letter = strata_core::launch::drive_letter(path)?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let r = unsafe { WNetGetConnectionW(&windows::core::HSTRING::from(format!("{letter}:")), Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len) };
        if r != NO_ERROR {
            return None;
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        strata_core::launch::on_share(path, &String::from_utf16_lossy(&buf[..n]))
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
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
        let Space { total, free } = disk_space("/").unwrap_or(Space { total: 0, free: 0 });
        vec![Drive { letter: '/', root: "/".into(), label: "root".into(), fs: "ext4".into(), total, free, kind: DriveKind::Fixed, serial: 1 }]
    }
}

/// Size and free space of the volume at `root` now. None when it cannot be read.
#[cfg(windows)]
pub fn disk_space(root: &str) -> Option<Space> {
    strata_core::win::disk_space(root)
}

#[cfg(not(windows))]
pub fn disk_space(p: &str) -> Option<Space> {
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
    Some(Space { total: s.f_blocks * s.f_frsize, free: s.f_bfree * s.f_frsize })
}

/// Scans a drive: raw MFT when possible, parallel directory walk otherwise.
/// Its size and free space are read again around the scan, not taken from `d`.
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
    let before = disk_space(&d.root);
    #[cfg(windows)]
    let builder: TreeBuilder = {
        let mut b: Option<TreeBuilder> = None;
        if d.fs.eq_ignore_ascii_case("NTFS") && elevated {
            match scan_mft(d.letter, &name, prog) {
                Ok(s) => {
                    info.method = ScanMethod::Mft;
                    info.records = s.records;
                    info.bytes_read = s.bytes_read;
                    info.serial = s.serial;
                    info.diag.mft = Some(s.counts);
                    info.diag.phases = Phases { read: Some(s.read_ms), parse: Some(s.parse_ms), assemble: Some(s.assemble_ms) };
                    b = Some(s.builder);
                }
                Err(e) if e.cancelled() => return Err("cancelled".into()),
                Err(e) => {
                    info.diag.fallback = Some(Fallback { step: e.step, cause: Cause::from(&e.error) });
                    // the scan stops its own readers through the cancel flag
                    prog.cancel.store(false, Ordering::Relaxed);
                }
            }
        }
        match b {
            Some(b) => b,
            None => {
                prog.total.store(0, Ordering::Relaxed);
                // server file ids on network drives are not unique enough to merge links
                let be = walk::windows::WinFs::new(d.kind != DriveKind::Network);
                let t0 = Instant::now();
                let b = walk::walk(&be, walk::windows::wide_path(&d.root), &name, true, prog, threads);
                info.diag.phases.read = Some(ms_since(t0));
                b
            }
        }
    };
    #[cfg(not(windows))]
    let builder: TreeBuilder = {
        let _ = elevated;
        let be = walk::linux::LinuxFs::for_path(&d.root).map_err(|e| e.to_string())?;
        let b = walk::walk(&be, walk::linux::dir_path(&d.root), &name, false, prog, threads);
        info.diag.phases.read = Some(ms_since(t0));
        b
    };
    if prog.cancelled() {
        return Err("cancelled".into());
    }
    let after = disk_space(&d.root);
    #[cfg(windows)]
    let reserved = strata_core::win::reserved_bytes(&d.root);
    #[cfg(not(windows))]
    let reserved = None;
    info.errors = prog.errors.load(Ordering::Relaxed);
    info.diag.unread = prog.take_unread(&d.root);
    let mut tree = finalize_timed(builder, info);
    tree.info.scan_ms = ms_since(t0);
    if tree.info.records == 0 {
        tree.info.records = tree.nodes.len() as u64;
    }
    Ok(finish_volume(tree, before, after, reserved, Space { total: d.total, free: d.free }, elevated))
}

/// Reads the file table of drive `letter`.
#[cfg(windows)]
fn scan_mft(letter: char, name: &str, prog: &Progress) -> Result<strata_core::ntfs::NtfsScan, strata_core::ntfs::ScanError> {
    use strata_core::ntfs::{self, VolumeReader};
    let vol = strata_core::win::WinVolume::open(letter).map_err(|error| ntfs::ScanError { step: Step::OpenVolume, error })?;
    let io = if vol.rotational() { 1 } else { 8 };
    let parse = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    ntfs::scan(&vol, name, prog, io, parse)
}

fn ms_since(t0: Instant) -> u64 {
    t0.elapsed().as_millis() as u64
}

/// `b` as a tree; the time it takes joins the scan's assembling.
fn finalize_timed(b: TreeBuilder, info: TreeInfo) -> Tree {
    let t0 = Instant::now();
    let mut t = b.finalize(info);
    let p: &mut Phases = &mut t.info.diag.phases;
    p.assemble = Some(p.assemble.unwrap_or(0) + ms_since(t0));
    t
}

/// Scans an arbitrary folder with the directory walker.
pub fn scan_folder(path: &str, prog: &Progress) -> Result<Tree, String> {
    if !std::path::Path::new(path).is_dir() {
        return Err(format!("folder not found: {path}"));
    }
    let t0 = Instant::now();
    let threads = walk::default_threads();
    let label = path.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or(path).to_string();
    let mut info = TreeInfo { label: label.clone(), root_path: path.to_string(), method: ScanMethod::Walk, scanned_at: now_secs(), linux: !cfg!(windows), ..Default::default() };
    // file ids on network and WSL shares (\\server\…, \\wsl.localhost\…) are not
    // unique across the mounts below them, so files there are never merged as hard links
    #[cfg(windows)]
    let b = walk::walk(&walk::windows::WinFs::new(!is_remote(path)), walk::windows::wide_path(path), &label, true, prog, threads);
    #[cfg(not(windows))]
    let b = {
        let be = walk::linux::LinuxFs::for_path(path).map_err(|e| e.to_string())?;
        walk::walk(&be, walk::linux::dir_path(path), &label, false, prog, threads)
    };
    if prog.cancelled() {
        return Err("cancelled".into());
    }
    info.diag.phases.read = Some(ms_since(t0));
    info.errors = prog.errors.load(Ordering::Relaxed);
    info.diag.unread = prog.take_unread(path);
    let mut t = finalize_timed(b, info);
    t.info.scan_ms = ms_since(t0);
    t.info.records = t.nodes.len() as u64;
    Ok(t)
}

/// The registered WSL distro whose disk the image at `path` is.
pub fn distro_of<'a>(path: &str, distros: &'a [WslDistro]) -> Option<&'a WslDistro> {
    distros.iter().find(|d| !d.vhdx.is_empty() && same_path(&d.vhdx, path))
}

/// Looks inside the virtual disk image at `path`, in place: the file is only
/// read. The disk of a WSL distro that is running cannot be read that way
/// (WSL holds it), and what is on it changes under a reader; it is scanned
/// from inside the distro instead. `distros` are the distros as last listed;
/// when the file turns out to be in use they are listed again.
pub fn scan_image(path: &str, distros: &[WslDistro], prog: &Progress) -> Result<Tree, String> {
    use strata_core::vdisk::Error;
    let t0 = Instant::now();
    let inside = |d: &WslDistro| -> Result<Tree, String> {
        let (b, info) = wsl_scan(&d.name, prog)?;
        let mut t = strata_core::image::from_helper(b, &info, path, &d.name);
        t.info.scan_ms = t0.elapsed().as_millis() as u64;
        Ok(t)
    };
    // the data-only distros of Docker Desktop and Rancher Desktop run no programs: nothing can look from inside
    let helped = |d: &&WslDistro| !crate::app::is_internal_distro(&d.name);
    if let Some(d) = distro_of(path, distros).filter(|d| d.running).filter(helped) {
        return inside(d);
    }
    // a reader that trips over a damaged image must not leave the tab scanning forever
    let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| strata_core::image::scan(std::path::Path::new(path), prog)));
    let Ok(read) = read else {
        return Err("The image is damaged in a way Strata did not expect, and could not be read.".into());
    };
    match read {
        Ok(s) => Ok(s.tree),
        Err(_) if prog.cancelled() => Err("cancelled".into()),
        Err(Error::InUse(p)) => {
            // a distro started since it was listed, or the list is not here yet
            let now = wsl_distros();
            match distro_of(path, &now) {
                Some(d) if helped(&d) => inside(d),
                Some(d) => Err(format!(
                    "{} is the disk of {}, which is running and holds it. Quit Docker Desktop (or Rancher Desktop) to look inside.",
                    strata_core::vdisk::base_name(path),
                    d.name
                )),
                None => Err(format!("{}. Shut it down first, or look inside a copy of the file.", Error::InUse(p))),
            }
        }
        Err(e) => {
            let mut msg = e.to_string();
            if let Some(first) = msg.get(..1).map(str::to_uppercase) {
                msg.replace_range(..1, &first);
            }
            Err(msg)
        }
    }
}

/// A network share, or the drive letter of a mapped one.
#[cfg(windows)]
fn is_remote(path: &str) -> bool {
    path.starts_with("\\\\") || strata_core::win::volume_info(&path.chars().take(3).collect::<String>()).is_some_and(|v| v.drive_type == strata_core::win::DRIVE_REMOTE)
}

/// Scans `paths` (all on one volume) again, in the shape `Tree::splice`
/// takes: a root named "" with one child per path, named by it (a folder
/// walked, anything else read from the file itself). A path that cannot be
/// read is a child with ERROR, one that is gone is left out. The virtual
/// disks among `disks` inside a folder walked are read from the file too: a
/// running VM's disk is listed with the figures it had when it was opened
/// (see `walk::restat_inside`).
pub fn rescan_paths(paths: &[String], disks: &[String], prog: &Progress) -> Tree {
    let threads = walk::default_threads();
    #[cfg(windows)]
    let b = {
        use strata_core::tree::NONE;
        let dedupe = !paths.first().is_some_and(|p| is_remote(p));
        let be = walk::windows::WinFs::new(dedupe);
        let mut b = TreeBuilder::new(true);
        let root = b.push(NONE, "", flags::DIR, 0, 0, 0);
        b.root = root;
        for p in paths {
            if prog.cancelled() {
                break;
            }
            let wide = walk::windows::wide_path(p);
            match walk::windows::stat_entry(&wide, dedupe) {
                // a junction or other link is read as itself, never followed
                Some(e) if e.descend => {
                    let mut sub = walk::walk(&be, wide, p, true, prog, threads);
                    walk::restat_inside(&mut sub, p, disks, |d| walk::windows::stat_entry(&walk::windows::wide_path(d), dedupe));
                    b.adopt(root, sub, p);
                }
                Some(e) => {
                    prog.files.fetch_add(1, Ordering::Relaxed);
                    b.adopt(root, walk::single(e, p, true), p);
                }
                None if std::fs::symlink_metadata(exact_path(p)).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {}
                None => {
                    b.push(root, p, flags::ERROR, 0, 0, 0);
                }
            }
        }
        b
    };
    #[cfg(not(windows))]
    let b = walk::linux::rescan(paths, disks, prog, threads);
    b.finalize(TreeInfo { label: "rescan".into(), linux: !cfg!(windows), ..Default::default() })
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
    let r = wsl_tree(distro, helperlog::Kind::Scan, "scan /", &[], prog);
    if let Ok((_, info)) = &r {
        helperlog::set_info(distro, info);
    }
    r
}

/// Scans `paths` (Linux paths) inside a distro again through the helper: a
/// tree whose root holds one child per path, named by it, none for a path
/// that is gone (see `Tree::splice`), and the distro's filesystem figures.
pub fn wsl_rescan(distro: &str, paths: &[String], prog: &Progress) -> Result<(Tree, HelperInfo), String> {
    let mut input = Vec::new();
    for p in paths {
        input.extend_from_slice(p.as_bytes());
        input.push(0);
    }
    let (b, info) = wsl_tree(distro, helperlog::Kind::Rescan, &format!("rescan {}", paths.len()), &input, prog)?;
    Ok((b.finalize(TreeInfo { label: distro.to_string(), root_path: "/".into(), linux: true, ..Default::default() }), info))
}

/// Runs helper command `cmd` inside a distro with `input` on its stdin (after
/// the helper itself, once it has said hello: a busybox `head -c` reads past
/// what it copies) and decodes the tree it writes. The call is kept for the
/// diagnostics.
fn wsl_tree(distro: &str, kind: helperlog::Kind, cmd: &str, input: &[u8], prog: &Progress) -> Result<(TreeBuilder, HelperInfo), String> {
    let mut run = helperlog::begin(distro, kind);
    let r = wsl_tree_call(distro, cmd, input, prog, &mut run.call);
    run.finish(r.as_ref().err().map(String::as_str).filter(|e| *e != "cancelled"));
    r
}

fn wsl_tree_call(distro: &str, cmd: &str, input: &[u8], prog: &Progress, call: &mut Call) -> Result<(TreeBuilder, HelperInfo), String> {
    #[cfg(windows)]
    {
        use std::io::{Read, Write};
        if HELPER.len() < 1024 {
            return Err("this build has no embedded WSL helper".into());
        }
        // with input after it, the helper's own bytes are counted off; a plain scan reads to the end as always
        let script = strata_core::wsl::helper_script(cmd, (!input.is_empty()).then_some(HELPER.len()));
        let mut child = win::command("wsl.exe")
            .args(["-d", distro, "-u", "root", "--exec", "/bin/sh", "-c", &script])
            .env("WSL_UTF8", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start wsl.exe: {e}"))?;
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        // the hello's signal; the helper's end (its stderr closed) drops it, and the input with it
        let (hello_tx, hello_rx) = std::sync::mpsc::channel::<()>();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(HELPER);
            if !input.is_empty() && hello_rx.recv().is_ok() {
                let _ = stdin.write_all(&input);
            }
        });
        let stderr = child.stderr.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let kept = helperlog::Kept::default();
        let keep = kept.clone();
        let files = &prog.files as *const _ as usize;
        let dirs = &prog.dirs as *const _ as usize;
        let bytes = &prog.bytes as *const _ as usize;
        let reader = std::thread::spawn(move || {
            let files = unsafe { &*(files as *const std::sync::atomic::AtomicU64) };
            let dirs = unsafe { &*(dirs as *const std::sync::atomic::AtomicU64) };
            let bytes = unsafe { &*(bytes as *const std::sync::atomic::AtomicU64) };
            // the version in the hello, once it came
            let mut hello: Option<Option<String>> = None;
            keep.read(stderr, |line| {
                match helperlog::line(line) {
                    helperlog::Line::Progress([f, d, b]) => {
                        files.store(f, Ordering::Relaxed);
                        dirs.store(d, Ordering::Relaxed);
                        bytes.store(b, Ordering::Relaxed);
                    }
                    helperlog::Line::Hello { version, .. } => {
                        hello = Some(version.map(String::from));
                        let _ = hello_tx.send(());
                    }
                    helperlog::Line::Done => {}
                    helperlog::Line::Text => return true,
                }
                false
            });
            // the end of the helper: a writer waiting for the hello stops
            drop(hello_tx);
            hello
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
        if let Ok(Some(version)) = reader.join() {
            call.said_hello(version.as_deref());
        }
        call.stderr = kept.lines();
        call.exit_code = status.as_ref().ok().and_then(|s| s.code());
        if !out.starts_with(strata_core::codec::MAGIC) {
            // no tree: what wsl.exe said instead
            let said = helperlog::Kept::default();
            said.read(&out[..out.len().min(64 << 10)], |_| true);
            call.stdout = said.lines();
        }
        if killed.load(Ordering::Relaxed) {
            let by_user = prog.cancelled();
            call.ended_by = Some(if by_user { helperlog::EndedBy::User } else { helperlog::EndedBy::Watchdog });
            return Err(if by_user { "cancelled".into() } else { "no response from WSL for two minutes".into() });
        }
        read.map_err(|e| e.to_string())?;
        let status = status?;
        if !status.success() || out.len() < 12 {
            return Err(call.last_words().map_or_else(|| format!("helper exited with {status}"), String::from));
        }
        strata_core::codec::decode(&out).map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = (distro, cmd, input, prog, call);
        Err("WSL is only available on Windows".into())
    }
}

/// The helper's answer for one path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RmAnswer {
    /// Bytes it freed (files with no other hard link, and folders).
    pub freed: u64,
    pub error: Option<String>,
    /// A folder deleted in part: what stayed.
    pub left: Option<RmLeft>,
}

/// What a folder deleted in part inside WSL kept, relative to it ("a/b").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RmLeft {
    /// Could not be deleted ("" for the folder itself).
    pub kept: Vec<String>,
    /// Folders not looked into (mounts, unreadable): all in them stays.
    pub untouched: Vec<String>,
    /// More stayed than listed.
    pub more: bool,
}

/// Deletes paths inside a distro through the helper; a path given with a
/// time (Unix seconds) is kept if anything in it changed after that time.
/// `answered` hears of each path as it is done. Nothing is handed over before
/// the helper has said it speaks `rm-stream`; then at most two paths are ahead
/// of its answers, so once `stop` is set the path being deleted and at most
/// one more still go, and the paths never handed over are left out of the
/// answer. A stop before the hello ends the helper at once (nothing was
/// handed to it). The helper says it is alive every few seconds while one
/// path takes long: no hello in two minutes, or a minute without a line
/// after it, ends it. Returns (path, answer).
pub fn wsl_rm(distro: &str, paths: &[(String, Option<i64>)], stop: &AtomicBool, answered: &mut dyn FnMut(&str)) -> Vec<(String, RmAnswer)> {
    #[cfg(windows)]
    {
        use std::io::{Read, Write};
        use std::sync::mpsc::RecvTimeoutError;
        /// Paths handed to the helper ahead of its answers: the next one is
        /// ready when one is done, and a stop finds little queued.
        const IN_FLIGHT: usize = 2;
        let mut run = helperlog::begin(distro, helperlog::Kind::Delete);
        run.call.paths = Some(paths.len());
        let script = strata_core::wsl::helper_script("rm-stream", Some(HELPER.len()));
        let child = win::command("wsl.exe")
            .args(["-d", distro, "-u", "root", "--exec", "/bin/sh", "-c", &script])
            .env("WSL_UTF8", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                let e = format!("cannot start wsl.exe: {e}");
                run.call.paths_failed = Some(paths.len());
                run.finish(Some(&e));
                return paths.iter().map(|p| (p.0.clone(), RmAnswer { error: Some(e.clone()), ..Default::default() })).collect();
            }
        };
        // on a thread the deletes never wait for (none of the scope below)
        let stderr = child.stderr.take().map(|p| helperlog::Tail::spawn(p, |_| true));
        let t0 = Instant::now();
        // seconds after t0 of the last line; whether the hello came; whether the reading is over
        let (last, hello_seen, done) = (AtomicU64::new(0), AtomicBool::new(false), AtomicBool::new(false));
        let pid = child.id();
        let sent = std::sync::atomic::AtomicUsize::new(0);
        let mut lines: Vec<String> = Vec::new();
        let ended_by: std::sync::OnceLock<helperlog::EndedBy> = std::sync::OnceLock::new();
        let mut status = None;
        let call = &mut run.call;
        std::thread::scope(|sc| {
            // a distro that never starts the helper, or a helper that goes quiet, is ended,
            // so the dialog never waits forever; so is a helper not yet started when the user stops
            sc.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    let quiet = t0.elapsed().as_secs().saturating_sub(last.load(Ordering::Relaxed));
                    let hello = hello_seen.load(Ordering::Relaxed);
                    let stopped = !hello && stop.load(Ordering::Relaxed);
                    if stopped || quiet > if hello { 60 } else { 120 } {
                        let _ = ended_by.set(if stopped { helperlog::EndedBy::User } else { helperlog::EndedBy::Watchdog });
                        let _ = win::command("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).status();
                        break;
                    }
                }
            });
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
            // what stands on stdout in place of a hello, and what comes after it
            let said = helperlog::Kept::default();
            let mut more = None;
            if let Some(so) = child.stdout.take() {
                use std::io::BufRead;
                let mut so = std::io::BufReader::new(so);
                for line in so.by_ref().lines().map_while(Result::ok) {
                    last.store(t0.elapsed().as_secs(), Ordering::Relaxed);
                    let v = serde_json::from_str::<serde_json::Value>(&line).unwrap_or_default();
                    if v.get("alive").is_some() {
                        continue;
                    }
                    if !hello_seen.load(Ordering::Relaxed) {
                        if !rm_hello(&line) {
                            // not the helper this app was built with: nothing is handed over
                            said.read(line.as_bytes(), |_| true);
                            break;
                        }
                        call.said_hello(v["version"].as_str());
                        hello_seen.store(true, Ordering::Relaxed);
                    } else {
                        answered(v["path"].as_str().unwrap_or(""));
                        lines.push(line);
                    }
                    let _ = ack.send(());
                }
                if !hello_seen.load(Ordering::Relaxed) {
                    more = Some(helperlog::Tail::spawn(so, |_| true));
                }
            }
            drop(ack);
            if !hello_seen.load(Ordering::Relaxed) {
                // mostly it has ended on its own, and its exit code tells why
                status = helperlog::exit_within(&mut child, helperlog::PIPE_WAIT);
                if status.is_none() {
                    let _ = ended_by.set(helperlog::EndedBy::App);
                    let _ = child.kill();
                }
            }
            let waited = child.wait().ok();
            status = status.or(waited);
            done.store(true, Ordering::Relaxed);
            call.stdout = said.lines();
            call.stdout.extend(more.map(|m| m.take(helperlog::PIPE_WAIT)).unwrap_or_default());
        });
        let (hello, stopped) = (hello_seen.load(Ordering::Relaxed), stop.load(Ordering::Relaxed));
        call.stderr = stderr.map(|t| t.take(helperlog::PIPE_WAIT)).unwrap_or_default();
        call.exit_code = status.and_then(|s| s.code());
        call.ended_by = ended_by.get().copied();
        let silent = (call.ended_by == Some(helperlog::EndedBy::Watchdog)).then_some("no answer for two minutes");
        let res = rm_results(hello, &lines, paths, sent.load(Ordering::Relaxed), stopped, call.last_words().or(silent));
        call.paths_failed = Some(res.iter().filter(|r| r.1.error.is_some()).count());
        let error = match (hello, call.ended_by) {
            (false, _) => res.first().and_then(|r| r.1.error.clone()),
            (true, Some(_)) => Some("no line from the helper for a minute".into()),
            (true, None) => status.filter(|s| !s.success()).map(|s| format!("helper exited with {s}")),
        };
        if hello {
            for e in res.iter().filter_map(|r| r.1.error.as_deref()) {
                call.path_error(e);
            }
        }
        run.finish(error.as_deref());
        res
    }
    #[cfg(not(windows))]
    {
        let _ = (distro, stop, answered);
        paths.iter().map(|p| (p.0.clone(), RmAnswer { error: Some("WSL is only available on Windows".into()), ..Default::default() })).collect()
    }
}

/// Whether a line is the helper's `rm-stream` hello.
#[cfg_attr(not(windows), allow(dead_code))]
fn rm_hello(line: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line).is_ok_and(|v| v["hello"] == "rm-stream")
}

/// The answer of `wsl_rm` from what the helper said: every path gets one,
/// except those a stop kept from being handed over. `said` is the last thing
/// the shell or wsl.exe said, the reason when no helper came.
#[cfg_attr(not(windows), allow(dead_code))]
fn rm_results(hello: bool, lines: &[String], paths: &[(String, Option<i64>)], sent: usize, stopped: bool, said: Option<&str>) -> Vec<(String, RmAnswer)> {
    let fail = |why: &str| RmAnswer { error: Some(why.to_string()), ..Default::default() };
    if !hello {
        // stopped before the helper was there: nothing was handed over
        if stopped {
            return Vec::new();
        }
        let why = said.unwrap_or("a missing or old helper, or /tmp not usable there");
        let why = format!("the Strata helper did not start inside WSL ({why}); nothing was deleted there");
        return paths.iter().map(|p| (p.0.clone(), fail(&why))).collect();
    }
    let strings = |v: &serde_json::Value| v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    let mut res = Vec::new();
    for line in lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let Some(p) = v["path"].as_str() else { continue };
        let left = (v.get("kept").is_some() || v.get("untouched").is_some()).then(|| RmLeft {
            kept: strings(&v["kept"]),
            untouched: strings(&v["untouched"]),
            more: v["more"].as_bool().unwrap_or(false),
        });
        res.push((p.to_string(), RmAnswer { freed: v["freed"].as_u64().unwrap_or(0), error: v["error"].as_str().map(String::from), left }));
    }
    for (i, (p, _)) in paths.iter().enumerate() {
        if res.iter().any(|(q, _)| q == p) || (i >= sent && stopped) {
            continue;
        }
        res.push((p.clone(), fail(if i < sent { "no answer from WSL" } else { "not handed to WSL: the helper stopped answering" })));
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

/// The hashes of `paths` from what the helper wrote ("path<TAB>hex", or
/// "path<TAB>!error"), and why the call as a whole failed, if it did. Files
/// without a hash are counted in `call`, with some of their errors.
#[cfg_attr(not(windows), allow(dead_code))]
fn hash_answers(out: &str, paths: &[String], call: &mut Call) -> (Vec<Option<String>>, Option<String>) {
    let mut map: rustc_hash::FxHashMap<&str, Result<&str, &str>> = rustc_hash::FxHashMap::default();
    let other = helperlog::Kept::default();
    for line in out.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)) {
        match line.rsplit_once('\t') {
            Some((p, h)) => {
                map.insert(p, h.strip_prefix('!').map_or(Ok(h), Err));
            }
            None => other.read(line.as_bytes(), |_| true),
        }
    }
    let answers: Vec<Option<&Result<&str, &str>>> = paths.iter().map(|p| map.get(p.as_str())).collect();
    for e in answers.iter().filter_map(|a| a.and_then(|r| r.err())) {
        call.path_error(e);
    }
    call.stdout = other.lines();
    let silent = answers.iter().filter(|a| a.is_none()).count();
    let res: Vec<Option<String>> = answers.into_iter().map(|a| a.and_then(|r| r.ok()).map(String::from)).collect();
    call.paths_failed = Some(res.iter().filter(|r| r.is_none()).count());
    let error = match call.exit_code {
        _ if !call.hello => Some(format!("the Strata helper did not start inside WSL ({})", call.last_words().unwrap_or("it said nothing"))),
        Some(0) if silent == 0 => None,
        Some(0) => Some(format!("no answer for {silent} of {} files", paths.len())),
        Some(c) => Some(format!("helper exited with code {c}")),
        None => Some("helper ended without an exit code".into()),
    };
    (res, error)
}

/// Hashes files inside a distro through the helper.
pub fn wsl_hash(distro: &str, paths: &[String], full: bool) -> Vec<Option<String>> {
    #[cfg(windows)]
    {
        use std::io::{Read, Write};
        let mut run = helperlog::begin(distro, helperlog::Kind::Hash);
        let call = &mut run.call;
        call.paths = Some(paths.len());
        let script = strata_core::wsl::helper_script("hash", Some(HELPER.len()));
        let child = win::command("wsl.exe")
            .args(["-d", distro, "-u", "root", "--exec", "/bin/sh", "-c", &script])
            .env("WSL_UTF8", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                call.paths_failed = Some(paths.len());
                run.finish(Some(&format!("cannot start wsl.exe: {e}")));
                return vec![None; paths.len()];
            }
        };
        let hello = std::sync::Arc::new(parking_lot::Mutex::new(None::<Option<String>>));
        let heard = hello.clone();
        let stderr = child.stderr.take().map(|p| {
            helperlog::Tail::spawn(p, move |line| match helperlog::line(line) {
                helperlog::Line::Hello { version, .. } => {
                    *heard.lock() = Some(version.map(String::from));
                    false
                }
                _ => true,
            })
        });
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
        let mut out = Vec::new();
        if let Some(mut so) = child.stdout.take() {
            let _ = so.read_to_end(&mut out);
        }
        let _ = writer.join();
        let status = child.wait().ok();
        call.stderr = stderr.map(|t| t.take(helperlog::PIPE_WAIT)).unwrap_or_default();
        if let Some(version) = hello.lock().take() {
            call.said_hello(version.as_deref());
        }
        call.exit_code = status.and_then(|s| s.code());
        let (res, error) = hash_answers(&String::from_utf8_lossy(&out), paths, call);
        run.finish(error.as_deref());
        res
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

/// What `docker system df` says; how it went is kept for the diagnostics.
pub fn docker_df() -> Option<DockerDf> {
    #[cfg(windows)]
    {
        let (df, answer) = if win::has_program("docker.exe") {
            docker_answer(helperlog::ask(win::command("docker.exe").args(["system", "df", "--format", "{{json .}}"]), std::time::Duration::from_secs(8)))
        } else {
            (None, Answer::not_installed())
        };
        helperlog::MACHINE.lock().docker = Some(answer);
        df
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// The figures in the answer of `docker system df`, and the answer as the
/// diagnostics keep it: without them, or failed when there are none.
#[cfg_attr(not(windows), allow(dead_code))]
fn docker_answer(mut a: Answer) -> (Option<DockerDf>, Answer) {
    use helperlog::Status;
    let df = parse_docker_df(&a.output.join("\n")).filter(|_| a.status != Status::TimedOut);
    if df.is_some() {
        a.output.clear();
    } else if a.status == Status::Ok {
        a.status = Status::Failed;
        a.error.get_or_insert_with(|| "no figures in its answer".into());
    }
    (df, a)
}

/// Asks `wsl.exe --version`, for the diagnostics. The WSL that comes with
/// Windows does not know the option and fails with its usage text.
pub fn ask_wsl_version() {
    #[cfg(windows)]
    {
        let a = helperlog::ask(win::command("wsl.exe").arg("--version").env("WSL_UTF8", "1"), std::time::Duration::from_secs(20));
        helperlog::MACHINE.lock().wsl = Some(a);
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

/// Opens a link for another app (steam://uninstall/…).
pub fn open_link(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        if win::shell_open("open", url, None) {
            return Ok(());
        }
    }
    Err(format!("could not open {url}"))
}

/// Opens a PowerShell window running `script`. The window gets a real console,
/// so prompts work, and stays open at the end so the output can be read.
pub fn powershell_window(script: &str, admin: bool) -> Result<Child, String> {
    #[cfg(windows)]
    {
        // on the command line, not in a file another program could change before it runs elevated
        let enc = encode_ps(script);
        // the longest command line Windows takes, with room for the program and its switches
        if enc.len() > 32_000 {
            return Err("too many commands for one window; run fewer at a time".into());
        }
        let verb = if admin && !is_elevated() { "runas" } else { "open" };
        match win::shell_exec_process(verb, "powershell.exe", &format!("-NoExit -NoProfile -EncodedCommand {enc}")) {
            Some(h) => Ok(Child { h }),
            None if verb == "runas" => Err("elevation was cancelled".into()),
            None => Err("could not start PowerShell".into()),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (script, admin);
        Err("commands run on Windows only".into())
    }
}

/// Opens a terminal window running the bash script `name` in the Windows
/// folder `dir` inside a distro: no quoting through cmd.exe/wsl.exe.
pub fn wsl_window(distro: &str, root: bool, dir: &str, name: &str) -> Result<Child, String> {
    #[cfg(windows)]
    {
        let user = if root { "-u root " } else { "" };
        let params = format!("-d {} {user}--cd {} -- bash {name}", win_quote(distro), win_quote(dir));
        win::shell_exec_process("open", "wsl.exe", &params).map(|h| Child { h }).ok_or_else(|| "could not start wsl.exe".into())
    }
    #[cfg(not(windows))]
    {
        let _ = (distro, root, dir, name);
        Err("commands run on Windows only".into())
    }
}

/// The names of the programs that hold any of `files` open, from the Windows
/// Restart Manager (it knows files only, not folders).
pub fn programs_using(files: &[String]) -> Vec<String> {
    #[cfg(windows)]
    unsafe {
        use windows::core::{HSTRING, PCWSTR, PWSTR};
        use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
        use windows::Win32::System::RestartManager::{RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY, RM_PROCESS_INFO};
        let mut session = 0u32;
        let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
        if files.is_empty() || RmStartSession(&mut session, None, PWSTR(key.as_mut_ptr())) != ERROR_SUCCESS {
            return Vec::new();
        }
        let wide: Vec<HSTRING> = files.iter().map(|f| HSTRING::from(f.as_str())).collect();
        let names: Vec<PCWSTR> = wide.iter().map(|w| PCWSTR(w.as_ptr())).collect();
        let mut out: Vec<String> = Vec::new();
        if RmRegisterResources(session, Some(&names), None, None) == ERROR_SUCCESS {
            let mut list: Vec<RM_PROCESS_INFO> = Vec::new();
            // the list may grow between the calls
            for _ in 0..4 {
                let (mut needed, mut count, mut why) = (0u32, list.len() as u32, 0u32);
                let r = RmGetList(session, &mut needed, &mut count, (!list.is_empty()).then_some(list.as_mut_ptr()), &mut why);
                if r == ERROR_MORE_DATA {
                    list = vec![RM_PROCESS_INFO::default(); needed as usize + 4];
                    continue;
                }
                list.truncate(if r == ERROR_SUCCESS { count as usize } else { 0 });
                break;
            }
            for p in &list {
                let n = &p.strAppName;
                let name = String::from_utf16_lossy(&n[..n.iter().position(|&c| c == 0).unwrap_or(n.len())]).trim().to_string();
                if !name.is_empty() && !out.contains(&name) {
                    out.push(name);
                }
            }
        }
        let _ = RmEndSession(session);
        out
    }
    #[cfg(not(windows))]
    {
        let _ = files;
        Vec::new()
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

/// Moves paths to the Recycle Bin. Each path is first opened and checked to
/// still lead where the scan saw it (see `delete_permanent_ex`); that handle
/// stays open while the shell works, so no folder above can be renamed meanwhile.
pub fn recycle(paths: &[String]) -> Vec<Deleted> {
    #[cfg(windows)]
    {
        let mut res: Vec<Option<Deleted>> = vec![None; paths.len()];
        let mut held = Vec::new();
        let mut go: Vec<(usize, String)> = Vec::new();
        for (i, p) in paths.iter().enumerate() {
            // the shell trims a trailing dot or space and would recycle a sibling
            if shell_unsafe(p) {
                res[i] = Some(Deleted::Failed("its name or a folder above it ends in a dot or space, which the Recycle Bin cannot handle; delete it permanently instead".into()));
                continue;
            }
            match Entry::open(p, false) {
                Ok(e) => {
                    held.push(e);
                    go.push((i, p.clone()));
                }
                Err(d) => res[i] = Some(d),
            }
        }
        let list: Vec<String> = go.iter().map(|x| x.1.clone()).collect();
        let out = std::thread::spawn(move || recycle_sta(&list)).join().unwrap_or_default();
        drop(held);
        for (k, (i, _)) in go.iter().enumerate() {
            res[*i] = Some(match out.get(k) {
                Some(None) => Deleted::Done,
                Some(Some(e)) => Deleted::Failed(e.clone()),
                None => Deleted::Failed("no result from Windows".into()),
            });
        }
        res.into_iter().map(|r| r.unwrap_or(Deleted::Failed("no result from Windows".into()))).collect()
    }
    #[cfg(not(windows))]
    {
        delete_permanent_ex(paths, &[], &AtomicBool::new(false), &|_| None, &|_| {}, &|_, _| {})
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

/// Deletes paths permanently, folders in parallel.
#[cfg(test)]
pub fn delete_permanent(paths: &[String]) -> Vec<Option<String>> {
    delete_permanent_ex(paths, &[], &AtomicBool::new(false), &|_| None, &|_| {}, &|_, _| {})
        .into_iter()
        .map(|r| match r {
            Deleted::Done => None,
            Deleted::Failed(e) | Deleted::Moved(e) | Deleted::Stopped(Some(e)) | Deleted::Kept(e) => Some(e),
            Deleted::Gone => Some("not found".into()),
            Deleted::NotStarted | Deleted::Stopped(None) => Some("stopped".into()),
        })
        .collect()
}

/// What became of one path given to `delete_permanent_ex` or `recycle`, and
/// the error of a path that leads somewhere else than at the scan.
pub use strata_core::rmtree::{Deleted, MOVED};

/// Threads of the delete pool: deleting is mostly waiting on the file system
/// and its filter drivers, so two per core (at most 32), like the directory walk.
pub(crate) fn delete_threads() -> usize {
    walk::default_threads().min(32)
}

/// Pool for permanent deletes, `delete_threads()` strong.
pub(crate) fn delete_pool() -> &'static rayon::ThreadPool {
    static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| new_delete_pool(delete_threads()).expect("delete pool"))
}

/// A pool of `n` delete threads (the delete benchmark compares counts).
pub(crate) fn new_delete_pool(n: usize) -> Result<rayon::ThreadPool, rayon::ThreadPoolBuildError> {
    rayon::ThreadPoolBuilder::new().num_threads(n).thread_name(|i| format!("delete-{i}")).build()
}

/// Deletes paths permanently, in turn: a path begins once less than
/// `rmtree::WINDOW` files are left of those under way, by `files[i]` (what
/// path i held at the scan; none given counts as 0), so small ones go
/// together and a big one alone until it nears its end; a stop leaves only
/// those under way part-deleted.
///
/// Every path is first opened as the entry itself (a link is never followed)
/// and checked to really be where the scan saw it: the path Windows reports
/// for the open entry must be the expected one, so a folder on the way that
/// was swapped for a junction since the scan is caught. A file or link is
/// then deleted through that handle. A folder stays open without delete
/// sharing while it is emptied, so neither it nor a folder above it can be
/// renamed or replaced (NTFS refuses to rename a folder with something open
/// inside); its path is checked again before each batch of its files and
/// before each subfolder all the same. Everything inside goes by name inside
/// its open folder (never through a link, with no path to walk), each file
/// with one open; every folder of every path is its own task on the delete
/// pool, and a folder goes once all in it is gone. A path that went is
/// opened once more by path: the same entry still there is an error,
/// whatever Windows said (wine takes deletes it then cannot carry out). A
/// stop is seen before every file and folder; what is on its way out then
/// still goes. `on_begin(i)` comes as path i begins, before it is opened:
/// the caller's last look, Some(r) leaves it alone with r as its result. A
/// path not found then is `Gone`. `on_file(i)` follows every file or link
/// deleted inside the folder `paths[i]`; `on_done(i, r)` comes once per
/// path, as soon as it is finished (`NotStarted` when it never began).
pub fn delete_permanent_ex(
    paths: &[String],
    files: &[u64],
    stop: &AtomicBool,
    on_begin: &(dyn Fn(usize) -> Option<Deleted> + Sync),
    on_file: &(dyn Fn(usize) + Sync),
    on_done: &(dyn Fn(usize, &Deleted) + Sync),
) -> Vec<Deleted> {
    delete_permanent_on(delete_pool(), paths, files, stop, on_begin, on_file, on_done)
}

/// `delete_permanent_ex` on a given pool (the delete benchmark compares thread counts).
pub fn delete_permanent_on(
    pool: &rayon::ThreadPool,
    paths: &[String],
    files: &[u64],
    stop: &AtomicBool,
    on_begin: &(dyn Fn(usize) -> Option<Deleted> + Sync),
    on_file: &(dyn Fn(usize) + Sync),
    on_done: &(dyn Fn(usize, &Deleted) + Sync),
) -> Vec<Deleted> {
    #[cfg(windows)]
    {
        use strata_core::rmtree::{delete_trees, Start};
        let fs = WinTrees::new(paths);
        let start = |i: usize| {
            if let Some(r) = on_begin(i) {
                return Start::Done(r);
            }
            match Entry::open(&paths[i], true) {
                Err(d) => Start::Done(d),
                Ok(h) => {
                    let _ = fs.ids[i].set(h.id);
                    // a file, or a link: the entry itself goes, never what a link points to
                    if h.folder {
                        Start::Folder(h)
                    } else {
                        Start::Done(h.delete().map_or_else(|e| Deleted::Failed(e.to_string()), |_| Deleted::Done))
                    }
                }
            }
        };
        let work: Vec<u64> = (0..paths.len()).map(|i| files.get(i).copied().unwrap_or(0)).collect();
        pool.install(|| delete_trees(&fs, &work, &start, stop, on_file, on_done))
    }
    // development builds elsewhere: by path, all at once
    #[cfg(not(windows))]
    {
        use rayon::prelude::*;
        let _ = (files, on_file);
        pool.install(|| {
            paths
                .par_iter()
                .enumerate()
                .map(|(i, p)| {
                    let r = match stop.load(Ordering::Relaxed).then_some(Deleted::NotStarted).or_else(|| on_begin(i)) {
                        Some(r) => r,
                        None => match std::fs::symlink_metadata(p) {
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Deleted::Gone,
                            m => {
                                let r = m.and_then(|m| if m.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) });
                                r.map_or_else(|e| Deleted::Failed(e.to_string()), |_| Deleted::Done)
                            }
                        },
                    };
                    on_done(i, &r);
                    r
                })
                .collect()
        })
    }
}

/// Opens `name` inside the open folder `at`: the entry itself, never through
/// a link, and with no path to walk (nothing on the way can have been
/// swapped). Gone or on its way out is `NotFound`.
#[cfg(windows)]
fn open_rel(at: &std::fs::File, name: &[u16], access: u32, share: u32, options: u32) -> std::io::Result<std::fs::File> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::sync::atomic::AtomicU32;
    use windows::core::PWSTR;
    use windows::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows::Wdk::Storage::FileSystem::{NtOpenFile, FILE_OPEN_REPARSE_POINT};
    use windows::Win32::Foundation::{RtlNtStatusToDosError, HANDLE, OBJECT_ATTRIBUTE_FLAGS, OBJ_DONT_REPARSE, STATUS_DELETE_PENDING, STATUS_INVALID_PARAMETER, UNICODE_STRING};
    use windows::Win32::System::IO::IO_STATUS_BLOCK;
    // older Windows 10 rejects OBJ_DONT_REPARSE: dropped for good then, as std does
    static ATTRS: AtomicU32 = AtomicU32::new(OBJ_DONT_REPARSE.0);
    // an empty name would open `at` itself
    let bytes = match u16::try_from(name.len() * 2) {
        Ok(b) if b > 0 && !name.contains(&(b'\\' as u16)) => b,
        _ => return Err(std::io::Error::from_raw_os_error(123)),
    };
    let us = UNICODE_STRING { Length: bytes, MaximumLength: bytes, Buffer: PWSTR(name.as_ptr() as *mut u16) };
    loop {
        let attrs = ATTRS.load(Ordering::Relaxed);
        let oa = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: HANDLE(at.as_raw_handle()),
            ObjectName: &us,
            Attributes: OBJECT_ATTRIBUTE_FLAGS(attrs),
            ..Default::default()
        };
        let (mut h, mut io) = (HANDLE::default(), IO_STATUS_BLOCK::default());
        let st = unsafe { NtOpenFile(&mut h, access, &oa, &mut io, share, options | FILE_OPEN_REPARSE_POINT.0) };
        if st.0 >= 0 {
            return Ok(unsafe { std::fs::File::from_raw_handle(h.0) });
        }
        if st == STATUS_INVALID_PARAMETER && attrs != 0 {
            ATTRS.store(0, Ordering::Relaxed);
            continue;
        }
        // someone else deletes it (Windows would say access denied)
        if st == STATUS_DELETE_PENDING {
            return Err(std::io::Error::from_raw_os_error(2));
        }
        return Err(std::io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(st) } as i32));
    }
}

/// Marks the open entry for deletion: gone once closed, with its name gone at
/// once (POSIX semantics) and read-only ignored where Windows allows it (NTFS,
/// 10 1809+); plainly otherwise.
#[cfg(windows)]
fn dispose(f: &std::fs::File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::*;
    let h = HANDLE(f.as_raw_handle());
    let set = |class, info: *const std::ffi::c_void, size: usize| unsafe { SetFileInformationByHandle(h, class, info, size as u32) };
    let flags = FILE_DISPOSITION_FLAG_DELETE.0 | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0 | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0;
    let ex = FILE_DISPOSITION_INFO_EX { Flags: FILE_DISPOSITION_INFO_EX_FLAGS(flags) };
    if set(FileDispositionInfoEx, &ex as *const _ as _, std::mem::size_of_val(&ex)).is_ok() {
        return Ok(());
    }
    let del = FILE_DISPOSITION_INFO { DeleteFile: true };
    set(FileDispositionInfo, &del as *const _ as _, std::mem::size_of_val(&del)).map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
}

/// A file, folder or link opened as itself (links not followed) for deleting.
#[cfg(windows)]
struct Entry {
    f: std::fs::File,
    /// A real folder (not a link to one).
    folder: bool,
    attrs: u32,
    links: u32,
    /// Opened with the right to change attributes (to clear read-only).
    write_attrs: bool,
    /// Opened with the right to delete it: a folder another program holds
    /// open is emptied all the same, but stays.
    can_delete: bool,
    /// Volume serial and file index, where known (opened by path).
    id: Option<(u32, u64)>,
}

#[cfg(windows)]
impl Entry {
    const DELETE: u32 = 0x0001_0000;
    /// FILE_LIST_DIRECTORY (FILE_READ_DATA for a file).
    const LIST: u32 = 0x0001;
    const READ_ATTRS: u32 = 0x0080;
    const WRITE_ATTRS: u32 = 0x0100;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    /// FILE_SHARE_READ | FILE_SHARE_WRITE; with FILE_SHARE_DELETE.
    const SHARE_RW: u32 = 0x1 | 0x2;
    const SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
    /// FILE_SYNCHRONOUS_IO_NONALERT: listed as an ordinary handle.
    const SYNC_IO: u32 = 0x20;

    /// Opens `p` and checks it is still where the scan saw it. A folder is
    /// held (no delete sharing), unless `hold` is off: then everyone may
    /// move or delete it meanwhile (the Recycle Bin does), and the handle
    /// only keeps the folders above it from being renamed.
    fn open(p: &str, hold: bool) -> Result<Entry, Deleted> {
        let exact = exact_path(p);
        let mut tries = 0;
        let e = loop {
            match Self::open_at(&exact, hold) {
                // opened elsewhere without sharing: a few more tries, never on without the hold
                Err(e) if e.raw_os_error() == Some(32) && tries < 5 => std::thread::sleep(std::time::Duration::from_millis(100 << tries)),
                Err(e) if e.raw_os_error() == Some(32) => return Err(Deleted::Failed("in use by another program; nothing was deleted".into())),
                // removed or moved since the scan: nothing to delete there
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(Deleted::Gone),
                r => break r.map_err(|e| Deleted::Failed(e.to_string()))?,
            }
            tries += 1;
        };
        if !e.still_at(p) {
            return Err(Deleted::Moved(MOVED.into()));
        }
        Ok(e)
    }

    fn open_at(p: &std::path::Path, hold: bool) -> std::io::Result<Entry> {
        use std::os::windows::fs::OpenOptionsExt;
        // DELETE | FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY (| FILE_WRITE_ATTRIBUTES); read and
        // write sharing, delete sharing only without the hold; FILE_FLAG_BACKUP_SEMANTICS |
        // FILE_FLAG_OPEN_REPARSE_POINT (the entry itself, never what a link points to)
        let (access, share) = if hold { (Self::DELETE | Self::READ_ATTRS | Self::LIST, Self::SHARE_RW) } else { (Self::READ_ATTRS, Self::SHARE_ALL) };
        let open = |a: u32| std::fs::OpenOptions::new().access_mode(a).share_mode(share).custom_flags(0x0200_0000 | 0x0020_0000).open(p);
        let denied = |e: &std::io::Error| hold && e.kind() == std::io::ErrorKind::PermissionDenied;
        let (f, write_attrs) = match open(access | if hold { Self::WRITE_ATTRS } else { 0 }) {
            Ok(f) => (f, hold),
            Err(e) if denied(&e) => match open(access) {
                Ok(f) => (f, false),
                // a file that may be deleted but not read
                Err(e) if denied(&e) => (open(access & !Self::LIST)?, false),
                Err(e) => return Err(e),
            },
            Err(e) => return Err(e),
        };
        Self::from_file(f, write_attrs)
    }

    /// Opens `name` inside the open folder `at`, as itself. A folder is held
    /// like a target (no delete sharing) while it is emptied; one another
    /// program holds open is opened without the right to delete it, so what
    /// is inside still goes. A file is opened only to be deleted, never read.
    fn open_in(at: &Entry, name: &[u16], folder: bool) -> std::io::Result<Entry> {
        let denied = |e: &std::io::Error| e.kind() == std::io::ErrorKind::PermissionDenied;
        if !folder {
            let open = |a: u32| open_rel(&at.f, name, Self::DELETE | Self::READ_ATTRS | a, Self::SHARE_ALL, 0);
            let (f, write_attrs) = match open(Self::WRITE_ATTRS) {
                Ok(f) => (f, true),
                Err(e) if denied(&e) => (open(0)?, false),
                Err(e) => return Err(e),
            };
            return Self::from_file(f, write_attrs);
        }
        let open = |a: u32, share: u32| open_rel(&at.f, name, Self::LIST | Self::READ_ATTRS | Self::SYNCHRONIZE | a, share, Self::SYNC_IO);
        let mut tries = 0;
        loop {
            let r = match open(Self::DELETE | Self::WRITE_ATTRS, Self::SHARE_RW) {
                Ok(f) => Ok((f, true)),
                Err(e) if denied(&e) => match open(Self::DELETE, Self::SHARE_RW) {
                    Ok(f) => Ok((f, false)),
                    // may be emptied but not removed: removing it says so
                    Err(e) if denied(&e) => open(0, Self::SHARE_RW).map(|f| (f, false)),
                    Err(e) => Err(e),
                },
                Err(e) => Err(e),
            };
            match r {
                Ok((f, write_attrs)) => return Self::from_tag(f, write_attrs, true),
                // held open by another program: a few more tries, then emptied all the same
                Err(e) if e.raw_os_error() == Some(32) && tries < 4 => std::thread::sleep(std::time::Duration::from_millis(1 << tries)),
                Err(e) if e.raw_os_error() == Some(32) => return Self::from_tag(open(0, Self::SHARE_ALL)?, false, false),
                Err(e) => return Err(e),
            }
            tries += 1;
        }
    }

    /// What the open entry is: its attributes and hard links, and whether it
    /// is a real folder.
    fn from_file(f: std::fs::File, write_attrs: bool) -> std::io::Result<Entry> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::*;
        let h = HANDLE(f.as_raw_handle());
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(h, &mut info) }.map_err(|e| std::io::Error::other(e.message()))?;
        let attrs = info.dwFileAttributes;
        // a reparse point that stands for another place (a link or junction) is not a folder to empty;
        // one that is not (cloud placeholders, dedup) is the folder itself
        let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
        let tag = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0)
            .then(|| unsafe { GetFileInformationByHandleEx(h, FileAttributeTagInfo, &mut tag as *mut _ as _, std::mem::size_of_val(&tag) as u32) }.ok().map(|_| tag.ReparseTag))
            .flatten();
        let id = Some(id_of(&info));
        Ok(Entry { f, folder: strata_core::rmtree::real_folder(attrs, tag), attrs, links: info.nNumberOfLinks, write_attrs, can_delete: true, id })
    }

    /// The same for a folder opened inside another: one call for attributes
    /// and reparse tag (a folder has no other hard links). A link, or an
    /// entry that is not a folder any more, comes back as not a folder.
    fn from_tag(f: std::fs::File, write_attrs: bool, can_delete: bool) -> std::io::Result<Entry> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::*;
        let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
        unsafe { GetFileInformationByHandleEx(HANDLE(f.as_raw_handle()), FileAttributeTagInfo, &mut tag as *mut _ as _, std::mem::size_of_val(&tag) as u32) }
            .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))?;
        let attrs = tag.FileAttributes;
        Ok(Entry { f, folder: strata_core::rmtree::real_folder(attrs, Some(tag.ReparseTag)), attrs, links: 1, write_attrs, can_delete, id: None })
    }

    /// Whether the open entry is still reached by the path `p`.
    fn still_at(&self, p: &str) -> bool {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED, VOLUME_NAME_DOS};
        let mut buf = vec![0u16; 1024];
        loop {
            let n = unsafe { GetFinalPathNameByHandleW(HANDLE(self.f.as_raw_handle()), &mut buf, GETFINAL(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0)) } as usize;
            if n == 0 {
                return false;
            }
            if n < buf.len() {
                let at = String::from_utf16_lossy(&buf[..n]);
                return same_path(p, &at) || long_names(p).iter().any(|l| same_path(l, &at));
            }
            buf.resize(n + 1, 0);
        }
    }

    /// Deletes the entry through its handle (a folder must be empty).
    fn delete(self) -> std::io::Result<()> {
        self.delete_ref()
    }

    /// Deletes the entry through its handle, which stays open until dropped.
    /// Read-only goes without touching attributes where Windows allows it;
    /// otherwise read-only is cleared on this entry alone and put back when
    /// deleting fails. A read-only file with other hard links is kept, as
    /// clearing it would change the file those links still show.
    fn delete_ref(&self) -> std::io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::*;
        let first = match dispose(&self.f) {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        let readonly = self.attrs & FILE_ATTRIBUTE_READONLY.0 != 0;
        if !readonly || !self.write_attrs || first.kind() != std::io::ErrorKind::PermissionDenied {
            return Err(first);
        }
        if self.links > 1 {
            return Err(std::io::Error::other("read-only, with other hard links that would lose it; kept"));
        }
        let h = HANDLE(self.f.as_raw_handle());
        let set = |class, info: *const std::ffi::c_void, size: usize| unsafe { SetFileInformationByHandle(h, class, info, size as u32) };
        // times 0: left as they are
        let attrs = |a: u32| FILE_BASIC_INFO { FileAttributes: if a == 0 { FILE_ATTRIBUTE_NORMAL.0 } else { a }, ..Default::default() };
        let cleared = attrs(self.attrs & !FILE_ATTRIBUTE_READONLY.0);
        set(FileBasicInfo, &cleared as *const _ as _, std::mem::size_of_val(&cleared)).map_err(|_| first)?;
        let del = FILE_DISPOSITION_INFO { DeleteFile: true };
        let r = set(FileDispositionInfo, &del as *const _ as _, std::mem::size_of_val(&del));
        if r.is_err() {
            let back = attrs(self.attrs);
            let _ = set(FileBasicInfo, &back as *const _ as _, std::mem::size_of_val(&back));
        }
        r.map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
    }
}

/// Volume serial and file index: which entry this is (a new one made at the
/// same path differs).
#[cfg(windows)]
fn id_of(info: &windows::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION) -> (u32, u64) {
    (info.dwVolumeSerialNumber, u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow))
}

/// Which entry the open `f` is.
#[cfg(windows)]
fn file_id(f: &std::fs::File) -> Option<(u32, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info) }.ok()?;
    Some(id_of(&info))
}

/// Permanent deletes through handles, for `rmtree::delete_trees`.
#[cfg(windows)]
struct WinTrees<'a> {
    paths: &'a [String],
    /// What each path led to when it began: only that entry still at the
    /// path afterwards was not deleted.
    ids: Vec<std::sync::OnceLock<Option<(u32, u64)>>>,
}

#[cfg(windows)]
impl<'a> WinTrees<'a> {
    fn new(paths: &'a [String]) -> Self {
        WinTrees { paths, ids: paths.iter().map(|_| std::sync::OnceLock::new()).collect() }
    }
}

#[cfg(windows)]
impl strata_core::rmtree::Fs for WinTrees<'_> {
    type Dir = Entry;
    /// Exactly as listed: no lossy round trip ("aux.js", "x.", lone surrogates).
    type Name = Vec<u16>;

    fn list(&self, dir: &Entry) -> std::io::Result<Vec<strata_core::rmtree::Item<Vec<u16>>>> {
        use std::os::windows::io::AsRawHandle;
        use std::ptr::addr_of;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::*;
        thread_local! {
            static BUF: std::cell::RefCell<Vec<u64>> = std::cell::RefCell::new(vec![0u64; 64 * 1024 / 8]);
        }
        let h = HANDLE(dir.f.as_raw_handle());
        let (dot, dots) = ([b'.' as u16], [b'.' as u16, b'.' as u16]);
        let torn = || std::io::Error::other("the folder listing was malformed");
        BUF.with_borrow_mut(|buf| {
            let size = buf.len() * 8;
            let mut out = Vec::new();
            let mut class = FileIdBothDirectoryRestartInfo;
            loop {
                if let Err(e) = unsafe { GetFileInformationByHandleEx(h, class, buf.as_mut_ptr() as _, size as u32) } {
                    let code = e.code().0 & 0xFFFF;
                    // ERROR_NO_MORE_FILES
                    return if code == 18 { Ok(out) } else { Err(std::io::Error::from_raw_os_error(code)) };
                }
                class = FileIdBothDirectoryInfo;
                let base = buf.as_ptr() as *const u8;
                let mut at = 0usize;
                loop {
                    // read unaligned and through raw pointers: some file system drivers misalign entries
                    let name_at = at + std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
                    if name_at > size {
                        return Err(torn());
                    }
                    let p = unsafe { base.add(at) } as *const FILE_ID_BOTH_DIR_INFO;
                    let (next, attrs, ea, len) = unsafe {
                        (
                            addr_of!((*p).NextEntryOffset).read_unaligned(),
                            addr_of!((*p).FileAttributes).read_unaligned(),
                            addr_of!((*p).EaSize).read_unaligned(),
                            addr_of!((*p).FileNameLength).read_unaligned() as usize / 2,
                        )
                    };
                    if name_at + len * 2 > size {
                        return Err(torn());
                    }
                    let mut name = vec![0u16; len];
                    unsafe { std::ptr::copy_nonoverlapping(base.add(name_at), name.as_mut_ptr() as *mut u8, len * 2) };
                    if name != dot && name != dots {
                        // for a reparse point EaSize holds its tag: a link, a junction or an unknown
                        // kind is never emptied but goes as itself; cloud placeholders are folders
                        out.push(strata_core::rmtree::Item { name, folder: strata_core::rmtree::real_folder(attrs, Some(ea)) });
                    }
                    if next == 0 {
                        break;
                    }
                    at += next as usize;
                }
            }
        })
    }

    fn open(&self, dir: &Entry, name: &Vec<u16>) -> std::io::Result<strata_core::rmtree::Open<Entry>> {
        use strata_core::rmtree::Open;
        match Entry::open_in(dir, name, true) {
            // looked at again once open: a folder swapped for a link since the listing goes as a link
            Ok(e) if e.folder => Ok(Open::Folder(e)),
            Ok(_) => Ok(Open::Entry),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Open::Gone),
            Err(e) => Err(e),
        }
    }

    fn delete(&self, dir: &Entry, name: &Vec<u16>) -> std::io::Result<()> {
        // one open, to delete only: nothing is read, so a scanner has nothing to look at
        let mut tries = 0;
        let f = loop {
            match open_rel(&dir.f, name, Entry::DELETE, Entry::SHARE_ALL, 0) {
                // opened elsewhere without delete sharing, maybe only for a moment
                Err(e) if e.raw_os_error() == Some(32) && tries < 4 => std::thread::sleep(std::time::Duration::from_millis(1 << tries)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                r => break r?,
            }
            tries += 1;
        };
        let first = match dispose(&f) {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        drop(f);
        if first.kind() != std::io::ErrorKind::PermissionDenied {
            return Err(first);
        }
        // read-only where Windows cannot ignore it (older Windows, FAT, wine): cleared on this entry alone
        match Entry::open_in(dir, name, false).and_then(Entry::delete) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => r,
        }
    }

    fn remove(&self, e: Entry) -> std::io::Result<()> {
        if !e.can_delete {
            // emptied, but another program holds it open
            return Err(std::io::Error::from_raw_os_error(32));
        }
        let mut tries = 0;
        loop {
            match e.delete_ref() {
                // a file just deleted that another program still holds (no POSIX deletes here)
                Err(x) if x.raw_os_error() == Some(145) && tries < 5 => std::thread::sleep(std::time::Duration::from_millis(1 << tries)),
                r => return r,
            }
            tries += 1;
        }
    }

    fn still_at(&self, i: usize, root: &Entry) -> bool {
        root.still_at(&self.paths[i])
    }

    fn remains(&self, i: usize) -> Option<std::io::Error> {
        use std::os::windows::fs::OpenOptionsExt;
        let p = exact_path(&self.paths[i]);
        // only what opens counts: an entry deleted without POSIX semantics that another
        // program still holds opens as access denied, and goes once that program lets go
        let f = std::fs::OpenOptions::new().access_mode(Entry::READ_ATTRS).share_mode(Entry::SHARE_ALL).custom_flags(0x0200_0000 | 0x0020_0000).open(&p).ok()?;
        // made anew since (an app that puts its cache folder back at once): the one deleted went
        if let (Some(Some(was)), Some(now)) = (self.ids[i].get(), file_id(&f)) {
            if *was != now {
                return None;
            }
        }
        drop(f);
        // a folder that kept something says so, as Windows would
        Some(match std::fs::read_dir(&p).map(|mut d| d.next().is_some()) {
            Ok(true) => std::io::Error::from_raw_os_error(145),
            _ => std::io::Error::other(STILL_THERE),
        })
    }

    fn show(&self, name: &Vec<u16>) -> String {
        String::from_utf16_lossy(name)
    }
}

/// Error of a path still there after Windows took its delete.
#[cfg(windows)]
const STILL_THERE: &str = "Windows accepted the delete, but it is still there";

#[cfg(windows)]
use windows::Win32::Storage::FileSystem::GETFINALPATHNAMEBYHANDLE_FLAGS as GETFINAL;

/// `p` with the names its 8.3 short names ("RUNNER~1") stand for, as final
/// paths have them; empty without any. Each name is only looked up: a link on
/// the way stays the link, so what it leads to still compares as elsewhere.
#[cfg(windows)]
fn long_names(p: &str) -> Vec<String> {
    use windows::Win32::Storage::FileSystem::GetLongPathNameW;
    if !p.contains('~') {
        return Vec::new();
    }
    // the path exactly as written; wine expands only the plain form
    let forms = [exact_path(p).to_string_lossy().into_owned(), p.to_string()];
    let long = |f: &String| {
        let f = windows::core::HSTRING::from(f.as_str());
        let mut buf = vec![0u16; 1024];
        loop {
            let n = unsafe { GetLongPathNameW(&f, Some(&mut buf)) } as usize;
            if n == 0 {
                return None;
            }
            if n < buf.len() {
                return Some(String::from_utf16_lossy(&buf[..n]));
            }
            buf.resize(n + 1, 0);
        }
    };
    forms.iter().filter_map(long).collect()
}

/// Whether two Windows paths name the same place: `\\?\` and `\\?\UNC\`
/// forms, slashes, a trailing backslash and letter case aside. The last name
/// may differ in trailing dots and spaces (wine reports "report." as
/// "report"): it is the entry opened itself, never followed, so that cannot
/// lead elsewhere.
fn same_path(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        let s = s.replace('/', "\\");
        let s = match (s.strip_prefix("\\\\?\\UNC\\"), s.strip_prefix("\\\\?\\")) {
            (Some(r), _) => format!("\\\\{r}"),
            (None, Some(r)) => r.to_string(),
            _ => s,
        };
        let s = s.trim_end_matches('\\').to_lowercase();
        match s.rsplit_once('\\') {
            Some((dir, name)) => (dir.to_string(), name.trim_end_matches(['.', ' ']).to_string()),
            None => (String::new(), s),
        }
    };
    norm(a) == norm(b)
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

/// Shows an error in a message box and waits until it is closed: the way to
/// tell something without a window or a console.
pub fn error_box(title: &str, text: &str) {
    #[cfg(windows)]
    unsafe {
        use windows::core::HSTRING;
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_SETFOREGROUND};
        MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(title), MB_ICONERROR | MB_SETFOREGROUND);
    }
    #[cfg(not(windows))]
    {
        eprintln!("{title}: {text}");
    }
}

/// When the PC was started, in Unix seconds.
pub fn up_since() -> Option<i64> {
    #[cfg(windows)]
    {
        let up = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        Some(now_secs() - (up / 1000) as i64)
    }
    #[cfg(not(windows))]
    {
        None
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
        use super::{rm_hello, rm_results, RmAnswer, RmLeft};
        let paths: Vec<(String, Option<i64>)> = ["/a", "/b", "/c", "/d"].iter().map(|p| (p.to_string(), None)).collect();
        let lines = vec![
            r#"{"path":"/a","freed":0}"#.to_string(),
            r#"{"path":"/b","freed":40960,"error":"Device or resource busy (os error 16)","kept":["","x/locked.bin"],"untouched":["mnt"],"more":false}"#.to_string(),
        ];
        assert!(rm_hello(r#"{"hello":"rm-stream","version":"1.0.0"}"#) && !rm_hello("unknown command"));
        // three handed over, then the helper went quiet: the third has no answer, the fourth was never sent
        let r = rm_results(true, &lines, &paths, 3, false, None);
        // hard links free nothing: 0 stays 0
        assert_eq!(r[0], ("/a".to_string(), RmAnswer::default()));
        // what a partial delete freed and kept comes along with its error
        let left = RmLeft { kept: vec!["".into(), "x/locked.bin".into()], untouched: vec!["mnt".into()], more: false };
        assert_eq!(r[1].1, RmAnswer { freed: 40960, error: Some("Device or resource busy (os error 16)".into()), left: Some(left) });
        assert_eq!(r[2].1.error.as_deref(), Some("no answer from WSL"));
        assert!(r[3].1.error.as_ref().is_some_and(|e| e.starts_with("not handed to WSL")));
        // stopped by the user: what was never handed over is left out (not done, no error)
        assert_eq!(rm_results(true, &lines, &paths, 3, true, None).len(), 3);
        // no hello (an old helper, or none started): every path fails, nothing counts as deleted
        let r = rm_results(false, &lines, &paths, 0, false, None);
        assert!(r.len() == 4 && r.iter().all(|x| x.1.error.as_ref().is_some_and(|e| e.contains("did not start"))));
        // with what the shell said about it, where it said something
        let r = rm_results(false, &[], &paths, 0, false, Some("sh: 1: exec: /tmp/.strata.x: Permission denied"));
        assert!(r.iter().all(|x| x.1.error.as_ref().is_some_and(|e| e.contains("did not start") && e.contains("/tmp/.strata.x: Permission denied"))));
        // stopped before the helper said hello: nothing was handed over, nothing failed
        assert!(rm_results(false, &[], &paths, 0, true, Some("x")).is_empty());
    }

    #[test]
    fn hashing_that_fails_is_told_from_files_that_cannot_be_read() {
        use super::{hash_answers, Call};
        let paths: Vec<String> = ["/a", "/b\tc", "/d"].iter().map(|p| p.to_string()).collect();
        let started = |code| {
            let mut c = Call { exit_code: code, ..Default::default() };
            c.said_hello(Some("1.0.0"));
            c
        };
        // every file answered for: one cannot be read, the call is fine
        let mut c = started(Some(0));
        let (r, e) = hash_answers("/a\t00ff\n/b\tc\t!Permission denied (os error 13)\n/d\t11\n", &paths, &mut c);
        assert_eq!((r, e), (vec![Some("00ff".to_string()), None, Some("11".to_string())], None));
        assert_eq!((c.paths_failed, c.path_errors, c.stdout.len()), (Some(1), vec!["Permission denied (os error 13)".to_string()], 0));
        // it broke off
        let mut c = started(Some(137));
        let (r, e) = hash_answers("/a\t00ff\n", &paths, &mut c);
        assert_eq!((r[0].is_some(), c.paths_failed, e.as_deref()), (true, Some(2), Some("helper exited with code 137")));
        let mut c = started(Some(0));
        assert_eq!(hash_answers("/a\t00ff\n", &paths, &mut c).1.as_deref(), Some("no answer for 2 of 3 files"));
        // it never ran: what the shell said, or wsl.exe on stdout
        let mut c = Call { exit_code: Some(1), stderr: vec!["/bin/sh: mktemp: not found".into()], ..Default::default() };
        assert_eq!(hash_answers("", &paths, &mut c).1.as_deref(), Some("the Strata helper did not start inside WSL (/bin/sh: mktemp: not found)"));
        let mut c = Call { exit_code: Some(-1), ..Default::default() };
        let (r, e) = hash_answers("There is no distribution with the supplied name.\r\nError code: Wsl/WSL_E_DISTRO_NOT_FOUND\r\n", &paths, &mut c);
        assert!(r.iter().all(|h| h.is_none()) && e.is_some_and(|e| e.contains("WSL_E_DISTRO_NOT_FOUND")));
        assert_eq!(c.stdout.len(), 2);
    }

    #[test]
    fn an_image_that_is_a_distros_disk_is_found_by_its_path() {
        use super::{distro_of, scan_image, Progress, WslDistro};
        let d = |name: &str, vhdx: &str, running: bool| WslDistro { name: name.into(), vhdx: vhdx.into(), version: 2, running, ..Default::default() };
        let distros = [
            d("Ubuntu", "C:\\Users\\sam\\AppData\\Local\\Packages\\Ubuntu\\LocalState\\ext4.vhdx", true),
            d("legacy", "", false),
            d("Debian", "D:\\wsl\\debian\\ext4.vhdx", false),
        ];
        // as Explorer hands it over, in other case, with the long-path prefix
        assert_eq!(distro_of("c:\\users\\SAM\\appdata\\local\\packages\\ubuntu\\localstate\\EXT4.VHDX", &distros).map(|d| d.name.as_str()), Some("Ubuntu"));
        assert_eq!(distro_of("\\\\?\\D:\\wsl\\debian\\ext4.vhdx", &distros).map(|d| d.name.as_str()), Some("Debian"));
        // another disk of that name, and a WSL 1 distro (it has no disk) matches nothing
        assert!(distro_of("D:\\wsl\\other\\ext4.vhdx", &distros).is_none());
        assert!(distro_of("", &distros).is_none());
        // an image that is not there says so, in a sentence
        let e = scan_image("C:\\nowhere\\gone.vhdx", &distros, &Progress::default()).err().unwrap();
        assert!(e.contains("gone.vhdx") && e.contains("is missing"), "{e}");
    }

    #[test]
    fn final_paths_compare_by_place() {
        use super::same_path;
        assert!(same_path("C:\\Users\\Sam\\AppData\\Local\\Temp", "\\\\?\\C:\\Users\\sam\\AppData\\Local\\Temp\\"));
        assert!(same_path("\\\\server\\share\\x", "\\\\?\\UNC\\server\\share\\x"));
        assert!(same_path("C:/data/report.", "\\\\?\\C:\\data\\report."));
        // only the last name may lose a trailing dot (wine), never a folder on the way
        assert!(same_path("C:\\data\\report.", "\\\\?\\C:\\data\\report"));
        assert!(!same_path("C:\\data.\\report", "\\\\?\\C:\\data\\report"));
        // a junction on the way: the open entry is elsewhere
        assert!(!same_path("C:\\Users\\sam\\AppData\\Local\\SomeCache\\Program Files", "\\\\?\\C:\\Program Files"));
        assert!(!same_path("C:\\a\\b", "\\\\?\\D:\\a\\b"));
    }

    #[test]
    fn recycling_refuses_names_the_shell_would_trim() {
        assert!(!super::shell_unsafe("C:\\Users\\me\\AppData\\Local\\Temp\\a.log"));
        assert!(super::shell_unsafe("C:\\data\\report."));
        assert!(super::shell_unsafe("C:\\data\\old \\a.log"));
        assert!(super::shell_unsafe("C:\\data.\\a.log"));
        assert!(!super::shell_unsafe("\\\\?\\C:\\data\\.cache\\a.log"));
    }

    /// A path that went is looked at once more: the same entry still there
    /// is an error; one on its way out (held by another program), or a new
    /// one made at the path since, is not.
    #[cfg(windows)]
    #[test]
    fn what_remains_after_a_delete_is_told() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use strata_core::rmtree::Fs;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{FileDispositionInfo, SetFileInformationByHandle, FILE_DISPOSITION_INFO};
        let base = std::env::temp_dir().join(format!("strata-remains-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let full = base.join("full");
        std::fs::create_dir_all(full.join("a")).unwrap();
        std::fs::create_dir_all(base.join("empty")).unwrap();
        std::fs::write(base.join("f.txt"), b"x").unwrap();
        std::fs::write(base.join("held.txt"), b"x").unwrap();
        std::fs::create_dir_all(base.join("anew")).unwrap();
        let paths: Vec<String> = ["full", "empty", "f.txt", "held.txt", "missing", "anew"].iter().map(|n| base.join(n).to_string_lossy().into_owned()).collect();
        let fs = super::WinTrees::new(&paths);
        let id = |p: &str| std::fs::OpenOptions::new().access_mode(0x80).custom_flags(0x0200_0000).open(p).ok().and_then(|f| super::file_id(&f));
        for (i, p) in paths.iter().enumerate() {
            fs.ids[i].set(id(p)).unwrap();
        }
        assert!(fs.ids[0].get().unwrap().is_some());
        // an app made its folder again at once: a new entry, so the one deleted went
        std::fs::rename(&paths[5], base.join("old")).unwrap();
        std::fs::create_dir(&paths[5]).unwrap();
        assert_ne!(id(&paths[5]), *fs.ids[5].get().unwrap());
        // deleted the old way (no POSIX semantics) while another handle is open: on its way out
        let held = std::fs::OpenOptions::new().read(true).share_mode(0x7).open(&paths[3]).unwrap();
        let d = std::fs::OpenOptions::new().access_mode(0x0001_0000).share_mode(0x7).open(&paths[3]).unwrap();
        let del = FILE_DISPOSITION_INFO { DeleteFile: true };
        unsafe { SetFileInformationByHandle(HANDLE(d.as_raw_handle()), FileDispositionInfo, &del as *const _ as _, std::mem::size_of_val(&del) as u32) }.unwrap();
        drop(d);
        let told: Vec<Option<String>> = (0..paths.len()).map(|i| fs.remains(i).map(|e| e.to_string())).collect();
        // Windows opens it no more (delete pending), so it is not told; wine still opens it
        let pending_opens = std::fs::OpenOptions::new().access_mode(0).share_mode(0x7).open(&paths[3]).is_ok();
        drop(held);
        assert!(told[0].as_ref().is_some_and(|e| e.ends_with("(os error 145)")), "{told:?}");
        assert_eq!(told[1..3], [Some(super::STILL_THERE.into()), Some(super::STILL_THERE.into())]);
        assert_eq!((told[3].is_some(), &told[4], &told[5]), (pending_opens, &None, &None));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn a_window_tells_when_it_ended_and_how() {
        use super::{powershell_window, win, Child};
        use std::time::Instant;
        let c = Child { h: win::shell_exec_process("open", "cmd.exe", "/c exit 7").unwrap() };
        let t0 = Instant::now();
        while c.exited() == Some(None) && t0.elapsed().as_secs() < 20 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(c.exited(), Some(Some(7)));
        assert_eq!(Child::unseen().exited(), None);
        // longer than a command line may be: said, not cut off
        assert!(powershell_window(&"x".repeat(20_000), false).is_err_and(|e| e.contains("too many")));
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
        // how it went, for the diagnostics
        use strata_core::helperlog::Status;
        let answer = |status, out: &str| super::Answer { status, output: out.lines().map(String::from).collect(), ..super::Answer::not_installed() };
        let (df, a) = super::docker_answer(answer(Status::Ok, s));
        assert!(df.is_some() && a.status == Status::Ok && a.output.is_empty() && a.error.is_none());
        let (df, a) = super::docker_answer(answer(Status::Ok, "hello"));
        assert!(df.is_none() && a.status == Status::Failed && a.error.is_some() && a.output == ["hello"]);
        let (df, a) = super::docker_answer(answer(Status::TimedOut, s));
        assert!(df.is_none() && a.status == Status::TimedOut);
    }
}
