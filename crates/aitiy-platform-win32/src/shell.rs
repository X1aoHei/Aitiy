use windows::core::HSTRING;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub fn shell_open(target: &str) {
    let op = HSTRING::from("open");
    let file = HSTRING::from(target);
    unsafe {
        ShellExecuteW(None, &op, &file, None, None, SW_SHOWNORMAL);
    }
}
