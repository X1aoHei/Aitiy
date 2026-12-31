use std::cell::RefCell;
use std::sync::OnceLock;

use aitiy_platform::{PlatformError, WindowManager};
use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow,
    GetLayeredWindowAttributes, GetSystemMetrics, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SystemParametersInfoW,
    WindowFromPoint, GA_ROOT, GWL_EXSTYLE, GW_OWNER, LWA_ALPHA, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SPI_GETWORKAREA,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};
use zui_core::{Point, Rect};

thread_local! {
    static FG_PROC_CACHE: RefCell<(isize, Option<String>)> = const { RefCell::new((0, None)) };
    static ELEVATED_PID_CACHE: RefCell<[(u32, bool); 16]> = const { RefCell::new([(0, false); 16]) };
    static ELEVATED_CACHE_NEXT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub struct Win32WindowManager;

impl WindowManager for Win32WindowManager {
    fn foreground_window_title(&self) -> Result<Option<String>, PlatformError> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0.is_null() {
                return Ok(None);
            }
            let mut buf = [0u16; 512];
            let len = GetWindowTextW(hwnd, &mut buf);
            if len <= 0 {
                return Ok(None);
            }
            Ok(Some(String::from_utf16_lossy(&buf[..len as usize])))
        }
    }

    fn foreground_process_name(&self) -> Result<Option<String>, PlatformError> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0.is_null() {
                return Ok(None);
            }
            let hwnd_key = hwnd.0 as isize;
            if let Some(cached) = FG_PROC_CACHE.with(|c| {
                let g = c.borrow();
                if g.0 == hwnd_key {
                    Some(g.1.clone())
                } else {
                    None
                }
            }) {
                return Ok(cached);
            }

            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let name = process_name_for_pid(pid);
            let result = (!name.is_empty()).then_some(name);

            FG_PROC_CACHE.with(|c| {
                *c.borrow_mut() = (hwnd_key, result.clone());
            });
            Ok(result)
        }
    }

    fn cursor_position(&self) -> Result<Point, PlatformError> {
        unsafe {
            let mut pt = POINT::default();
            GetCursorPos(&mut pt).map_err(|e| PlatformError::Os(e.to_string()))?;
            Ok(Point::new(pt.x as f32, pt.y as f32))
        }
    }

    fn primary_work_area(&self) -> Result<Rect, PlatformError> {
        unsafe {
            let mut rc = RECT::default();
            SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(&mut rc as *mut RECT as *mut std::ffi::c_void),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .map_err(|e| PlatformError::Os(e.to_string()))?;
            Ok(Rect::new(
                rc.left as f32,
                rc.top as f32,
                (rc.right - rc.left) as f32,
                (rc.bottom - rc.top) as f32,
            ))
        }
    }

    fn virtual_screen_rect(&self) -> Result<Rect, PlatformError> {
        unsafe {
            let x = GetSystemMetrics(SM_XVIRTUALSCREEN) as f32;
            let y = GetSystemMetrics(SM_YVIRTUALSCREEN) as f32;
            let w = GetSystemMetrics(SM_CXVIRTUALSCREEN) as f32;
            let h = GetSystemMetrics(SM_CYVIRTUALSCREEN) as f32;
            Ok(Rect::new(x, y, w.max(1.0), h.max(1.0)))
        }
    }
}

/// Returns `true` if the screen point lies over a VISIBLE, non-cloaked Windows taskbar
/// (primary or any multi-monitor secondary taskbar) or currently visible system tray overflow popup.
/// Uses zero-IPC `FindWindowExW` + `DwmGetWindowAttribute` + `GetWindowRect` so it NEVER sends
/// Fast O(1) taskbar check inside `WH_MOUSE_LL`: uses `WindowFromPoint` + `GA_ROOT` + stack
/// `GetClassNameW` buffer with zero heap allocations and zero `FindWindowExW` / DWM loops.
pub fn is_point_on_taskbar(pt: Point) -> bool {
    unsafe {
        let hwnd = WindowFromPoint(POINT {
            x: pt.x.round() as i32,
            y: pt.y.round() as i32,
        });
        if hwnd.0.is_null() {
            return false;
        }
        let root = GetAncestor(hwnd, GA_ROOT);
        let target = if root.0.is_null() { hwnd } else { root };
        let mut buf = [0u16; 64];
        let n = GetClassNameW(target, &mut buf) as usize;
        if n == 0 || n >= buf.len() {
            return false;
        }
        let cls = String::from_utf16_lossy(&buf[..n]);
        matches!(
            cls.as_str(),
            "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "NotifyIconOverflowWindow"
                | "TopLevelWindowForOverflowXamlIsland"
        )
    }
}

/// Fast O(1) check whether the visible non-transparent window directly beneath `pt` belongs
/// to our own process, avoiding a full `EnumWindows` + DWM IPC walk inside `WH_MOUSE_LL`.
pub fn is_point_on_own_window(pt: Point) -> bool {
    unsafe {
        let hwnd = WindowFromPoint(POINT {
            x: pt.x.round() as i32,
            y: pt.y.round() as i32,
        });
        if hwnd.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        pid != 0 && pid == GetCurrentProcessId()
    }
}

pub(crate) fn is_current_process_elevated() -> bool {
    static SELF_ELEVATED: OnceLock<bool> = OnceLock::new();
    *SELF_ELEVATED.get_or_init(|| unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut TOKEN_ELEVATION as *mut std::ffi::c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    })
}

/// Returns `true` when the current process is non-elevated and `pid` belongs to an
/// elevated/protected process (where UIPI would block cross-process input/UIA writes).
pub(crate) fn is_pid_higher_privilege(pid: u32) -> bool {
    if is_current_process_elevated() || pid == 0 {
        return false;
    }
    unsafe {
        if pid == GetCurrentProcessId() {
            return false;
        }
        let Ok(hproc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return true;
        };
        let mut token = HANDLE::default();
        let elevated = if OpenProcessToken(hproc, TOKEN_QUERY, &mut token).is_ok() {
            let mut elev = TOKEN_ELEVATION::default();
            let mut ret_len = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                Some(&mut elev as *mut TOKEN_ELEVATION as *mut std::ffi::c_void),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            )
            .is_ok();
            let _ = CloseHandle(token);
            ok && elev.TokenIsElevated != 0
        } else {
            // Non-elevated process cannot query token of an elevated/protected process.
            true
        };
        let _ = CloseHandle(hproc);
        elevated
    }
}

/// Returns `true` when the current process is non-elevated and the window directly under `pt`
/// belongs to an elevated (Administrator / SYSTEM) process where UIPI would block `SendInput`
/// right-click replay. Letting the OS deliver the physical right-click untouched prevents
/// right-click failure over elevated windows.
pub fn is_point_on_elevated_window(pt: Point) -> bool {
    if is_current_process_elevated() {
        return false;
    }
    unsafe {
        let hwnd = WindowFromPoint(POINT {
            x: pt.x.round() as i32,
            y: pt.y.round() as i32,
        });
        if hwnd.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == GetCurrentProcessId() {
            return false;
        }
        if let Some(cached) = ELEVATED_PID_CACHE.with(|c| {
            c.borrow()
                .iter()
                .find(|(p, _)| *p == pid)
                .map(|(_, e)| *e)
        }) {
            return cached;
        }
        let elevated = is_pid_higher_privilege(pid);
        ELEVATED_PID_CACHE.with(|c| {
            let idx = ELEVATED_CACHE_NEXT.with(|n| {
                let i = n.get();
                n.set((i + 1) % 16);
                i
            });
            c.borrow_mut()[idx] = (pid, elevated);
        });
        elevated
    }
}

/// Snapshot of a visible top-level window (and its distinct visible child sub-regions)
/// captured in exact front-to-back Z-order before the fullscreen screenshot overlay opens.
#[derive(Debug, Clone)]
pub struct DetectedWindow {
    pub hwnd: isize,
    pub rect_phys: Rect,
    pub title: String,
    pub children_phys: Vec<(isize, Rect)>,
}

/// Nested hierarchy of detected regions containing the cursor inside the topmost window,
/// ordered from smallest (innermost control / panel) to largest (full top-level window).
#[derive(Debug, Clone)]
pub struct WindowHitChain {
    pub hwnd: isize,
    pub parent_rect_phys: Rect,
    pub title: String,
    pub levels_phys: Vec<Rect>,
}

fn clip_rect(a: Rect, b: Rect) -> Option<Rect> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = a.right().min(b.right());
    let y1 = a.bottom().min(b.bottom());
    if x1 - x0 >= 16.0 && y1 - y0 >= 16.0 {
        Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
    } else {
        None
    }
}

/// Enumerates all visible, non-cloaked, non-minimized top-level windows in front-to-back Z-order
/// using accurate DWM extended frame bounds (excluding invisible Windows 10/11 shadow padding).
/// Pure kernel/DWM queries — never sends cross-process `SendMessage` so hung apps cannot block it.
pub fn enumerate_visible_windows(virtual_rect: Rect) -> Vec<DetectedWindow> {
    struct EnumCtx {
        own_pid: u32,
        virtual_rect: Rect,
        out: Vec<DetectedWindow>,
    }

    struct ChildCtx {
        parent_rect: Rect,
        parent_area: f32,
        out: Vec<(isize, Rect)>,
    }

    unsafe extern "system" fn child_enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut ChildCtx) };
        if ctx.out.len() >= 64 {
            return BOOL(0);
        }
        if unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() } {
            return BOOL(1);
        }
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rc).is_err() } {
            return BOOL(1);
        }
        let raw = Rect::new(
            rc.left as f32,
            rc.top as f32,
            (rc.right - rc.left) as f32,
            (rc.bottom - rc.top) as f32,
        );
        if let Some(clipped) = clip_rect(raw, ctx.parent_rect) {
            let area = clipped.width * clipped.height;
            if clipped.width >= 20.0
                && clipped.height >= 20.0
                && area <= ctx.parent_area
            {
                let h = hwnd.0 as isize;
                let dup = ctx.out.iter().any(|(eh, e)| {
                    *eh == h
                        || ((e.x - clipped.x).abs() <= 2.0
                            && (e.y - clipped.y).abs() <= 2.0
                            && (e.width - clipped.width).abs() <= 2.0
                            && (e.height - clipped.height).abs() <= 2.0)
                });
                if !dup {
                    ctx.out.push((h, clipped));
                }
            }
        }
        BOOL(1)
    }

    unsafe extern "system" fn top_enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx) };
        if ctx.out.len() >= 96 {
            return BOOL(0);
        }
        if unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() } {
            return BOOL(1);
        }

        // Skip our own process windows (Aitiy settings/overlay/HUD)
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid == ctx.own_pid {
            return BOOL(1);
        }

        // Skip cloaked UWP / virtual-desktop background windows
        let mut cloaked: u32 = 0;
        let _ = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            )
        };
        if cloaked != 0 {
            return BOOL(1);
        }

        // Skip invisible layered click-through helper overlays
        let ex = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 };
        if (ex & WS_EX_TRANSPARENT.0) != 0 {
            return BOOL(1);
        }
        if (ex & WS_EX_LAYERED.0) != 0 {
            let mut alpha: u8 = 255;
            let mut flags = windows::Win32::UI::WindowsAndMessaging::LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
            if unsafe { GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).is_ok() }
                && (flags.0 & LWA_ALPHA.0) != 0
                && alpha < 12
            {
                return BOOL(1);
            }
        }

        // Skip desktop wallpaper / IME / tooltip shells
        let mut cls_buf = [0u16; 128];
        let cls_len = unsafe { GetClassNameW(hwnd, &mut cls_buf) };
        let class_name = if cls_len > 0 {
            String::from_utf16_lossy(&cls_buf[..cls_len as usize])
        } else {
            String::new()
        };
        if matches!(
            class_name.as_str(),
            "Progman"
                | "WorkerW"
                | "IME"
                | "MSCTFIME UI"
                | "tooltips_class32"
                | "EdgeUiInputTopWndClass"
                | "EdgeUiInputWndClass"
                | "Shell_InputSwitchTopLevelWindow"
                | "DummyDWMListenerWindow"
                | "Windows.UI.Core.CoreWindow"
        ) {
            return BOOL(1);
        }

        // Prefer accurate DWM extended frame bounds (excludes Windows 10/11 invisible drop-shadow)
        let mut rc = RECT::default();
        let got_dwm = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut rc as *mut RECT as *mut std::ffi::c_void,
                std::mem::size_of::<RECT>() as u32,
            )
            .is_ok()
        };
        if !got_dwm && unsafe { GetWindowRect(hwnd, &mut rc).is_err() } {
            return BOOL(1);
        }

        let raw = Rect::new(
            rc.left as f32,
            rc.top as f32,
            (rc.right - rc.left) as f32,
            (rc.bottom - rc.top) as f32,
        );
        let Some(rect_phys) = clip_rect(raw, ctx.virtual_rect) else {
            return BOOL(1);
        };
        if rect_phys.width < 32.0 || rect_phys.height < 28.0 {
            return BOOL(1);
        }

        let mut title_buf = [0u16; 256];
        let tlen = unsafe { GetWindowTextW(hwnd, &mut title_buf) };
        let title = if tlen > 0 {
            String::from_utf16_lossy(&title_buf[..tlen as usize])
        } else if class_name == "Shell_TrayWnd" || class_name == "Shell_SecondaryTrayWnd" {
            "任务栏".to_string()
        } else {
            // Skip unnamed tiny tool windows (floating helper stubs)
            if (ex & WS_EX_TOOLWINDOW.0) != 0 {
                return BOOL(1);
            }
            class_name
        };

        let mut cctx = ChildCtx {
            parent_rect: rect_phys,
            parent_area: rect_phys.width * rect_phys.height,
            out: Vec::new(),
        };
        unsafe {
            let _ = EnumChildWindows(
                Some(hwnd),
                Some(child_enum_proc),
                LPARAM(&mut cctx as *mut ChildCtx as isize),
            );
        }

        ctx.out.push(DetectedWindow {
            hwnd: hwnd.0 as isize,
            rect_phys,
            title,
            children_phys: cctx.out,
        });
        BOOL(1)
    }

    let mut ctx = EnumCtx {
        own_pid: unsafe { GetCurrentProcessId() },
        virtual_rect,
        out: Vec::with_capacity(32),
    };
    unsafe {
        let _ = EnumWindows(Some(top_enum_proc), LPARAM(&mut ctx as *mut EnumCtx as isize));
    }
    ctx.out
}

/// Instant in-memory Z-order hit test returning the full nested containment chain
/// (smallest child/UIA control -> intermediate panels -> full top-level window) at `phys_pt`.
pub fn hit_test_window_chain(
    windows: &[DetectedWindow],
    phys_pt: Point,
    extra_uia_rects: Option<&[Rect]>,
) -> Option<WindowHitChain> {
    let win = windows.iter().find(|w| w.rect_phys.contains(phys_pt))?;
    let mut candidates: Vec<Rect> = win
        .children_phys
        .iter()
        .map(|(_, r)| *r)
        .filter(|r| r.contains(phys_pt))
        .collect();
    if let Some(uia_rects) = extra_uia_rects {
        candidates.extend(uia_rects.iter().copied().filter(|r| r.contains(phys_pt)));
    }
    candidates.sort_by(|a, b| {
        (a.width * a.height)
            .partial_cmp(&(b.width * b.height))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    // Deduplicate near-identical nested containers so wheel/Tab steps feel crisp and meaningful
    let mut levels_phys: Vec<Rect> = Vec::with_capacity(candidates.len() + 1);
    for r in candidates {
        let near_dup = levels_phys.iter().any(|e| {
            (e.x - r.x).abs() <= 5.0
                && (e.y - r.y).abs() <= 5.0
                && (e.width - r.width).abs() <= 5.0
                && (e.height - r.height).abs() <= 5.0
        });
        let near_parent = (win.rect_phys.x - r.x).abs() <= 5.0
            && (win.rect_phys.y - r.y).abs() <= 5.0
            && (win.rect_phys.width - r.width).abs() <= 5.0
            && (win.rect_phys.height - r.height).abs() <= 5.0;
        if !near_dup && !near_parent {
            levels_phys.push(r);
        }
    }
    levels_phys.push(win.rect_phys);

    Some(WindowHitChain {
        hwnd: win.hwnd,
        parent_rect_phys: win.rect_phys,
        title: win.title.clone(),
        levels_phys,
    })
}

/// Target desktop application window shown in the Double-Copy Quick Fill picker.
#[derive(Debug, Clone)]
pub struct TargetAppWindow {
    pub hwnd: isize,
    /// Real application process ID (for UWP `ApplicationFrameWindow`, resolved from its child `CoreWindow`).
    pub pid: u32,
    pub title: String,
    pub process_name: String,
    pub is_minimized: bool,
    pub is_foreground: bool,
}

impl TargetAppWindow {
    /// Human-friendly application label without `.exe` suffix, falling back to window title.
    pub fn display_app_label(&self) -> String {
        let trimmed = self.process_name.trim();
        if trimmed.is_empty() {
            return if self.title.is_empty() {
                "应用".into()
            } else {
                self.title.clone()
            };
        }
        trimmed
            .strip_suffix(".exe")
            .or_else(|| trimmed.strip_suffix(".EXE"))
            .unwrap_or(trimmed)
            .to_string()
    }
}

/// Resolves the real UWP app PID hosted inside an `ApplicationFrameWindow` by inspecting
/// its child `Windows.UI.Core.CoreWindow`. Falls back to `host_pid` for non-UWP windows.
pub(crate) fn resolve_real_window_pid(hwnd: HWND, host_pid: u32) -> u32 {
    struct UwpChildCtx {
        host_pid: u32,
        real_pid: u32,
    }
    unsafe extern "system" fn uwp_child_proc(child: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut UwpChildCtx) };
        let mut cpid = 0u32;
        unsafe {
            GetWindowThreadProcessId(child, Some(&mut cpid));
        }
        if cpid != 0 && cpid != ctx.host_pid {
            ctx.real_pid = cpid;
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut ctx = UwpChildCtx {
        host_pid,
        real_pid: host_pid,
    };
    unsafe {
        let _ = EnumChildWindows(
            Some(hwnd),
            Some(uwp_child_proc),
            LPARAM(&mut ctx as *mut UwpChildCtx as isize),
        );
    }
    ctx.real_pid
}

fn utf16_eq_ascii(slice: &[u16], ascii: &str) -> bool {
    slice.len() == ascii.len()
        && slice
            .iter()
            .zip(ascii.bytes())
            .all(|(&u, b)| u == b as u16)
}

fn process_name_for_pid(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 512];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if ok && size > 0 {
            let slice = &buf[..size as usize];
            let start = slice
                .iter()
                .rposition(|&c| c == b'\\' as u16 || c == b'/' as u16)
                .map(|i| i + 1)
                .unwrap_or(0);
            String::from_utf16_lossy(&slice[start..])
        } else {
            String::new()
        }
    }
}

/// Enumerates open desktop application windows (including windows minimized to the taskbar),
/// ordered by Z-order, excluding Aitiy's own windows, tool windows, and cloaked/system shells.
pub fn enumerate_target_apps() -> Vec<TargetAppWindow> {
    struct TargetEnumCtx {
        own_pid: u32,
        fg_hwnd: isize,
        pid_name_cache: Vec<(u32, String)>,
        out: Vec<TargetAppWindow>,
    }

    impl TargetEnumCtx {
        fn cached_process_name(&mut self, pid: u32) -> String {
            if let Some((_, name)) = self.pid_name_cache.iter().find(|(p, _)| *p == pid) {
                return name.clone();
            }
            let name = process_name_for_pid(pid);
            self.pid_name_cache.push((pid, name.clone()));
            name
        }
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut TargetEnumCtx) };
        if ctx.out.len() >= 64 {
            return BOOL(0);
        }
        if unsafe { !IsWindowVisible(hwnd).as_bool() } {
            return BOOL(1);
        }

        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid == 0 || pid == ctx.own_pid {
            return BOOL(1);
        }

        let ex = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 };
        if (ex & WS_EX_TOOLWINDOW.0) != 0
            || (ex & WS_EX_TRANSPARENT.0) != 0
            || (ex & WS_EX_NOACTIVATE.0) != 0
        {
            return BOOL(1);
        }
        // Skip fully invisible layered helper overlays
        if (ex & WS_EX_LAYERED.0) != 0 {
            let mut alpha: u8 = 255;
            let mut flags =
                windows::Win32::UI::WindowsAndMessaging::LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
            if unsafe { GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).is_ok() }
                && (flags.0 & LWA_ALPHA.0) != 0
                && alpha < 12
            {
                return BOOL(1);
            }
        }
        // Skip owned popups unless explicitly marked WS_EX_APPWINDOW
        let owner = unsafe { GetWindow(hwnd, GW_OWNER).unwrap_or_default() };
        if !owner.0.is_null() && (ex & WS_EX_APPWINDOW.0) == 0 {
            return BOOL(1);
        }

        // Filter system shell classes BEFORE fetching window title / process name (zero allocation)
        let mut cls_buf = [0u16; 128];
        let cls_len = unsafe { GetClassNameW(hwnd, &mut cls_buf) }.max(0) as usize;
        let cls_slice = &cls_buf[..cls_len];
        const SKIP_CLASSES: [&str; 8] = [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "IME",
            "MSCTFIME UI",
            "tooltips_class32",
            "Windows.UI.Core.CoreWindow",
        ];
        if SKIP_CLASSES.iter().any(|&c| utf16_eq_ascii(cls_slice, c)) {
            return BOOL(1);
        }
        let is_uwp_frame = utf16_eq_ascii(cls_slice, "ApplicationFrameWindow");
        let is_minimized = unsafe { IsIconic(hwnd).as_bool() };

        // Skip cloaked background/virtual-desktop windows, EXCEPT current-desktop minimized UWP
        // apps suspended by Windows (`DWM_CLOAKED_APP = 0x1`; other virtual desktops set `0x2`).
        const DWM_CLOAKED_APP: u32 = 0x1;
        let mut cloaked: u32 = 0;
        let _ = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            )
        };
        if cloaked != 0 && !(is_minimized && is_uwp_frame && cloaked == DWM_CLOAKED_APP) {
            return BOOL(1);
        }

        let mut title_buf = [0u16; 256];
        let tlen = unsafe { GetWindowTextW(hwnd, &mut title_buf) };
        if tlen <= 0 {
            return BOOL(1);
        }
        let raw_title = String::from_utf16_lossy(&title_buf[..tlen as usize]);
        let trimmed_title = raw_title.trim();
        if trimmed_title.is_empty() {
            return BOOL(1);
        }
        let title = if trimmed_title.len() == raw_title.len() {
            raw_title
        } else {
            trimmed_title.to_string()
        };

        let real_pid = if is_uwp_frame {
            resolve_real_window_pid(hwnd, pid)
        } else {
            pid
        };
        let process_name = ctx.cached_process_name(real_pid);
        let hwnd_raw = hwnd.0 as isize;
        ctx.out.push(TargetAppWindow {
            hwnd: hwnd_raw,
            pid: real_pid,
            title,
            process_name,
            is_minimized,
            is_foreground: hwnd_raw == ctx.fg_hwnd,
        });
        BOOL(1)
    }

    let fg_hwnd = unsafe { GetForegroundWindow().0 as isize };
    let mut ctx = TargetEnumCtx {
        own_pid: unsafe { GetCurrentProcessId() },
        fg_hwnd,
        pid_name_cache: Vec::with_capacity(16),
        out: Vec::with_capacity(24),
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM(&mut ctx as *mut TargetEnumCtx as isize),
        );
    }
    ctx.out
}

/// Finds the deepest (smallest-area) visible child HWND under `phys_pt` inside `win`,
/// falling back to `win.hwnd` itself when no smaller child HWND contains the cursor.
pub fn deepest_child_hwnd_at(win: &DetectedWindow, phys_pt: Point) -> (isize, Rect) {
    win.children_phys
        .iter()
        .copied()
        .filter(|(_, r)| r.contains(phys_pt))
        .min_by(|a, b| {
            (a.1.width * a.1.height)
                .partial_cmp(&(b.1.width * b.1.height))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or((win.hwnd, win.rect_phys))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn z_order_window_chain_merges_uia_and_orders_smallest_first() {
        let windows = vec![
            DetectedWindow {
                hwnd: 101,
                rect_phys: Rect::new(100.0, 100.0, 500.0, 400.0),
                title: "Top Window".into(),
                children_phys: vec![(102, Rect::new(120.0, 150.0, 300.0, 260.0))],
            },
            DetectedWindow {
                hwnd: 202,
                rect_phys: Rect::new(0.0, 0.0, 1200.0, 800.0),
                title: "Background Window".into(),
                children_phys: Vec::new(),
            },
        ];
        let uia = vec![Rect::new(150.0, 180.0, 80.0, 40.0)];

        let chain =
            hit_test_window_chain(&windows, Point::new(180.0, 195.0), Some(&uia)).unwrap();
        assert_eq!(chain.hwnd, 101);
        assert_eq!(chain.title, "Top Window");
        assert_eq!(chain.levels_phys.len(), 3);
        // Level 0 = smallest UIA button (80x40), Level 1 = child panel (300x260), Level 2 = full window (500x400)
        assert_eq!(chain.levels_phys[0].width, 80.0);
        assert_eq!(chain.levels_phys[1].width, 300.0);
        assert_eq!(chain.levels_phys[2].width, 500.0);

        let bg = hit_test_window_chain(&windows, Point::new(800.0, 600.0), None).unwrap();
        assert_eq!(bg.hwnd, 202);
        assert_eq!(bg.levels_phys.len(), 1);
    }
}
