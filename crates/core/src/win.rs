//! Windows volume access: raw reads for the MFT scanner, volume info,
//! elevation and privileges.

use crate::ntfs::VolumeReader;
use crate::sizecheck::Space;
use std::io;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_IO_PENDING, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, GetTokenInformation, LookupPrivilegeValueW, TokenElevation, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_ELEVATION,
    TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW, ReadFile, DISK_SPACE_INFORMATION, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceSeekPenaltyProperty, DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::IO::{DeviceIoControl, GetOverlappedResult, OVERLAPPED};

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub struct WinVolume {
    h: HANDLE,
    rotational: bool,
}
unsafe impl Send for WinVolume {}
unsafe impl Sync for WinVolume {}

impl WinVolume {
    /// Opens `\\.\X:` for raw, unbuffered, overlapped reads (requires admin).
    pub fn open(letter: char) -> io::Result<Self> {
        let path = wide(&format!("\\\\.\\{}:", letter.to_ascii_uppercase()));
        let h = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_NO_BUFFERING | FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let rotational = seek_penalty(h).unwrap_or(false);
        Ok(WinVolume { h, rotational })
    }
}

fn seek_penalty(h: HANDLE) -> Option<bool> {
    let q = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceSeekPenaltyProperty, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
    let mut d = DEVICE_SEEK_PENALTY_DESCRIPTOR { Version: 0, Size: 0, IncursSeekPenalty: false };
    let mut ret = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &q as *const _ as *const _,
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            &mut d as *mut _ as *mut _,
            std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            &mut ret,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        None
    } else {
        Some(d.IncursSeekPenalty)
    }
}

thread_local! {
    static EVENT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn thread_event() -> HANDLE {
    EVENT.with(|e| {
        let mut v = e.get();
        if v == 0 {
            v = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) } as usize;
            e.set(v);
        }
        v as HANDLE
    })
}

impl VolumeReader for WinVolume {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut done = 0usize;
        while done < buf.len() {
            let chunk = (buf.len() - done).min(64 << 20);
            let pos = offset + done as u64;
            let mut ov: OVERLAPPED = Default::default();
            ov.Anonymous.Anonymous.Offset = pos as u32;
            ov.Anonymous.Anonymous.OffsetHigh = (pos >> 32) as u32;
            ov.hEvent = thread_event();
            let mut n = 0u32;
            let ok = unsafe { ReadFile(self.h, buf[done..].as_mut_ptr(), chunk as u32, &mut n, &mut ov) };
            if ok == 0 {
                let e = unsafe { GetLastError() };
                if e != ERROR_IO_PENDING {
                    return Err(io::Error::from_raw_os_error(e as i32));
                }
                if unsafe { GetOverlappedResult(self.h, &ov, &mut n, 1) } == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            if n == 0 {
                buf[done..].fill(0);
                break;
            }
            done += n as usize;
        }
        Ok(())
    }

    fn rotational(&self) -> bool {
        self.rotational
    }
}

impl Drop for WinVolume {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.h) };
    }
}

#[derive(Clone, Debug, Default)]
pub struct VolumeInfo {
    pub letter: char,
    pub root: String,
    pub label: String,
    pub fs: String,
    pub serial: u32,
    pub total: u64,
    pub free: u64,
    pub drive_type: u32,
}

pub const DRIVE_REMOVABLE: u32 = 2;
pub const DRIVE_FIXED: u32 = 3;
pub const DRIVE_REMOTE: u32 = 4;
pub const DRIVE_CDROM: u32 = 5;

pub fn volume_info(root: &str) -> Option<VolumeInfo> {
    let w = wide(root);
    let mut label = [0u16; 261];
    let mut fs = [0u16; 261];
    let mut serial = 0u32;
    let ok = unsafe {
        GetVolumeInformationW(w.as_ptr(), label.as_mut_ptr(), label.len() as u32, &mut serial, std::ptr::null_mut(), std::ptr::null_mut(), fs.as_mut_ptr(), fs.len() as u32)
    };
    let dt = unsafe { GetDriveTypeW(w.as_ptr()) };
    let mut free_caller = 0u64;
    let mut total = 0u64;
    let mut free = 0u64;
    unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut free_caller, &mut total, &mut free) };
    let s = |b: &[u16]| String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]);
    Some(VolumeInfo {
        letter: root.chars().next().unwrap_or('?'),
        root: root.to_string(),
        label: if ok != 0 { s(&label) } else { String::new() },
        fs: if ok != 0 { s(&fs) } else { String::new() },
        serial,
        total,
        free,
        drive_type: dt,
    })
}

/// Size and free space of the volume at `root` ("C:\\") now. None when it cannot be read.
pub fn disk_space(root: &str) -> Option<Space> {
    let (mut total, mut free) = (0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(wide(root).as_ptr(), std::ptr::null_mut(), &mut total, &mut free) };
    if ok == 0 || total == 0 {
        return None;
    }
    // that total ends at the user's disk quota, the free space does not
    let whole = space_info(root).map_or(0, |(d, unit)| d.ActualTotalAllocationUnits.saturating_mul(unit));
    Some(Space { total: total.max(whole), free })
}

/// Bytes of the volume at `root` the file system holds back, reserved storage
/// of Windows among them: neither free nor in a file. None when it cannot be
/// read (older versions of Windows).
pub fn reserved_bytes(root: &str) -> Option<u64> {
    space_info(root).map(|(d, unit)| d.TotalReservedAllocationUnits.saturating_mul(unit))
}

/// The space figures of the volume at `root` and the bytes of the unit they count in.
fn space_info(root: &str) -> Option<(DISK_SPACE_INFORMATION, u64)> {
    type Query = unsafe extern "system" fn(*const u16, *mut DISK_SPACE_INFORMATION) -> i32;
    // looked up, not linked: Strata would not start where Windows does not have it
    let f = unsafe { GetProcAddress(GetModuleHandleW(wide("kernel32.dll").as_ptr()), c"GetDiskSpaceInformationW".as_ptr().cast()) }?;
    let query: Query = unsafe { std::mem::transmute(f) };
    let mut d = DISK_SPACE_INFORMATION::default();
    let ok = unsafe { query(wide(root).as_ptr(), &mut d) } >= 0;
    let unit = d.SectorsPerAllocationUnit as u64 * d.BytesPerSector as u64;
    (ok && unit > 0).then_some((d, unit))
}

/// Local volumes. Network, optical and unknown drives are skipped: querying
/// them can block for seconds (sleeping NAS, empty DVD drive), and they
/// cannot be scanned through the MFT anyway.
pub fn list_volumes() -> Vec<VolumeInfo> {
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26 {
        if mask & (1 << i) != 0 {
            let letter = (b'A' + i as u8) as char;
            let root = format!("{letter}:\\");
            let dt = unsafe { GetDriveTypeW(wide(&root).as_ptr()) };
            if !matches!(dt, DRIVE_FIXED | DRIVE_REMOVABLE) {
                continue;
            }
            if let Some(v) = volume_info(&root) {
                out.push(v);
            }
        }
    }
    out
}

pub fn is_elevated() -> bool {
    unsafe {
        let mut tok: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
            return false;
        }
        let mut el = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret = 0u32;
        let ok = GetTokenInformation(tok, TokenElevation, &mut el as *mut _ as *mut _, std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut ret);
        CloseHandle(tok);
        ok != 0 && el.TokenIsElevated != 0
    }
}

/// Enables a privilege such as `SeBackupPrivilege` for the current process.
pub fn enable_privilege(name: &str) -> bool {
    unsafe {
        let mut tok: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut tok) == 0 {
            return false;
        }
        let w = wide(name);
        let mut tp = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: std::mem::zeroed(), Attributes: SE_PRIVILEGE_ENABLED }] };
        let ok = LookupPrivilegeValueW(std::ptr::null(), w.as_ptr(), &mut tp.Privileges[0].Luid) != 0
            && AdjustTokenPrivileges(tok, 0, &tp, 0, std::ptr::null_mut(), std::ptr::null_mut()) != 0
            && GetLastError() == 0;
        CloseHandle(tok);
        ok
    }
}
