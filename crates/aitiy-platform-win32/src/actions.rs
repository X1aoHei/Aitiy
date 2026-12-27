use std::thread;
use std::time::Duration;

use aitiy_platform::{ActionExecutor, PlatformError};
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetAncestor, GetClassNameW, GetDesktopWindow, GetForegroundWindow,
    GetLayeredWindowAttributes, GetParent, GetTopWindow, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed, PostMessageW,
    SetForegroundWindow, SetWindowPos, ShowWindow, WindowFromPoint, GA_ROOT, GWL_EXSTYLE,
    GW_HWNDNEXT, HWND_NOTOPMOST, HWND_TOPMOST, LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA,
    SB_LINEDOWN, SB_LINERIGHT, SWP_NOMOVE, SWP_NOSIZE, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
    WM_CLOSE, WM_HSCROLL, WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WM_VSCROLL, WS_EX_LAYERED, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT,
};

use crate::hook_thread::AITIY_INJECTED_TAG;

pub struct Win32ActionExecutor;

fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 // PageUp, PageDown, End, Home, Left, Up, Right, Down
        | 0x2D..=0x2E // Insert, Delete
        | 0x5B..=0x5C // LWin, RWin
        | 0xA6..=0xA7 // VK_BROWSER_BACK, VK_BROWSER_FORWARD
    )
}

fn make_key_input(vk: u16, key_up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 };
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if is_extended_vk(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: AITIY_INJECTED_TAG,
            },
        },
    }
}

/// Activates the real top-level application window beneath physical screen point `(x, y)`
/// (skipping our own overlays, desktop, and taskbar) so gestures executed directly over
/// an unfocused browser/editor window deliver their hotkey to that exact window.
pub fn focus_window_at_point(x: i32, y: i32) {
    let chain = resolve_scroll_targets(x, y);
    let root = chain.root;
    if root.0.is_null() {
        return;
    }
    let cls = hwnd_class_name(root);
    if cls.eq_ignore_ascii_case("Progman")
        || cls.eq_ignore_ascii_case("WorkerW")
        || cls.eq_ignore_ascii_case("Shell_TrayWnd")
        || cls.eq_ignore_ascii_case("Shell_SecondaryTrayWnd")
    {
        return;
    }
    unsafe {
        if GetForegroundWindow() != root {
            let _ = SetForegroundWindow(root);
        }
    }
}

impl ActionExecutor for Win32ActionExecutor {
    /// Dispatches real hardware-scancode keyboard hotkeys (`Ctrl+W`, `Ctrl+Shift+T`, `Ctrl+Tab`,
    /// `Home`, `End`, `VK_BROWSER_BACK/FORWARD`, `Ctrl+C/V`) on a detached background worker thread
    /// tagged with `AITIY_INJECTED_TAG` so:
    /// 1. Chromium / Edge / Firefox / Electron / Explorer / VS Code ALL honor modifier state properly.
    /// 2. Neither the UI thread nor `DedicatedHookThread` ever blocks or deadlocks.
    fn send_hotkey(&self, vk_codes: &[u16]) -> Result<(), PlatformError> {
        if vk_codes.is_empty() {
            return Ok(());
        }
        // Map Alt+Left / Alt+Right to universal VK_BROWSER_BACK / VK_BROWSER_FORWARD so Back/Forward
        // works even when an input box is focused in Chrome/Edge/Firefox/Explorer.
        let keys: Vec<u16> = match vk_codes {
            [0x12, 0x25] => vec![0xA6], // VK_BROWSER_BACK
            [0x12, 0x27] => vec![0xA7], // VK_BROWSER_FORWARD
            other => other.to_vec(),
        };

        thread::spawn(move || {
            // Brief 12ms settle so right-button-up and target window activation complete first.
            thread::sleep(Duration::from_millis(12));
            let mut inputs = Vec::with_capacity(keys.len() * 2);
            for &vk in &keys {
                inputs.push(make_key_input(vk, false));
            }
            for &vk in keys.iter().rev() {
                inputs.push(make_key_input(vk, true));
            }
            unsafe {
                let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            }
        });
        Ok(())
    }

    fn minimize_foreground_window(&self) -> Result<(), PlatformError> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if !hwnd.0.is_null() {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
        }
        Ok(())
    }

    fn toggle_maximize_foreground_window(&self) -> Result<(), PlatformError> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if !hwnd.0.is_null() {
                if IsZoomed(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                } else {
                    let _ = ShowWindow(hwnd, SW_MAXIMIZE);
                }
            }
        }
        Ok(())
    }

    fn close_foreground_window(&self) -> Result<(), PlatformError> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if !hwnd.0.is_null() {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        Ok(())
    }

    fn toggle_topmost_foreground_window(&self) -> Result<(), PlatformError> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if !hwnd.0.is_null() {
                let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                let is_topmost = (ex & WS_EX_TOPMOST.0) != 0;
                let insert_after = if is_topmost {
                    HWND_NOTOPMOST
                } else {
                    HWND_TOPMOST
                };
                let _ = SetWindowPos(
                    hwnd,
                    Some(insert_after),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE,
                );
            }
        }
        Ok(())
    }
}

/// Ordered candidate HWNDs for non-blocking `PostMessageW` scrolling at a screen point.
#[derive(Debug, Clone, Default)]
pub struct ScrollTargetChain {
    /// Deduplicated targets ordered from most specific scrollable child -> parent -> root.
    pub targets: Vec<HWND>,
    /// Root top-level window owning the scroll target.
    pub root: HWND,
}

fn hwnd_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

fn hwnd_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

fn point_in_rect(r: RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn push_unique_valid(list: &mut Vec<HWND>, hwnd: HWND, own_pid: u32, desktop: HWND) {
    if hwnd.0.is_null() || hwnd == desktop {
        return;
    }
    if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
        return;
    }
    if hwnd_pid(hwnd) == own_pid {
        return;
    }
    let cls = hwnd_class_name(hwnd);
    if cls.eq_ignore_ascii_case("Intermediate D3D Window") {
        return;
    }
    if !list.contains(&hwnd) {
        list.push(hwnd);
    }
}

/// Finds the real scrollable child/ancestor window chain beneath physical screen point `(x, y)`,
/// automatically skipping our own overlay windows and Chromium's non-interactive `Intermediate D3D Window`.
pub fn resolve_scroll_targets(x: i32, y: i32) -> ScrollTargetChain {
    let own_pid = unsafe { GetCurrentProcessId() };
    let desktop = unsafe { GetDesktopWindow() };
    let mut targets = Vec::with_capacity(4);

    let mut hit = unsafe { WindowFromPoint(POINT { x, y }) };
    if hit.0.is_null() || hwnd_pid(hit) == own_pid {
        let mut cur = unsafe { GetTopWindow(None).unwrap_or_default() };
        hit = HWND::default();
        while !cur.0.is_null() {
            if hwnd_pid(cur) != own_pid
                && unsafe { IsWindowVisible(cur).as_bool() && !IsIconic(cur).as_bool() }
            {
                let ex = unsafe { GetWindowLongW(cur, GWL_EXSTYLE) as u32 };
                let skip_transparent = (ex & WS_EX_TRANSPARENT.0) != 0;
                let mut cloaked: u32 = 0;
                let _ = unsafe {
                    DwmGetWindowAttribute(
                        cur,
                        DWMWA_CLOAKED,
                        &mut cloaked as *mut u32 as *mut std::ffi::c_void,
                        std::mem::size_of::<u32>() as u32,
                    )
                };
                let mut zero_alpha = false;
                if (ex & WS_EX_LAYERED.0) != 0 {
                    let mut alpha: u8 = 255;
                    let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
                    if unsafe {
                        GetLayeredWindowAttributes(cur, None, Some(&mut alpha), Some(&mut flags))
                    }
                    .is_ok()
                        && (flags & LWA_ALPHA) != LAYERED_WINDOW_ATTRIBUTES_FLAGS(0)
                        && alpha == 0
                    {
                        zero_alpha = true;
                    }
                }
                if !skip_transparent && cloaked == 0 && !zero_alpha {
                    let mut r = RECT::default();
                    if unsafe { GetWindowRect(cur, &mut r).is_ok() }
                        && (r.right - r.left) > 2
                        && (r.bottom - r.top) > 2
                        && point_in_rect(r, x, y)
                    {
                        hit = cur;
                        break;
                    }
                }
            }
            cur = unsafe { GetWindow(cur, GW_HWNDNEXT).unwrap_or_default() };
        }
    }

    if hit.0.is_null() {
        return ScrollTargetChain {
            targets,
            root: HWND::default(),
        };
    }

    let root = unsafe {
        let r = GetAncestor(hit, GA_ROOT);
        if r.0.is_null() {
            hit
        } else {
            r
        }
    };

    struct ChildSearch {
        x: i32,
        y: i32,
        preferred: Option<HWND>,
        deepest: Option<HWND>,
    }

    unsafe extern "system" fn enum_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut ChildSearch) };
        if unsafe { !IsWindowVisible(hwnd).as_bool() } {
            return BOOL(1);
        }
        let mut r = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut r).is_err() } || !point_in_rect(r, ctx.x, ctx.y) {
            return BOOL(1);
        }
        let cls = hwnd_class_name(hwnd);
        if cls.eq_ignore_ascii_case("Intermediate D3D Window") {
            return BOOL(1);
        }
        let is_preferred = cls.eq_ignore_ascii_case("Chrome_RenderWidgetHostHWND")
            || cls.eq_ignore_ascii_case("RichEditD2DPT")
            || cls.eq_ignore_ascii_case("DirectUIHWND")
            || cls.eq_ignore_ascii_case("Scintilla")
            || cls.eq_ignore_ascii_case("SysListView32")
            || cls.eq_ignore_ascii_case("SysTreeView32")
            || cls.eq_ignore_ascii_case("Windows.UI.Core.CoreWindow");
        if is_preferred {
            ctx.preferred = Some(hwnd);
        }
        ctx.deepest = Some(hwnd);
        BOOL(1)
    }

    let mut search = ChildSearch {
        x,
        y,
        preferred: None,
        deepest: None,
    };
    unsafe {
        let _ = EnumChildWindows(
            Some(root),
            Some(enum_child_proc),
            LPARAM(&mut search as *mut ChildSearch as isize),
        );
    }

    if let Some(pref) = search.preferred {
        push_unique_valid(&mut targets, pref, own_pid, desktop);
    }
    push_unique_valid(&mut targets, hit, own_pid, desktop);
    if let Some(deep) = search.deepest {
        push_unique_valid(&mut targets, deep, own_pid, desktop);
    }
    if let Ok(parent) = unsafe { GetParent(hit) } {
        push_unique_valid(&mut targets, parent, own_pid, desktop);
    }
    push_unique_valid(&mut targets, root, own_pid, desktop);

    ScrollTargetChain { targets, root }
}

/// Restores foreground focus to the scroll target's root window so apps that require active
/// focus (Chrome/Edge/Electron/VS Code/WPF) accept posted scroll messages.
pub fn focus_scroll_target_root(chain: &ScrollTargetChain) {
    if !chain.root.0.is_null() && unsafe { IsWindow(Some(chain.root)).as_bool() } {
        unsafe {
            let _ = SetForegroundWindow(chain.root);
        }
    }
}

/// Finds the target child/control HWND at physical screen point `(x, y)`.
pub fn window_at_point(x: i32, y: i32) -> HWND {
    resolve_scroll_targets(x, y)
        .targets
        .into_iter()
        .next()
        .unwrap_or_default()
}

/// Posts a 100% asynchronous, non-blocking mouse wheel message directly to `target_hwnd`.
/// NEVER calls `NtUserSendInput`, so it cannot deadlock with low-level hooks or overlays.
pub fn post_wheel_to_window(
    target: HWND,
    screen_x: i32,
    screen_y: i32,
    delta: i16,
    horizontal: bool,
) {
    if target.0.is_null() {
        return;
    }
    let msg = if horizontal {
        WM_MOUSEHWHEEL
    } else {
        WM_MOUSEWHEEL
    };
    let wparam = WPARAM(((delta as u16 as usize) << 16) & 0xFFFF_0000);
    let lparam = LPARAM((((screen_y as u16 as usize) << 16) | (screen_x as u16 as usize)) as isize);
    unsafe {
        let _ = PostMessageW(Some(target), msg, wparam, lparam);
    }
}

/// Executes one 100% asynchronous scroll step using the multi-stage strategy:
/// - `stage == 0`: `WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL` to the primary scrollable child
/// - `stage == 1`: `WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL` to secondary/parent/root targets
/// - `stage == 2`: `WM_VSCROLL(SB_LINEDOWN)` / `WM_HSCROLL(SB_LINERIGHT)` for classic Win32 scrollbars
pub fn post_scroll_step(
    chain: &ScrollTargetChain,
    screen_x: i32,
    screen_y: i32,
    horizontal: bool,
    stage: u8,
    wheel_delta: i16,
) {
    if chain.targets.is_empty() {
        return;
    }
    let signed_delta = if horizontal {
        wheel_delta.abs()
    } else {
        -wheel_delta.abs()
    };
    match stage {
        0 => {
            post_wheel_to_window(chain.targets[0], screen_x, screen_y, signed_delta, horizontal);
        }
        1 => {
            for &hwnd in chain.targets.iter().skip(1).take(2) {
                post_wheel_to_window(hwnd, screen_x, screen_y, signed_delta, horizontal);
            }
            if chain.targets.len() == 1 {
                post_wheel_to_window(
                    chain.targets[0],
                    screen_x,
                    screen_y,
                    signed_delta,
                    horizontal,
                );
            }
        }
        _ => {
            let (msg, sb_cmd) = if horizontal {
                (WM_HSCROLL, WPARAM(SB_LINERIGHT.0 as usize))
            } else {
                (WM_VSCROLL, WPARAM(SB_LINEDOWN.0 as usize))
            };
            for &hwnd in chain.targets.iter().take(2) {
                for _ in 0..2 {
                    unsafe {
                        let _ = PostMessageW(Some(hwnd), msg, sb_cmd, LPARAM(0));
                    }
                }
            }
        }
    }
}
