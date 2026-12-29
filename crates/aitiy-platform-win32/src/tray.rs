use aitiy_platform::PlatformError;
use tracing::info;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, GetSystemMetrics,
    LoadIconW, LoadImageW, PostMessageW, SetForegroundWindow, TrackPopupMenu, HICON,
    IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING,
    SM_CXSMICON, SM_CYSMICON, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TPM_TOPALIGN, WM_APP, WM_NULL,
};

pub const WM_AITIY_TRAY: u32 = WM_APP + 101;

const CMD_OPEN_SETTINGS: usize = 1001;
const CMD_OPEN_HISTORY: usize = 1005;
const CMD_OPEN_CLIPBOARD: usize = 1006;
const CMD_TOGGLE_RACK: usize = 1007;
const CMD_TOGGLE_MONITOR: usize = 1008;
const CMD_OPEN_REPO: usize = 1009;
const CMD_TOGGLE_RULER: usize = 1010;
const CMD_SCREENSHOT: usize = 1004;
const CMD_TOGGLE_PAUSE: usize = 1002;
const CMD_EXIT: usize = 1003;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    OpenSettings,
    OpenHistory,
    OpenClipboard,
    ToggleRack,
    ToggleMonitor,
    ToggleRuler,
    OpenRepo,
    Screenshot,
    TogglePause,
    Exit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorMenuCommand {
    ToggleLayout,
    ToggleClickThrough,
    ToggleExcludeCapture,
    OpenDashboard,
    Hide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RulerZeroMenuMode {
    Start,
    Center,
    End,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RulerMenuCommand {
    ToggleOrientation,
    ToggleUnit,
    ToggleZeroLeadPadding,
    SetZeroStart,
    SetZeroCenter,
    SetZeroEnd,
    SetZeroHere,
    ResetLength,
    OpenSettings,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RackMenuCommand {
    Copy,
    Pin,
    EditCaption,
    SaveAs,
    OpenLocation,
    RemoveItem,
    RemoveLeft,
    RemoveRight,
    KeepOnly,
    RemoveAll,
    SetTheme(u8),
    SetSize(u8),
    RetractRack,
}

pub struct Win32TrayIcon {
    hwnd: HWND,
    id: u32,
    hicon: HICON,
    owns_icon: bool,
    added: bool,
}

fn load_app_tray_icon() -> (HICON, bool) {
    unsafe {
        let cx = GetSystemMetrics(SM_CXSMICON).max(16);
        let cy = GetSystemMetrics(SM_CYSMICON).max(16);
        if let Ok(hmod) = GetModuleHandleW(None) {
            if let Ok(handle) = LoadImageW(
                Some(hmod.into()),
                PCWSTR(1 as *const u16),
                IMAGE_ICON,
                cx,
                cy,
                LR_DEFAULTCOLOR,
            ) {
                if !handle.0.is_null() {
                    return (HICON(handle.0), true);
                }
            }
        }
        (LoadIconW(None, IDI_APPLICATION).unwrap_or_default(), false)
    }
}

impl Win32TrayIcon {
    pub fn new(hwnd: HWND, tooltip: &str) -> Result<Self, PlatformError> {
        let (hicon, owns_icon) = load_app_tray_icon();
        let mut tray = Self {
            hwnd,
            id: 1,
            hicon,
            owns_icon,
            added: false,
        };
        tray.add(tooltip)?;
        Ok(tray)
    }

    fn build_data(&self, tooltip: &str) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: self.id,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_AITIY_TRAY,
            hIcon: self.hicon,
            ..Default::default()
        };
        let wide: Vec<u16> = tooltip.encode_utf16().take(127).collect();
        for (dst, &src) in nid.szTip.iter_mut().zip(wide.iter()) {
            *dst = src;
        }
        nid
    }

    fn add(&mut self, tooltip: &str) -> Result<(), PlatformError> {
        let nid = self.build_data(tooltip);
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        if !ok {
            return Err(PlatformError::Os("Shell_NotifyIconW(NIM_ADD) failed".into()));
        }
        self.added = true;
        info!("System tray icon installed with native app icon");
        Ok(())
    }

    pub fn update_tooltip(&self, tooltip: &str) {
        if !self.added {
            return;
        }
        let nid = self.build_data(tooltip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn show_context_menu(&self, paused: bool) -> Option<TrayCommand> {
        show_tray_context_menu(self.hwnd, paused)
    }
}

/// Standalone tray popup menu helper (holds no Rust borrows across the modal `TrackPopupMenu` loop).
/// Follows Microsoft KB135788 (`SetForegroundWindow` before + `PostMessageW(WM_NULL)` after).
pub fn show_tray_context_menu(hwnd: HWND, paused: bool) -> Option<TrayCommand> {
    unsafe {
        let Ok(hmenu) = CreatePopupMenu() else {
            return None;
        };
        let s_open = HSTRING::from("打开 Aitiy-RS 控制中心");
        let s_rack = HSTRING::from("展开 / 收起悬浮晾衣架 (Ctrl+Alt+R)");
        let s_mon = HSTRING::from("显示 / 隐藏硬件监控悬浮窗 (Ctrl+Alt+M)");
        let s_ruler = HSTRING::from("打开 / 关闭屏幕标尺 (Ctrl+Alt+L)");
        let s_hist = HSTRING::from("截图 / 贴图历史记录");
        let s_clip = HSTRING::from("剪贴板历史 (Ctrl+Alt+V)");
        let s_shot = HSTRING::from("屏幕截图 (Ctrl+Alt+A)");
        let s_pause = HSTRING::from(if paused {
            "恢复鼠标手势"
        } else {
            "暂停鼠标手势"
        });
        let s_repo = HSTRING::from("查看源码 (GitHub)");
        let s_exit = HSTRING::from("退出 Aitiy-RS");

        let _ = AppendMenuW(hmenu, MF_STRING, CMD_OPEN_SETTINGS, &s_open);
        let _ = AppendMenuW(hmenu, MF_STRING, CMD_TOGGLE_RACK, &s_rack);
        let _ = AppendMenuW(hmenu, MF_STRING, CMD_TOGGLE_MONITOR, &s_mon);
        let _ = AppendMenuW(hmenu, MF_STRING, CMD_TOGGLE_RULER, &s_ruler);
        let _ = AppendMenuW(hmenu, MF_STRING, CMD_OPEN_HISTORY, &s_hist);
        let _ = AppendMenuW(hmenu, MF_STRING, CMD_OPEN_CLIPBOARD, &s_clip);
        let _ = AppendMenuW(hmenu, MF_STRING, CMD_SCREENSHOT, &s_shot);
        let _ = AppendMenuW(hmenu, MF_STRING, CMD_TOGGLE_PAUSE, &s_pause);
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(hmenu, MF_STRING, CMD_OPEN_REPO, &s_repo);
        let _ = AppendMenuW(hmenu, MF_STRING, CMD_EXIT, &s_exit);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);

        let cmd = TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(hmenu);

        match cmd.0 as usize {
            CMD_OPEN_SETTINGS => Some(TrayCommand::OpenSettings),
            CMD_TOGGLE_RACK => Some(TrayCommand::ToggleRack),
            CMD_TOGGLE_MONITOR => Some(TrayCommand::ToggleMonitor),
            CMD_TOGGLE_RULER => Some(TrayCommand::ToggleRuler),
            CMD_OPEN_HISTORY => Some(TrayCommand::OpenHistory),
            CMD_OPEN_CLIPBOARD => Some(TrayCommand::OpenClipboard),
            CMD_SCREENSHOT => Some(TrayCommand::Screenshot),
            CMD_TOGGLE_PAUSE => Some(TrayCommand::TogglePause),
            CMD_OPEN_REPO => Some(TrayCommand::OpenRepo),
            CMD_EXIT => Some(TrayCommand::Exit),
            _ => None,
        }
    }
}

/// Native right-click context menu for the floating Hardware Monitor widget.
pub fn show_monitor_context_menu(
    hwnd: HWND,
    compact_mode: bool,
    click_through: bool,
    exclude_from_capture: bool,
) -> Option<MonitorMenuCommand> {
    const MON_LAYOUT: usize = 3001;
    const MON_PASS: usize = 3002;
    const MON_EXCAP: usize = 3003;
    const MON_DASH: usize = 3004;
    const MON_HIDE: usize = 3005;

    unsafe {
        let Ok(hmenu) = CreatePopupMenu() else {
            return None;
        };
        let s_layout = HSTRING::from(if compact_mode {
            "切换为精致仪表卡视图"
        } else {
            "切换为紧凑悬浮条视图"
        });
        let _ = AppendMenuW(hmenu, MF_STRING, MON_LAYOUT, &s_layout);
        let _ = AppendMenuW(
            hmenu,
            if click_through {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            },
            MON_PASS,
            &HSTRING::from("鼠标穿透（在控制中心可关闭）"),
        );
        let _ = AppendMenuW(
            hmenu,
            if exclude_from_capture {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            },
            MON_EXCAP,
            &HSTRING::from("截图时自动隐藏监控窗"),
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(hmenu, MF_STRING, MON_DASH, &HSTRING::from("打开硬件监控趋势图"));
        let _ = AppendMenuW(hmenu, MF_STRING, MON_HIDE, &HSTRING::from("隐藏悬浮监控窗"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);

        let cmd = TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(hmenu);

        match cmd.0 as usize {
            MON_LAYOUT => Some(MonitorMenuCommand::ToggleLayout),
            MON_PASS => Some(MonitorMenuCommand::ToggleClickThrough),
            MON_EXCAP => Some(MonitorMenuCommand::ToggleExcludeCapture),
            MON_DASH => Some(MonitorMenuCommand::OpenDashboard),
            MON_HIDE => Some(MonitorMenuCommand::Hide),
            _ => None,
        }
    }
}

/// Native SnowAir-style right-click context menu for cards hanging on the Clothesline Rack.
pub fn show_rack_context_menu(
    hwnd: HWND,
    is_image: bool,
    has_file: bool,
    current_theme: u8,
    current_size: u8,
) -> Option<RackMenuCommand> {
    const RACK_COPY: usize = 2001;
    const RACK_PIN: usize = 2002;
    const RACK_CAPTION: usize = 2003;
    const RACK_SAVE: usize = 2004;
    const RACK_REVEAL: usize = 2005;
    const RACK_REMOVE: usize = 2006;
    const RACK_REMOVE_LEFT: usize = 2010;
    const RACK_REMOVE_RIGHT: usize = 2011;
    const RACK_KEEP_ONLY: usize = 2012;
    const RACK_REMOVE_ALL: usize = 2013;
    const RACK_THEME_0: usize = 2020;
    const RACK_THEME_1: usize = 2021;
    const RACK_THEME_2: usize = 2022;
    const RACK_THEME_3: usize = 2023;
    const RACK_SIZE_0: usize = 2030;
    const RACK_SIZE_1: usize = 2031;
    const RACK_SIZE_2: usize = 2032;
    const RACK_RETRACT: usize = 2040;

    unsafe {
        let Ok(hmenu) = CreatePopupMenu() else {
            return None;
        };

        let s_copy = HSTRING::from("复制");
        let _ = AppendMenuW(hmenu, MF_STRING, RACK_COPY, &s_copy);
        if is_image {
            let s_pin = HSTRING::from("置顶贴图");
            let _ = AppendMenuW(hmenu, MF_STRING, RACK_PIN, &s_pin);
        }
        let s_cap = HSTRING::from(if is_image {
            "给这张截图写一句用途…"
        } else {
            "编辑文字 / 备注…"
        });
        let _ = AppendMenuW(hmenu, MF_STRING, RACK_CAPTION, &s_cap);

        if is_image {
            let s_save = HSTRING::from("另存为 PNG…");
            let _ = AppendMenuW(hmenu, MF_STRING, RACK_SAVE, &s_save);
        }
        if has_file {
            let s_reveal = HSTRING::from("在文件夹中显示");
            let _ = AppendMenuW(hmenu, MF_STRING, RACK_REVEAL, &s_reveal);
        }

        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);

        let s_remove = HSTRING::from("取下内容");
        let _ = AppendMenuW(hmenu, MF_STRING, RACK_REMOVE, &s_remove);

        if let Ok(sub_batch) = CreatePopupMenu() {
            let _ = AppendMenuW(sub_batch, MF_STRING, RACK_REMOVE_LEFT, &HSTRING::from("取下左侧全部"));
            let _ = AppendMenuW(sub_batch, MF_STRING, RACK_REMOVE_RIGHT, &HSTRING::from("取下右侧全部"));
            let _ = AppendMenuW(sub_batch, MF_STRING, RACK_KEEP_ONLY, &HSTRING::from("仅保留当前卡片"));
            let _ = AppendMenuW(sub_batch, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(sub_batch, MF_STRING, RACK_REMOVE_ALL, &HSTRING::from("全部取下"));
            let _ = AppendMenuW(
                hmenu,
                MF_POPUP,
                sub_batch.0 as usize,
                &HSTRING::from("批量取下"),
            );
        }

        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);

        if let Ok(sub_theme) = CreatePopupMenu() {
            for (idx, name, id) in [
                (0u8, "银灰 (金属网格)", RACK_THEME_0),
                (1u8, "奶白 (温润奶油)", RACK_THEME_1),
                (2u8, "木棉 (暖木藤编)", RACK_THEME_2),
                (3u8, "深沉 (暗夜磨砂)", RACK_THEME_3),
            ] {
                let flags = if current_theme == idx {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(sub_theme, flags, id, &HSTRING::from(name));
            }
            let _ = AppendMenuW(
                hmenu,
                MF_POPUP,
                sub_theme.0 as usize,
                &HSTRING::from("主题"),
            );
        }

        if let Ok(sub_size) = CreatePopupMenu() {
            for (idx, name, id) in [
                (0u8, "小 (80%)", RACK_SIZE_0),
                (1u8, "中 (100%)", RACK_SIZE_1),
                (2u8, "大 (118%)", RACK_SIZE_2),
            ] {
                let flags = if current_size == idx {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(sub_size, flags, id, &HSTRING::from(name));
            }
            let _ = AppendMenuW(
                hmenu,
                MF_POPUP,
                sub_size.0 as usize,
                &HSTRING::from("尺寸"),
            );
        }

        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(hmenu, MF_STRING, RACK_RETRACT, &HSTRING::from("收起晾衣架"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);

        let cmd = TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(hmenu);

        match cmd.0 as usize {
            RACK_COPY => Some(RackMenuCommand::Copy),
            RACK_PIN => Some(RackMenuCommand::Pin),
            RACK_CAPTION => Some(RackMenuCommand::EditCaption),
            RACK_SAVE => Some(RackMenuCommand::SaveAs),
            RACK_REVEAL => Some(RackMenuCommand::OpenLocation),
            RACK_REMOVE => Some(RackMenuCommand::RemoveItem),
            RACK_REMOVE_LEFT => Some(RackMenuCommand::RemoveLeft),
            RACK_REMOVE_RIGHT => Some(RackMenuCommand::RemoveRight),
            RACK_KEEP_ONLY => Some(RackMenuCommand::KeepOnly),
            RACK_REMOVE_ALL => Some(RackMenuCommand::RemoveAll),
            RACK_THEME_0 => Some(RackMenuCommand::SetTheme(0)),
            RACK_THEME_1 => Some(RackMenuCommand::SetTheme(1)),
            RACK_THEME_2 => Some(RackMenuCommand::SetTheme(2)),
            RACK_THEME_3 => Some(RackMenuCommand::SetTheme(3)),
            RACK_SIZE_0 => Some(RackMenuCommand::SetSize(0)),
            RACK_SIZE_1 => Some(RackMenuCommand::SetSize(1)),
            RACK_SIZE_2 => Some(RackMenuCommand::SetSize(2)),
            RACK_RETRACT => Some(RackMenuCommand::RetractRack),
            _ => None,
        }
    }
}

/// Native right-click context menu for the floating Screen Ruler overlay.
pub fn show_ruler_context_menu(
    hwnd: HWND,
    is_horizontal: bool,
    is_cm: bool,
    zero_lead_padding: bool,
    zero_mode: RulerZeroMenuMode,
) -> Option<RulerMenuCommand> {
    const RULER_ORIENT: usize = 5001;
    const RULER_ZERO_START: usize = 5002;
    const RULER_ZERO_CENTER: usize = 5003;
    const RULER_ZERO_END: usize = 5004;
    const RULER_ZERO_HERE: usize = 5005;
    const RULER_RESET_LEN: usize = 5006;
    const RULER_SETTINGS: usize = 5007;
    const RULER_CLOSE: usize = 5008;
    const RULER_UNIT: usize = 5009;
    const RULER_LEAD_PAD: usize = 5010;

    unsafe {
        let Ok(hmenu) = CreatePopupMenu() else {
            return None;
        };
        let s_orient = HSTRING::from(if is_horizontal {
            "切换为竖向标尺 (R / Space)"
        } else {
            "切换为横向标尺 (R / Space)"
        });
        let s_unit = HSTRING::from(if is_cm {
            "切换单位：像素 (px) (U)"
        } else {
            "切换单位：厘米 (cm) (U)"
        });
        let s_z0 = HSTRING::from(if is_horizontal {
            "零刻度：左端 (0)"
        } else {
            "零刻度：顶端 (0)"
        });
        let s_zc = HSTRING::from("零刻度：居中 (双向)");
        let s_ze = HSTRING::from(if is_horizontal {
            "零刻度：右端"
        } else {
            "零刻度：底端"
        });
        let s_zh = HSTRING::from("将此处设为 0 刻度 (或双击标尺)");
        let s_pad = HSTRING::from("0 刻度前端留白 (留空无刻度)");
        let s_reset = HSTRING::from("重置默认长度 (720 px)");
        let s_cfg = HSTRING::from("打开屏幕标尺设置");
        let s_close = HSTRING::from("关闭屏幕标尺 (Esc)");

        let _ = AppendMenuW(hmenu, MF_STRING, RULER_ORIENT, &s_orient);
        let _ = AppendMenuW(hmenu, MF_STRING, RULER_UNIT, &s_unit);
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(
            hmenu,
            if zero_mode == RulerZeroMenuMode::Start {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            },
            RULER_ZERO_START,
            &s_z0,
        );
        let _ = AppendMenuW(
            hmenu,
            if zero_mode == RulerZeroMenuMode::Center {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            },
            RULER_ZERO_CENTER,
            &s_zc,
        );
        let _ = AppendMenuW(
            hmenu,
            if zero_mode == RulerZeroMenuMode::End {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            },
            RULER_ZERO_END,
            &s_ze,
        );
        let _ = AppendMenuW(hmenu, MF_STRING, RULER_ZERO_HERE, &s_zh);
        let _ = AppendMenuW(
            hmenu,
            if zero_lead_padding {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            },
            RULER_LEAD_PAD,
            &s_pad,
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(hmenu, MF_STRING, RULER_RESET_LEN, &s_reset);
        let _ = AppendMenuW(hmenu, MF_STRING, RULER_SETTINGS, &s_cfg);
        let _ = AppendMenuW(hmenu, MF_STRING, RULER_CLOSE, &s_close);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);

        let cmd = TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(hmenu);

        match cmd.0 as usize {
            RULER_ORIENT => Some(RulerMenuCommand::ToggleOrientation),
            RULER_UNIT => Some(RulerMenuCommand::ToggleUnit),
            RULER_LEAD_PAD => Some(RulerMenuCommand::ToggleZeroLeadPadding),
            RULER_ZERO_START => Some(RulerMenuCommand::SetZeroStart),
            RULER_ZERO_CENTER => Some(RulerMenuCommand::SetZeroCenter),
            RULER_ZERO_END => Some(RulerMenuCommand::SetZeroEnd),
            RULER_ZERO_HERE => Some(RulerMenuCommand::SetZeroHere),
            RULER_RESET_LEN => Some(RulerMenuCommand::ResetLength),
            RULER_SETTINGS => Some(RulerMenuCommand::OpenSettings),
            RULER_CLOSE => Some(RulerMenuCommand::Close),
            _ => None,
        }
    }
}

impl Drop for Win32TrayIcon {
    fn drop(&mut self) {
        if self.added {
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: self.id,
                ..Default::default()
            };
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
        }
        if self.owns_icon && !self.hicon.0.is_null() {
            unsafe {
                let _ = DestroyIcon(self.hicon);
            }
        }
    }
}
