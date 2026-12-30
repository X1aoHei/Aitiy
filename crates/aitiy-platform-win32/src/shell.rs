use std::path::{Path, PathBuf};

use windows::core::HSTRING;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, ShellExecuteW,
    FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub fn shell_open(target: &str) {
    let op = HSTRING::from("open");
    let file = HSTRING::from(target);
    unsafe {
        ShellExecuteW(None, &op, &file, None, None, SW_SHOWNORMAL);
    }
}

/// Opens the native Windows folder picker (`IFileOpenDialog` + `FOS_PICKFOLDERS`).
/// Returns `Some(PathBuf)` when the user confirms a folder, or `None` on cancel/failure.
pub fn pick_folder_dialog(
    owner: HWND,
    title: &str,
    initial_dir: Option<&Path>,
) -> Option<PathBuf> {
    unsafe {
        let com_hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let need_uninit = com_hr.is_ok();
        let result = (|| -> Option<PathBuf> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let opts = dialog.GetOptions().ok()?;
            let _ = dialog.SetOptions(
                opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST,
            );
            let _ = dialog.SetTitle(&HSTRING::from(title));
            if let Some(dir) = initial_dir.filter(|p| p.is_dir()) {
                let wide = HSTRING::from(dir.as_os_str());
                if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&wide, None) {
                    let _ = dialog.SetFolder(&item);
                }
            }
            dialog.Show(Some(owner)).ok()?;
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let text = pwstr.to_string().ok();
            CoTaskMemFree(Some(pwstr.0 as *const std::ffi::c_void));
            text.filter(|s| !s.is_empty()).map(PathBuf::from)
        })();
        if need_uninit {
            CoUninitialize();
        }
        result
    }
}
