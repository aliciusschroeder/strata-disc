//! Native folder picker (IFileOpenDialog).

/// Shows the picker; call from a worker thread so the window keeps painting.
pub fn pick_folder(owner: Option<isize>) -> Option<String> {
    std::thread::spawn(move || unsafe {
        use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED};
        use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut out = None;
        if let Ok(d) = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_ALL) {
            if let Ok(o) = d.GetOptions() {
                let _ = d.SetOptions(o | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM);
            }
            let _ = d.SetTitle(&windows::core::HSTRING::from("Choose a folder to scan"));
            let owner = owner.map(|h| windows::Win32::Foundation::HWND(h as *mut _));
            if d.Show(owner).is_ok() {
                if let Ok(item) = d.GetResult() {
                    if let Ok(p) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                        out = p.to_string().ok();
                        CoTaskMemFree(Some(p.0 as *const _));
                    }
                }
            }
        }
        CoUninitialize();
        out
    })
    .join()
    .ok()
    .flatten()
}
