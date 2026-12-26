use windows::core::HSTRING;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ,
};

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "Aitiy-RS";

/// Returns `true` if `HKCU\...\Run\Aitiy-RS` is currently registered.
pub fn is_autostart_enabled() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(RUN_SUBKEY),
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        )
        .ok()
        .is_err()
        {
            return false;
        }
        let mut size = 0u32;
        let exists = RegQueryValueExW(
            hkey,
            &HSTRING::from(VALUE_NAME),
            None,
            None,
            None,
            Some(&mut size),
        )
        .ok()
        .is_ok()
            && size > 2;
        let _ = RegCloseKey(hkey);
        exists
    }
}

/// Enables or disables launching the current executable silently (`--minimized`) on Windows logon.
/// Uses `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (zero admin rights required).
pub fn set_autostart_enabled(enabled: bool) -> Result<(), String> {
    unsafe {
        let mut hkey = HKEY::default();
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(RUN_SUBKEY),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
        .ok()
        .map_err(|e| format!("打开注册表 Run 项失败: {e}"))?;

        let result = if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("获取当前程序路径失败: {e}"))?;
            let cmd = format!("\"{}\" --minimized", exe.display());
            let mut wide: Vec<u16> = cmd.encode_utf16().collect();
            wide.push(0);
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            RegSetValueExW(hkey, &HSTRING::from(VALUE_NAME), Some(0), REG_SZ, Some(bytes))
                .ok()
                .map_err(|e| format!("写入自启动项失败: {e}"))
        } else {
            // Deleting a missing value is treated as success.
            let _ = RegDeleteValueW(hkey, &HSTRING::from(VALUE_NAME));
            Ok(())
        };

        let _ = RegCloseKey(hkey);
        result
    }
}
