use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tracing::{error, info, warn};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ScreenToClient, UpdateWindow, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, IsWindow, KillTimer, LoadCursorW, LoadIconW,
    LoadImageW, PostMessageW, PostQuitMessage, RegisterClassExW, SendMessageW, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TranslateMessage, WindowFromPoint, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT,
    GWLP_USERDATA, HCURSOR, HICON, HTCAPTION, HTCLIENT, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_CROSS,
    IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENS, IDC_SIZEWE, IDI_APPLICATION, IMAGE_ICON,
    LR_DEFAULTCOLOR, LR_SHARED, MSG,
    SET_WINDOW_POS_FLAGS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWNOACTIVATE, HWND_TOPMOST,
    WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WHEEL_DELTA, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DPICHANGED,
    WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCLBUTTONDOWN, WM_PAINT, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETCURSOR, WM_SETICON, WM_SHOWWINDOW, WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_OVERLAPPEDWINDOW, WS_POPUP,
};
use zui_core::{
    CharEvent, CursorIcon, Event, EventCtx, EventResponse, KeyEvent, MouseButton, MouseEvent,
    MouseEventKind, Point, Size, WheelEvent, WindowCommand,
};
use zui_render::{SurfaceBackend, SurfaceError, WindowConfig};

use crate::{D2DCanvas, DCompSurface};

const WM_MOUSELEAVE: u32 = 0x02A3;

pub fn enable_per_monitor_dpi_v2() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn post_quit() {
    unsafe {
        PostQuitMessage(0);
    }
}

pub fn run_win32_message_loop() {
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

pub trait WindowDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, dpi_scale: f32);
    fn on_event(&mut self, event: &Event, size: Size, ctx: &mut EventCtx) -> EventResponse;

    /// Return `true` to hide the window instead of destroying it on WM_CLOSE (e.g. minimize to tray).
    fn on_close_requested(&mut self) -> bool {
        false
    }

    /// Optional hook for custom Win32 messages (such as `WM_AITIY_TRAY`).
    fn on_custom_message(&mut self, _hwnd: HWND, _msg: u32, _wparam: usize, _lparam: isize) -> bool {
        false
    }

    /// Optional hook for `WM_TIMER` animation ticks. Return `true` to trigger a repaint.
    fn on_timer(&mut self, _hwnd: HWND, _timer_id: usize) -> bool {
        false
    }

    /// Optional hook for `WM_DPICHANGED`. Return `Some(RECT)` to override Windows' suggested
    /// physical bounds (e.g. a 1:1 physical-pixel ruler that keeps its major axis invariant).
    fn on_dpi_changed(&mut self, _hwnd: HWND, _dpi_scale: f32, _suggested: RECT) -> Option<RECT> {
        None
    }
}

struct WindowState {
    surface: DCompSurface,
    delegate: Box<dyn WindowDelegate>,
    current_cursor: CursorIcon,
    pending_high_surrogate: Option<u16>,
    quit_on_destroy: bool,
    topmost: bool,
}

/// Wrapper stored in `GWLP_USERDATA`. Mouse-leave tracking flags live outside
/// `RefCell<WindowState>` so re-entrant `WM_MOUSELEAVE` messages arriving during
/// modal menus/dialogs (`TrackPopupMenu`, etc.) never wedge `tracking_mouse = true`.
struct WindowBox {
    state: RefCell<WindowState>,
    tracking_mouse: Cell<bool>,
    pending_mouse_leave: Cell<bool>,
    pending_resize: Cell<Option<(f32, f32)>>,
    in_dpi_change: Cell<bool>,
}

pub struct Win32Window {
    hwnd: HWND,
    no_activate: bool,
    topmost: bool,
    state: Rc<WindowBox>,
}

impl Win32Window {
    pub fn create(
        config: WindowConfig,
        delegate: Box<dyn WindowDelegate>,
        quit_on_destroy: bool,
    ) -> Result<Self, SurfaceError> {
        enable_per_monitor_dpi_v2();

        unsafe {
            let hinstance = GetModuleHandleW(None)
                .map_err(|e| SurfaceError::Backend(format!("GetModuleHandleW failed: {e}")))?;
            let class_name = HSTRING::from(config.class_name.as_str());
            let title = HSTRING::from(config.title.as_str());

            let app_icon_big = LoadImageW(
                Some(hinstance.into()),
                PCWSTR(1 as *const u16),
                IMAGE_ICON,
                48,
                48,
                LR_DEFAULTCOLOR | LR_SHARED,
            )
            .ok()
            .map(|h| HICON(h.0))
            .or_else(|| LoadIconW(None, IDI_APPLICATION).ok())
            .unwrap_or_default();
            let app_icon_small = LoadImageW(
                Some(hinstance.into()),
                PCWSTR(1 as *const u16),
                IMAGE_ICON,
                16,
                16,
                LR_DEFAULTCOLOR | LR_SHARED,
            )
            .ok()
            .map(|h| HICON(h.0))
            .unwrap_or(app_icon_big);

            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance.into(),
                hIcon: app_icon_big,
                hIconSm: app_icon_small,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);

            let mut ex_style = if config.transparent {
                WS_EX_NOREDIRECTIONBITMAP
            } else {
                Default::default()
            };
            if config.topmost {
                ex_style |= WS_EX_TOPMOST;
            }
            if config.click_through {
                // On Windows 10/11, cross-process click-through requires WS_EX_LAYERED | WS_EX_TRANSPARENT
                // even when WS_EX_NOREDIRECTIONBITMAP (DirectComposition) is set.
                ex_style |= WS_EX_TRANSPARENT | WS_EX_LAYERED;
            }
            if config.no_activate {
                ex_style |= WS_EX_NOACTIVATE;
            }
            if config.tool_window {
                ex_style |= WS_EX_TOOLWINDOW;
            }

            let style = if config.borderless {
                WS_POPUP
            } else {
                WS_OVERLAPPEDWINDOW
            };

            let hwnd = CreateWindowExW(
                ex_style,
                &class_name,
                &title,
                style,
                config.x.unwrap_or(CW_USEDEFAULT),
                config.y.unwrap_or(CW_USEDEFAULT),
                config.width as i32,
                config.height as i32,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
            .map_err(|e| SurfaceError::Backend(format!("CreateWindowExW failed: {e}")))?;

            if !app_icon_big.0.is_null() {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(ICON_BIG as usize)),
                    Some(LPARAM(app_icon_big.0 as isize)),
                );
            }
            if !app_icon_small.0.is_null() {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(ICON_SMALL as usize)),
                    Some(LPARAM(app_icon_small.0 as isize)),
                );
            }

            let dpi = GetDpiForWindow(hwnd);
            let dpi_scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };

            let (phys_w, phys_h, logical_size) = if config.physical_bounds {
                let pw = config.width as i32;
                let ph = config.height as i32;
                (
                    pw,
                    ph,
                    Size::new(config.width as f32 / dpi_scale, config.height as f32 / dpi_scale),
                )
            } else {
                let pw = (config.width as f32 * dpi_scale).round() as i32;
                let ph = (config.height as f32 * dpi_scale).round() as i32;
                (pw, ph, Size::new(config.width as f32, config.height as f32))
            };

            let pos_x = config.x.unwrap_or(220);
            let pos_y = config.y.unwrap_or(140);
            let insert_after = if config.topmost {
                Some(HWND_TOPMOST)
            } else {
                None
            };
            let pos_flags = if config.topmost {
                SWP_NOACTIVATE
            } else {
                SWP_NOZORDER | SWP_NOACTIVATE
            };
            let _ = SetWindowPos(hwnd, insert_after, pos_x, pos_y, phys_w, phys_h, pos_flags);

            let surface = match DCompSurface::new(
                hwnd,
                logical_size,
                dpi_scale,
                !config.initially_visible,
            ) {
                Ok(s) => s,
                Err(e) => {
                    let _ = DestroyWindow(hwnd);
                    return Err(e);
                }
            };

            let state = Rc::new(WindowBox {
                state: RefCell::new(WindowState {
                    surface,
                    delegate,
                    current_cursor: CursorIcon::Default,
                    pending_high_surrogate: None,
                    quit_on_destroy,
                    topmost: config.topmost,
                }),
                tracking_mouse: Cell::new(false),
                pending_mouse_leave: Cell::new(false),
                pending_resize: Cell::new(None),
                in_dpi_change: Cell::new(false),
            });

            let state_ptr = Rc::as_ptr(&state) as isize;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr);

            if config.initially_visible {
                let _ = ShowWindow(
                    hwnd,
                    if config.no_activate {
                        SW_SHOWNOACTIVATE
                    } else {
                        SW_SHOW
                    },
                );
                if config.topmost {
                    let flags = SWP_NOMOVE
                        | SWP_NOSIZE
                        | SWP_SHOWWINDOW
                        | if config.no_activate {
                            SWP_NOACTIVATE
                        } else {
                            SET_WINDOW_POS_FLAGS(0)
                        };
                    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
                }
                if !config.no_activate {
                    force_foreground(hwnd);
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
            }

            info!(
                title = %config.title,
                class = %config.class_name,
                phys_w,
                phys_h,
                dpi_scale,
                "Created Win32 DirectComposition window"
            );

            Ok(Self {
                hwnd,
                no_activate: config.no_activate,
                topmost: config.topmost,
                state,
            })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Explicitly raises this window to the top of the `HWND_TOPMOST` Z-order band.
    pub fn bring_to_topmost(&self) {
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    pub fn show(&self) {
        if let Ok(mut state) = self.state.state.try_borrow_mut() {
            let _ = state.surface.ensure_allocated();
        }
        unsafe {
            let _ = ShowWindow(
                self.hwnd,
                if self.no_activate {
                    SW_SHOWNOACTIVATE
                } else {
                    SW_RESTORE
                },
            );
            if self.topmost {
                let flags = SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_SHOWWINDOW
                    | if self.no_activate {
                        SWP_NOACTIVATE
                    } else {
                        SET_WINDOW_POS_FLAGS(0)
                    };
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            }
            if !self.no_activate {
                force_foreground(self.hwnd);
            }
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Invalidates and immediately pumps `WM_PAINT` synchronously via `UpdateWindow`,
    /// preventing high-frequency posted hook messages from starving overlay redraws.
    pub fn paint_now(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
            let _ = UpdateWindow(self.hwnd);
        }
    }

    pub fn hide(&self) {
        self.state.tracking_mouse.set(false);
        self.state.pending_mouse_leave.set(false);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        if let Ok(mut state) = self.state.state.try_borrow_mut() {
            state.surface.trim();
        }
    }

    pub fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn set_timer(&self, id: usize, interval_ms: u32) {
        unsafe {
            let _ = SetTimer(Some(self.hwnd), id, interval_ms, None);
        }
    }

    pub fn kill_timer(&self, id: usize) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), id);
        }
    }

    /// Excludes (or includes) this window from desktop screen captures (`BitBlt` / DXGI)
    /// while remaining fully visible to the user (Windows 10 2004+ / Windows 11).
    pub fn set_exclude_from_capture(&self, exclude: bool) {
        unsafe {
            let affinity = if exclude {
                WDA_EXCLUDEFROMCAPTURE
            } else {
                WDA_NONE
            };
            let _ = SetWindowDisplayAffinity(self.hwnd, affinity);
        }
    }
}

impl Drop for Win32Window {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
        }
        let _ = &self.state;
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WindowBox;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    // Retain a local Rc guard for the entire duration of `wnd_proc` so re-entrant drops of
    // `Win32Window` inside callbacks or modal loops (`TrackPopupMenu`, `BeginDrag`) can never
    // free `WindowBox` while `wbox` is still live on the stack.
    let wbox: Rc<WindowBox> = unsafe {
        Rc::increment_strong_count(ptr);
        Rc::from_raw(ptr)
    };
    let state_cell = &wbox.state;

    match msg {
        WM_ERASEBKGND => return LRESULT(1),

        WM_PAINT => {
            let mut needs_reinvalidate = false;
            if let Ok(mut state) = state_cell.try_borrow_mut() {
                if let Some((phys_w, phys_h)) = wbox.pending_resize.take() {
                    let cur_dpi = unsafe { GetDpiForWindow(hwnd) };
                    let dpi = if cur_dpi > 0 {
                        cur_dpi as f32 / 96.0
                    } else {
                        state.surface.dpi_scale()
                    };
                    let logical = Size::new(phys_w / dpi, phys_h / dpi);
                    if let Err(e) = state.surface.resize(logical, dpi) {
                        warn!("Deferred surface resize on paint failed: {e}");
                    }
                }
                let size = state.surface.logical_size();
                let dpi = state.surface.dpi_scale();
                let state_ref = &mut *state;
                let res = state_ref
                    .surface
                    .render_frame(|canvas| state_ref.delegate.on_paint(canvas, size, dpi));
                if let Err(SurfaceError::DeviceLost) = res {
                    if let Err(e) = state_ref.surface.recover() {
                        error!("Failed to recover DCompSurface: {e}");
                    } else {
                        needs_reinvalidate = true;
                    }
                } else if let Err(e) = res {
                    warn!("Frame render error: {e}");
                }
            }
            unsafe {
                let _ = ValidateRect(Some(hwnd), None);
                if needs_reinvalidate {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            return LRESULT(0);
        }

        WM_SIZE => {
            if wbox.in_dpi_change.get() {
                return LRESULT(0);
            }
            let phys_w = (lparam.0 & 0xFFFF) as u16 as f32;
            let phys_h = ((lparam.0 >> 16) & 0xFFFF) as u16 as f32;
            if phys_w > 0.0 && phys_h > 0.0 {
                if let Ok(mut state) = state_cell.try_borrow_mut() {
                    wbox.pending_resize.set(None);
                    let dpi = state.surface.dpi_scale();
                    let logical = Size::new(phys_w / dpi, phys_h / dpi);
                    if let Err(e) = state.surface.resize(logical, dpi) {
                        warn!("Surface resize failed: {e}");
                    }
                } else {
                    // Defer surface resize until the outer `state_cell` borrow ends.
                    wbox.pending_resize.set(Some((phys_w, phys_h)));
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            return LRESULT(0);
        }

        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u16 as f32;
            let dpi_scale = if new_dpi > 0.0 { new_dpi / 96.0 } else { 1.0 };
            let suggested = unsafe { *(lparam.0 as *const RECT) };
            let target = if let Ok(mut state) = state_cell.try_borrow_mut() {
                state
                    .delegate
                    .on_dpi_changed(hwnd, dpi_scale, suggested)
                    .unwrap_or(suggested)
            } else {
                suggested
            };
            wbox.in_dpi_change.set(true);
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    target.left,
                    target.top,
                    (target.right - target.left).max(1),
                    (target.bottom - target.top).max(1),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            wbox.in_dpi_change.set(false);
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
            }
            let logical = Size::new(
                (rc.right - rc.left) as f32 / dpi_scale,
                (rc.bottom - rc.top) as f32 / dpi_scale,
            );
            if let Ok(mut state) = state_cell.try_borrow_mut() {
                wbox.pending_resize.set(None);
                let _ = state.surface.resize(logical, dpi_scale);
            } else {
                wbox.pending_resize
                    .set(Some(((rc.right - rc.left) as f32, (rc.bottom - rc.top) as f32)));
            }
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return LRESULT(0);
        }

        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP
        | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MOUSELEAVE | WM_MOUSEWHEEL | WM_KEYDOWN | WM_KEYUP
        | WM_SYSKEYDOWN | WM_SYSKEYUP | WM_CHAR => {
            if msg == WM_MOUSELEAVE {
                // Always clear tracking_mouse even if state_cell is currently borrowed
                // (e.g. during a modal TrackPopupMenu inside WM_RBUTTONUP).
                wbox.tracking_mouse.set(false);
            }

            let mut commands = Vec::new();
            let mut needs_repaint = false;
            let mut handled = false;

            if let Ok(mut state) = state_cell.try_borrow_mut() {
                let dpi = state.surface.dpi_scale();
                let size = state.surface.logical_size();

                if msg == WM_MOUSEMOVE {
                    wbox.pending_mouse_leave.set(false);
                    if !wbox.tracking_mouse.get() {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        unsafe {
                            let _ = TrackMouseEvent(&mut tme);
                        }
                        wbox.tracking_mouse.set(true);
                    }
                }

                let pos = lparam_to_logical_point(lparam, dpi);
                let event = match msg {
                    WM_MOUSEMOVE => Some(Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Move,
                        position: pos,
                    })),
                    WM_MOUSELEAVE => Some(Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Leave,
                        position: Point::new(-1.0, -1.0),
                    })),
                    WM_LBUTTONDOWN => Some(Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        position: pos,
                    })),
                    WM_LBUTTONUP => Some(Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Up(MouseButton::Left),
                        position: pos,
                    })),
                    WM_RBUTTONDOWN => Some(Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Right),
                        position: pos,
                    })),
                    WM_RBUTTONUP => Some(Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Up(MouseButton::Right),
                        position: pos,
                    })),
                    WM_MBUTTONDOWN => Some(Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Middle),
                        position: pos,
                    })),
                    WM_MBUTTONUP => Some(Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Up(MouseButton::Middle),
                        position: pos,
                    })),
                    WM_MOUSEWHEEL => {
                        let delta = ((wparam.0 >> 16) as i16) as f32 / WHEEL_DELTA as f32;
                        let wheel_pos = screen_lparam_to_client_logical_point(hwnd, lparam, dpi);
                        Some(Event::Wheel(WheelEvent {
                            delta_x: 0.0,
                            delta_y: delta,
                            position: wheel_pos,
                        }))
                    }
                    WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => Some(Event::Key(KeyEvent {
                        vk_code: wparam.0 as u32,
                        is_down: msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN,
                        is_repeat: (lparam.0 & (1 << 30)) != 0,
                    })),
                    WM_CHAR => {
                        let unit = wparam.0 as u16;
                        if (0xD800..=0xDBFF).contains(&unit) {
                            state.pending_high_surrogate = Some(unit);
                            None
                        } else if (0xDC00..=0xDFFF).contains(&unit) {
                            state.pending_high_surrogate.take().and_then(|hi| {
                                let cp = 0x10000
                                    + (((hi as u32 - 0xD800) << 10) | (unit as u32 - 0xDC00));
                                char::from_u32(cp).map(|ch| Event::Char(CharEvent { ch }))
                            })
                        } else {
                            state.pending_high_surrogate = None;
                            char::from_u32(unit as u32).map(|ch| Event::Char(CharEvent { ch }))
                        }
                    }
                    _ => None,
                };

                if let Some(ev) = event {
                    let mut ctx = EventCtx::default();
                    let resp = state.delegate.on_event(&ev, size, &mut ctx);
                    handled = resp.handled;
                    needs_repaint = resp.needs_repaint || ctx.needs_repaint;
                    commands = ctx.commands;
                }

                // If WM_MOUSELEAVE arrived while on_event was running a modal loop (e.g. TrackPopupMenu),
                // deliver a synthetic Leave now when the cursor is actually outside this window.
                if wbox.pending_mouse_leave.take() && cursor_is_outside_hwnd(hwnd) {
                    let mut leave_ctx = EventCtx::default();
                    let leave_ev = Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Leave,
                        position: Point::new(-1.0, -1.0),
                    });
                    let leave_resp = state.delegate.on_event(&leave_ev, size, &mut leave_ctx);
                    needs_repaint = needs_repaint || leave_resp.needs_repaint || leave_ctx.needs_repaint;
                    commands.extend(leave_ctx.commands);
                }
            } else if msg == WM_MOUSELEAVE {
                wbox.pending_mouse_leave.set(true);
            }

            for cmd in commands {
                match cmd {
                    WindowCommand::BeginDrag => {
                        let is_topmost = state_cell
                            .try_borrow()
                            .map(|s| s.topmost)
                            .unwrap_or(false);
                        unsafe {
                            let _ = ReleaseCapture();
                            SendMessageW(
                                hwnd,
                                WM_NCLBUTTONDOWN,
                                Some(WPARAM(HTCAPTION as usize)),
                                Some(LPARAM(0)),
                            );
                            if is_topmost {
                                let _ = SetWindowPos(
                                    hwnd,
                                    Some(HWND_TOPMOST),
                                    0,
                                    0,
                                    0,
                                    0,
                                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                                );
                            }
                        }
                    }
                    WindowCommand::Minimize => unsafe {
                        let _ = ShowWindow(hwnd, SW_MINIMIZE);
                    },
                    WindowCommand::Close => unsafe {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    },
                    WindowCommand::SetCursor(cursor) => {
                        let changed = state_cell
                            .try_borrow_mut()
                            .map(|mut state| {
                                let diff = state.current_cursor != cursor;
                                state.current_cursor = cursor;
                                diff
                            })
                            .unwrap_or(true);
                        if changed {
                            apply_cursor(cursor);
                        }
                    }
                    WindowCommand::ResizePhysical(w, h) => {
                        let is_topmost = state_cell
                            .try_borrow()
                            .map(|s| s.topmost)
                            .unwrap_or(false);
                        unsafe {
                            let _ = SetWindowPos(
                                hwnd,
                                if is_topmost { Some(HWND_TOPMOST) } else { None },
                                0,
                                0,
                                w as i32,
                                h as i32,
                                if is_topmost {
                                    SWP_NOMOVE | SWP_NOACTIVATE
                                } else {
                                    SWP_NOZORDER | SWP_NOMOVE
                                },
                            );
                        }
                    }
                    WindowCommand::SetBoundsPhysical {
                        x,
                        y,
                        width,
                        height,
                    } => {
                        let is_topmost = state_cell
                            .try_borrow()
                            .map(|s| s.topmost)
                            .unwrap_or(false);
                        unsafe {
                            let _ = SetWindowPos(
                                hwnd,
                                if is_topmost { Some(HWND_TOPMOST) } else { None },
                                x,
                                y,
                                width.max(1) as i32,
                                height.max(1) as i32,
                                if is_topmost {
                                    SWP_NOACTIVATE
                                } else {
                                    SWP_NOZORDER | SWP_NOACTIVATE
                                },
                            );
                        }
                    }
                }
            }

            if wbox.pending_resize.get().is_some() {
                if let Ok(mut state) = state_cell.try_borrow_mut() {
                    if let Some((phys_w, phys_h)) = wbox.pending_resize.take() {
                        let cur_dpi = unsafe { GetDpiForWindow(hwnd) };
                        let dpi = if cur_dpi > 0 {
                            cur_dpi as f32 / 96.0
                        } else {
                            state.surface.dpi_scale()
                        };
                        let logical = Size::new(phys_w / dpi, phys_h / dpi);
                        if let Err(e) = state.surface.resize(logical, dpi) {
                            warn!("Deferred surface resize failed: {e}");
                        }
                        needs_repaint = true;
                    }
                }
            }

            if needs_repaint {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            if (msg == WM_SYSKEYDOWN || msg == WM_SYSKEYUP) && !handled {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            return LRESULT(0);
        }

        WM_SETCURSOR => {
            let hit_test = (lparam.0 & 0xFFFF) as u32;
            if hit_test == HTCLIENT {
                let cursor = state_cell
                    .try_borrow()
                    .map(|s| s.current_cursor)
                    .unwrap_or(CursorIcon::Default);
                apply_cursor(cursor);
                return LRESULT(1);
            }
        }

        WM_TIMER => {
            let repaint = state_cell
                .try_borrow_mut()
                .map(|mut s| s.delegate.on_timer(hwnd, wparam.0))
                .unwrap_or(false);
            if repaint {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            return LRESULT(0);
        }

        WM_SHOWWINDOW => {
            // Never call DXGI ResizeBuffers synchronously inside WM_SHOWWINDOW.
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }

        WM_CLOSE => {
            let hide_instead = state_cell
                .try_borrow_mut()
                .map(|mut s| s.delegate.on_close_requested())
                .unwrap_or(false);
            if hide_instead {
                wbox.tracking_mouse.set(false);
                wbox.pending_mouse_leave.set(false);
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                if let Ok(mut s) = state_cell.try_borrow_mut() {
                    s.surface.trim();
                }
                return LRESULT(0);
            }
        }

        WM_DESTROY => {
            let quit = if let Ok(mut s) = state_cell.try_borrow_mut() {
                s.surface.trim();
                s.quit_on_destroy
            } else {
                state_cell
                    .try_borrow()
                    .map(|s| s.quit_on_destroy)
                    .unwrap_or(true)
            };
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                if quit {
                    PostQuitMessage(0);
                }
            }
            return LRESULT(0);
        }

        _ => {
            let mut needs_repaint = false;
            let handled = if let Ok(mut s) = state_cell.try_borrow_mut() {
                let h = s.delegate.on_custom_message(hwnd, msg, wparam.0, lparam.0);
                if wbox.pending_mouse_leave.take() && cursor_is_outside_hwnd(hwnd) {
                    let size = s.surface.logical_size();
                    let mut leave_ctx = EventCtx::default();
                    let leave_ev = Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Leave,
                        position: Point::new(-1.0, -1.0),
                    });
                    let leave_resp = s.delegate.on_event(&leave_ev, size, &mut leave_ctx);
                    needs_repaint = leave_resp.needs_repaint || leave_ctx.needs_repaint;
                }
                h
            } else {
                false
            };
            if needs_repaint {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            if handled {
                return LRESULT(0);
            }
        }
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn cursor_is_outside_hwnd(hwnd: HWND) -> bool {
    unsafe {
        let mut pt = POINT::default();
        let mut rc = RECT::default();
        if GetCursorPos(&mut pt).is_err() || GetWindowRect(hwnd, &mut rc).is_err() {
            return true;
        }
        let in_rect = pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom;
        !in_rect || WindowFromPoint(pt) != hwnd
    }
}

/// Reliably activates `hwnd` and grants keyboard focus even when triggered from a background
/// hotkey, mouse gesture, or tray menu where Windows foreground-lock would ignore plain
/// `SetForegroundWindow`.
unsafe fn force_foreground(hwnd: HWND) {
    unsafe {
        let fg = GetForegroundWindow();
        if fg == hwnd {
            let _ = SetFocus(Some(hwnd));
            return;
        }
        let fg_tid = if !fg.0.is_null() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let cur_tid = GetCurrentThreadId();
        let attached = fg_tid != 0
            && fg_tid != cur_tid
            && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        if attached {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
    }
}

fn lparam_to_logical_point(lparam: LPARAM, dpi_scale: f32) -> Point {
    let x = (lparam.0 & 0xFFFF) as i16 as f32 / dpi_scale;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / dpi_scale;
    Point::new(x, y)
}

fn screen_lparam_to_client_logical_point(hwnd: HWND, lparam: LPARAM, dpi_scale: f32) -> Point {
    let mut pt = POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    };
    unsafe {
        let _ = ScreenToClient(hwnd, &mut pt);
    }
    Point::new(pt.x as f32 / dpi_scale, pt.y as f32 / dpi_scale)
}

fn apply_cursor(cursor: CursorIcon) {
    if cursor == CursorIcon::None {
        unsafe {
            SetCursor(None);
        }
        return;
    }
    thread_local! {
        static CURSOR_CACHE: RefCell<[Option<HCURSOR>; 7]> = const { RefCell::new([None; 7]) };
    }
    let (idx, res) = match cursor {
        CursorIcon::Default => (0, IDC_ARROW),
        CursorIcon::Pointer => (1, IDC_HAND),
        CursorIcon::Text => (2, IDC_IBEAM),
        CursorIcon::Move => (3, IDC_SIZEALL),
        CursorIcon::Crosshair => (4, IDC_CROSS),
        CursorIcon::ResizeEw => (5, IDC_SIZEWE),
        CursorIcon::ResizeNs => (6, IDC_SIZENS),
        CursorIcon::None => unreachable!(),
    };
    let cached = CURSOR_CACHE.with(|c| {
        let mut arr = c.borrow_mut();
        if let Some(h) = arr[idx] {
            return Some(h);
        }
        let loaded = unsafe { LoadCursorW(None, res).ok() };
        arr[idx] = loaded;
        loaded
    });
    if let Some(hcursor) = cached {
        unsafe {
            SetCursor(Some(hcursor));
        }
    }
}
