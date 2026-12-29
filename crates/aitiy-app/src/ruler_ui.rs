use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aitiy_config::{RulerConfig, RulerOrientation, RulerUnit, RulerZeroOrigin};
use aitiy_platform_win32::{
    show_ruler_context_menu, HookSharedFlags, RulerMenuCommand, RulerZeroMenuMode,
};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForSystem, GetDpiForWindow, MDT_EFFECTIVE_DPI, MDT_RAW_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
};
use zui_backend_win32::{D2DCanvas, Win32Window, WindowDelegate};
use zui_core::{
    Color, CornerRadius, CursorIcon, Event, EventCtx, EventResponse, KeyEvent, MouseButton,
    MouseEventKind, Point, Rect, Size, WheelEvent, WindowCommand,
};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextStyle, WindowConfig};

const WM_CAPTURECHANGED: u32 = 0x0215;
const WM_EXITSIZEMOVE: u32 = 0x0232;

const VK_SHIFT: i32 = 0x10;
const VK_CONTROL: i32 = 0x11;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_0: u32 = 0x30;
const VK_R: u32 = 0x52;
const VK_U: u32 = 0x55;
const VK_NUMPAD0: u32 = 0x60;

pub const RULER_MIN_LEN_PX: u32 = 260;
pub const RULER_MAX_LEN_PX: u32 = 3840;
pub const RULER_CM_SCALE_MIN: f32 = 0.50;
pub const RULER_CM_SCALE_MAX: f32 = 2.00;
const CM_PER_INCH: f32 = 2.54;
const RULER_BREADTH_H_DIP: f32 = 84.0;
const RULER_BREADTH_V_DIP: f32 = 88.0;
const EDGE_GRAB_DIP: f32 = 12.0;

/// Stepper deltas for fine-tuning custom zero-tick offset in the Control Center tab.
pub const RULER_ZERO_STEP_DELTAS: [i32; 6] = [-50, -10, -1, 1, 10, 50];
const RULER_ZERO_STEP_LABELS: [&str; 6] = ["-50", "-10", "-1", "+1", "+10", "+50"];

/// Calibration step deltas in the Control Center tab (`None` = reset to 100%).
const RULER_CM_CALIB_STEPS: [(Option<f32>, &str); 5] = [
    (Some(-0.05), "-5%"),
    (Some(-0.01), "-1%"),
    (None, "重置"),
    (Some(0.01), "+1%"),
    (Some(0.05), "+5%"),
];

/// Length preset buttons in pixel mode (`None` = fit current work area).
pub const RULER_LENGTH_PRESETS: [(Option<u32>, &str); 4] = [
    (Some(480), "480 px"),
    (Some(720), "720 px"),
    (Some(1080), "1080 px"),
    (None, "适配满屏"),
];

/// Length preset buttons in centimeter mode (`None` = fit current work area).
pub const RULER_CM_LENGTH_PRESETS: [(Option<f32>, &str); 4] = [
    (Some(10.0), "10 cm"),
    (Some(15.0), "15 cm"),
    (Some(20.0), "20 cm"),
    (None, "适配满屏"),
];

pub enum RulerHostAction {
    ConfigChanged(RulerConfig),
    OpenSettingsTab,
    CloseRequested,
    /// Emitted right after the modal right-click popup menu exits so deferred GC can run safely.
    MenuClosed,
}

pub struct RulerSharedState {
    pub config: RulerConfig,
    pub dark_mode: bool,
    /// True while `TrackPopupMenu`'s modal loop is active inside `RulerWindowDelegate::on_event`.
    /// Host GC must defer dropping the ruler `Win32Window` until this becomes `false`.
    pub menu_open: bool,
    /// Last orientation actually applied to the physical window, avoiding aspect-ratio guessing
    /// (e.g. 260px vertical ruler at 300% DPI is 264×260 where width > height).
    pub applied_orientation: RulerOrientation,
}

impl RulerSharedState {
    pub fn new(config: RulerConfig, dark_mode: bool) -> Self {
        let applied_orientation = config.orientation;
        Self {
            config,
            dark_mode,
            menu_open: false,
            applied_orientation,
        }
    }
}

/// Resolves the physical pixel index of the `0`-tick within `0..total_px`,
/// used consistently by both painting and interactive drag-resizing.
pub fn resolved_zero_px(zero_origin: RulerZeroOrigin, total_px: i32) -> i32 {
    let max_idx = (total_px - 1).max(0);
    zero_origin.resolved_px(total_px).min(max_idx)
}

/// Computes the physical pixel width of the blank margin before the `0`-tick when enabled
/// (5 mm in cm mode, 20 px in pixel mode).
pub fn zero_lead_padding_px(unit: RulerUnit, cm_px: f32, enabled: bool) -> i32 {
    if !enabled {
        return 0;
    }
    match unit {
        RulerUnit::Cm => (cm_px * 0.5).round().clamp(12.0, 48.0) as i32,
        RulerUnit::Px => 20,
    }
}

/// Resolves the `0`-tick pixel index taking optional front lead padding into account.
pub fn resolved_zero_px_with_padding(
    zero_origin: RulerZeroOrigin,
    total_px: i32,
    lead_px: i32,
) -> i32 {
    let max_idx = (total_px - 1).max(0);
    let pad = lead_px.clamp(0, (max_idx / 4).max(0));
    match zero_origin {
        RulerZeroOrigin::Start => pad,
        RulerZeroOrigin::End => (max_idx - pad).max(0),
        RulerZeroOrigin::Center | RulerZeroOrigin::Custom(_) => {
            resolved_zero_px(zero_origin, total_px)
        }
    }
}

/// Returns `true` when `px` falls in the tick-free blank zone before `0`.
/// Only `Start` and `End` origins have a single-sided front lead margin; `Center` and `Custom`
/// stay bidirectional so setting a custom zero never blanks out half the ruler.
pub fn is_in_lead_blank_zone(
    zero_origin: RulerZeroOrigin,
    px: i32,
    zero_px: i32,
    enabled: bool,
) -> bool {
    if !enabled {
        return false;
    }
    match zero_origin {
        RulerZeroOrigin::Start => px < zero_px,
        RulerZeroOrigin::End => px > zero_px,
        RulerZeroOrigin::Center | RulerZeroOrigin::Custom(_) => false,
    }
}

/// Computes physical window `(width, height)` for the ruler at `dpi_scale` so the major axis
/// equals `length_px` in exact 1:1 physical screen pixels.
pub fn ruler_physical_dims(cfg: &RulerConfig, dpi_scale: f32) -> (i32, i32) {
    let len = cfg.length_px.clamp(RULER_MIN_LEN_PX, RULER_MAX_LEN_PX) as i32;
    let scale = dpi_scale.max(0.5);
    match cfg.orientation {
        RulerOrientation::Horizontal => (len, (RULER_BREADTH_H_DIP * scale).round().max(1.0) as i32),
        RulerOrientation::Vertical => ((RULER_BREADTH_V_DIP * scale).round().max(1.0) as i32, len),
    }
}

/// Chooses the numeric tick label stride in physical pixels so adjacent labels never overlap
/// at high DPI scaling (e.g. 150%, 200%, 300%).
pub fn label_stride_px(dpi_scale: f32, orient: RulerOrientation) -> i32 {
    let scale = dpi_scale.max(0.5);
    match orient {
        RulerOrientation::Horizontal => {
            if 50.0 / scale >= 34.0 {
                50
            } else if 100.0 / scale >= 34.0 {
                100
            } else {
                200
            }
        }
        RulerOrientation::Vertical => {
            if 50.0 / scale >= 18.0 {
                50
            } else {
                100
            }
        }
    }
}

/// Converts physical monitor DPI + user calibration factor into physical pixels per centimeter.
pub fn px_per_cm(raw_dpi: f32, cm_scale_factor: f32) -> f32 {
    let dpi = if raw_dpi.is_finite() {
        raw_dpi.max(36.0)
    } else {
        96.0
    };
    let factor = if cm_scale_factor.is_finite() {
        cm_scale_factor
    } else {
        1.0
    }
    .clamp(RULER_CM_SCALE_MIN, RULER_CM_SCALE_MAX);
    (dpi / CM_PER_INCH) * factor
}

/// Queries the real physical DPI (`MDT_RAW_DPI`) for `hmon` along `orient`,
/// falling back to `MDT_EFFECTIVE_DPI` and then system DPI if EDID metadata is unavailable.
fn raw_dpi_for_monitor(hmon: HMONITOR, orient: RulerOrientation) -> f32 {
    unsafe {
        let mut rx = 0u32;
        let mut ry = 0u32;
        if GetDpiForMonitor(hmon, MDT_RAW_DPI, &mut rx, &mut ry).is_ok() {
            let v = match orient {
                RulerOrientation::Horizontal => rx,
                RulerOrientation::Vertical => ry,
            };
            if v >= 36 {
                return v as f32;
            }
        }
        let mut ex = 0u32;
        let mut ey = 0u32;
        if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut ex, &mut ey).is_ok() {
            let v = match orient {
                RulerOrientation::Horizontal => ex,
                RulerOrientation::Vertical => ey,
            };
            if v >= 36 {
                return v as f32;
            }
        }
        let sys = GetDpiForSystem();
        if sys >= 36 {
            sys as f32
        } else {
            96.0
        }
    }
}

fn raw_dpi_for_point_or_primary(pos: Option<(i32, i32)>, orient: RulerOrientation) -> f32 {
    let hmon = unsafe {
        if let Some((x, y)) = pos {
            MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
        }
    };
    raw_dpi_for_monitor(hmon, orient)
}

/// Resolves the `(raw_dpi_x, raw_dpi_y)` pair for the monitor containing `(x, y)`.
fn raw_dpi_pair_for_point(x: i32, y: i32) -> (f32, f32) {
    let hmon = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
    (
        raw_dpi_for_monitor(hmon, RulerOrientation::Horizontal),
        raw_dpi_for_monitor(hmon, RulerOrientation::Vertical),
    )
}

fn raw_dpi_pair_for_hwnd(hwnd: HWND) -> (f32, f32) {
    let hmon = unsafe {
        if hwnd.0.is_null() {
            MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
        } else {
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)
        }
    };
    (
        raw_dpi_for_monitor(hmon, RulerOrientation::Horizontal),
        raw_dpi_for_monitor(hmon, RulerOrientation::Vertical),
    )
}

/// Returns the monitor work area for `hwnd`, falling back to `fallback`.
fn monitor_work_area_for(hwnd: HWND, fallback: Rect) -> RECT {
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return mi.rcWork;
        }
    }
    rect_to_win32(fallback)
}

/// Resolves the target monitor's work area and effective DPI scale for a saved position
/// (or system DPI + `fallback` work area when no position is saved).
fn monitor_work_area_and_dpi_for_point(pos: Option<(i32, i32)>, fallback: Rect) -> (RECT, f32) {
    let sys_scale = unsafe {
        let dpi = GetDpiForSystem();
        if dpi == 0 {
            1.0
        } else {
            (dpi as f32 / 96.0).max(0.5)
        }
    };
    let Some((px, py)) = pos else {
        return (rect_to_win32(fallback), sys_scale);
    };
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: px, y: py }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let wa = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            rect_to_win32(fallback)
        };
        let mut dpi_x = 0u32;
        let mut dpi_y = 0u32;
        let scale = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_x > 0
        {
            (dpi_x as f32 / 96.0).max(0.5)
        } else {
            sys_scale
        };
        (wa, scale)
    }
}

fn rect_to_win32(r: Rect) -> RECT {
    RECT {
        left: r.x as i32,
        top: r.y as i32,
        right: r.right() as i32,
        bottom: r.bottom() as i32,
    }
}

/// Computes anchored `(new_start, new_len)` along the major axis when resizing from
/// `(old_start, old_len)` to `target_len`, keeping the `0`-tick fixed at its screen coordinate
/// so lengthening/shortening ONLY changes the maximum tick.
pub fn anchored_resize_span(
    old_start: i32,
    old_len: i32,
    target_len: i32,
    zero_origin: RulerZeroOrigin,
    min_bound: i32,
    max_bound: i32,
) -> (i32, i32) {
    let max_span = (max_bound - min_bound).max(RULER_MIN_LEN_PX as i32);
    let len = target_len.clamp(RULER_MIN_LEN_PX as i32, max_span.min(RULER_MAX_LEN_PX as i32));
    let raw_start = match zero_origin {
        RulerZeroOrigin::Start | RulerZeroOrigin::Custom(_) => old_start,
        RulerZeroOrigin::End => old_start + old_len - len,
        RulerZeroOrigin::Center => old_start + (old_len - len) / 2,
    };
    let max_start = (max_bound - len).max(min_bound);
    (raw_start.clamp(min_bound, max_start), len)
}

/// Shared anchored window-bounds computation used by both `sync_active_ruler_window`
/// and `RulerWindowDelegate::apply_config_resize`.
/// Returns `(x, y, w, h, applied_length_px)`.
pub fn compute_anchored_window_bounds(
    cur: Option<RECT>,
    prev_orient: Option<RulerOrientation>,
    cfg: &RulerConfig,
    dims: (i32, i32),
    wa: RECT,
) -> (i32, i32, i32, i32, u32) {
    let (mut pw, mut ph) = dims;
    let same_orient = prev_orient == Some(cfg.orientation);

    let (nx, ny) = if let Some(cur) = cur {
        if cfg.pos_x.is_some() && cfg.pos_y.is_some() {
            let cur_w = cur.right - cur.left;
            let cur_h = cur.bottom - cur.top;
            if same_orient && (cur_w != pw || cur_h != ph) {
                match cfg.orientation {
                    RulerOrientation::Horizontal => {
                        let (ax, clamped_w) = anchored_resize_span(
                            cur.left,
                            cur_w,
                            pw,
                            cfg.zero_origin,
                            wa.left,
                            wa.right,
                        );
                        pw = clamped_w;
                        let max_y = (wa.bottom - ph).max(wa.top);
                        (ax, cur.top.clamp(wa.top, max_y))
                    }
                    RulerOrientation::Vertical => {
                        let (ay, clamped_h) = anchored_resize_span(
                            cur.top,
                            cur_h,
                            ph,
                            cfg.zero_origin,
                            wa.top,
                            wa.bottom,
                        );
                        ph = clamped_h;
                        let max_x = (wa.right - pw).max(wa.left);
                        (cur.left.clamp(wa.left, max_x), ay)
                    }
                }
            } else {
                let max_x = (wa.right - pw).max(wa.left);
                let max_y = (wa.bottom - ph).max(wa.top);
                (
                    cfg.pos_x.unwrap_or(cur.left).clamp(wa.left, max_x),
                    cfg.pos_y.unwrap_or(cur.top).clamp(wa.top, max_y),
                )
            }
        } else {
            let max_x = (wa.right - pw).max(wa.left);
            let max_y = (wa.bottom - ph).max(wa.top);
            let target_x = cfg
                .pos_x
                .unwrap_or_else(|| wa.left + (wa.right - wa.left - pw) / 2);
            let target_y = cfg
                .pos_y
                .unwrap_or_else(|| wa.top + (wa.bottom - wa.top - ph) / 2);
            (target_x.clamp(wa.left, max_x), target_y.clamp(wa.top, max_y))
        }
    } else {
        let max_x = (wa.right - pw).max(wa.left);
        let max_y = (wa.bottom - ph).max(wa.top);
        let target_x = cfg
            .pos_x
            .unwrap_or_else(|| wa.left + (wa.right - wa.left - pw) / 2);
        let target_y = cfg
            .pos_y
            .unwrap_or_else(|| wa.top + (wa.bottom - wa.top - ph) / 2);
        (target_x.clamp(wa.left, max_x), target_y.clamp(wa.top, max_y))
    };

    let applied_len = match cfg.orientation {
        RulerOrientation::Horizontal => pw.max(RULER_MIN_LEN_PX as i32) as u32,
        RulerOrientation::Vertical => ph.max(RULER_MIN_LEN_PX as i32) as u32,
    };
    (nx, ny, pw, ph, applied_len)
}

/// Synchronizes an active floating ruler window's physical size, position, and repaint.
/// Returns `Some((x, y, applied_len))` if the window moved or its clamped length changed.
pub fn sync_active_ruler_window(
    win: &Win32Window,
    state: &Rc<RefCell<RulerSharedState>>,
    cfg: &RulerConfig,
    work_area: Rect,
) -> Option<(i32, i32, u32)> {
    let hwnd = win.hwnd();
    let prev_orient = state.borrow().applied_orientation;
    let mut changed = None;
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
        let dims = ruler_physical_dims(cfg, scale);
        let wa = monitor_work_area_for(hwnd, work_area);

        let mut cur = RECT::default();
        let cur_opt = if GetWindowRect(hwnd, &mut cur).is_ok() {
            Some(cur)
        } else {
            None
        };
        let (nx, ny, pw, ph, applied_len) =
            compute_anchored_window_bounds(cur_opt, Some(prev_orient), cfg, dims, wa);

        let _ = SetWindowPos(hwnd, None, nx, ny, pw, ph, SWP_NOZORDER | SWP_NOACTIVATE);
        state.borrow_mut().applied_orientation = cfg.orientation;
        let moved = cur_opt.is_none_or(|c| nx != c.left || ny != c.top);
        if moved || applied_len != cfg.length_px {
            changed = Some((nx, ny, applied_len));
        }
    }
    win.invalidate();
    changed
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeEdge {
    Start,
    End,
}

struct ActiveResize {
    edge: ResizeEdge,
    start_cursor_phys: (i32, i32),
    start_rect: RECT,
    start_zero_screen: i32,
    work_area: RECT,
    last_bounds: (i32, i32, i32, i32),
    last_resize_at: Instant,
}

/// Returns whether `edge` is an active resize handle for `zero_origin`.
pub fn edge_resizable(zero_origin: RulerZeroOrigin, edge: ResizeEdge) -> bool {
    match zero_origin {
        // 0 at Start -> only the End (max-tick) edge resizes
        RulerZeroOrigin::Start => edge == ResizeEdge::End,
        // 0 at End -> only the Start (max-tick) edge resizes
        RulerZeroOrigin::End => edge == ResizeEdge::Start,
        // 0 at Center or Custom -> either outer edge resizes while anchoring 0 in place
        RulerZeroOrigin::Center | RulerZeroOrigin::Custom(_) => true,
    }
}

/// Pure 1D drag-resize computation along the major axis.
/// Keeps the `0`-tick anchored on screen, respects `[min_bound, max_bound]` work-area limits,
/// and prevents shrinking past a `Custom` zero anchor.
/// Returns `(new_start, new_len, next_custom_zero)`.
pub fn drag_resize_span(
    start: i32,
    end: i32,
    delta: i32,
    zero_screen: i32,
    zero_origin: RulerZeroOrigin,
    edge: ResizeEdge,
    min_bound: i32,
    max_bound: i32,
) -> (i32, i32, Option<i32>) {
    let min_l = RULER_MIN_LEN_PX as i32;
    let max_total = (max_bound - min_bound).clamp(min_l, RULER_MAX_LEN_PX as i32);
    let orig_len = (end - start).max(min_l);

    match (zero_origin, edge) {
        (RulerZeroOrigin::Center, edge) => {
            let center = zero_screen;
            let old_half = orig_len / 2;
            let delta_half = if edge == ResizeEdge::End { delta } else { -delta };
            let max_half = (center - min_bound)
                .min(max_bound - center)
                .min(max_total / 2)
                .max(min_l / 2);
            let half = (old_half + delta_half).clamp(min_l / 2, max_half);
            let len = (half * 2).clamp(min_l, max_total);
            let new_start = (center - len / 2).clamp(min_bound, (max_bound - len).max(min_bound));
            (new_start, len, None)
        }
        (_, ResizeEdge::End) => {
            let max_avail = (max_bound - start).min(max_total).max(min_l);
            let min_guard = if matches!(zero_origin, RulerZeroOrigin::Custom(_)) {
                min_l.max(zero_screen - start + 1).min(max_avail)
            } else {
                min_l
            };
            let len = (orig_len + delta).clamp(min_guard, max_avail);
            (start, len, None)
        }
        (_, ResizeEdge::Start) => {
            let max_avail = (end - min_bound).min(max_total).max(min_l);
            let min_guard = if matches!(zero_origin, RulerZeroOrigin::Custom(_)) {
                min_l.max(end - zero_screen).min(max_avail)
            } else {
                min_l
            };
            let len = (orig_len - delta).clamp(min_guard, max_avail);
            let new_start = end - len;
            let next_cz = if matches!(zero_origin, RulerZeroOrigin::Custom(_)) {
                Some((zero_screen - new_start).clamp(0, (len - 1).max(0)))
            } else {
                None
            };
            (new_start, len, next_cz)
        }
    }
}

struct RulerControlRects {
    btn_orient: Rect,
    btn_unit: Rect,
    btn_zero: Rect,
    btn_close: Rect,
    start_edge: Rect,
    end_edge: Rect,
    compact: bool,
}

fn build_ruler_controls(size: Size, orient: RulerOrientation) -> RulerControlRects {
    match orient {
        RulerOrientation::Horizontal => {
            let start_edge = Rect::new(0.0, 0.0, EDGE_GRAB_DIP, size.height);
            let end_edge = Rect::new(
                (size.width - EDGE_GRAB_DIP).max(0.0),
                0.0,
                EDGE_GRAB_DIP,
                size.height,
            );
            // Place compact controls in the lower center band so top tick labels remain unobstructed.
            let cy = (size.height - 20.0 - 22.0).max(34.0);
            let safe_left = EDGE_GRAB_DIP + 2.0;
            let avail_w = (size.width - safe_left * 2.0).max(0.0);

            if avail_w >= 180.0 {
                let total_w = 40.0 + 5.0 + 34.0 + 5.0 + 66.0 + 5.0 + 24.0;
                let sx = ((size.width - total_w) * 0.5).max(safe_left);
                let btn_orient = Rect::new(sx, cy, 40.0, 22.0);
                let btn_unit = Rect::new(btn_orient.right() + 5.0, cy, 34.0, 22.0);
                let btn_zero = Rect::new(btn_unit.right() + 5.0, cy, 66.0, 22.0);
                let btn_close = Rect::new(btn_zero.right() + 5.0, cy, 24.0, 22.0);
                RulerControlRects {
                    btn_orient,
                    btn_unit,
                    btn_zero,
                    btn_close,
                    start_edge,
                    end_edge,
                    compact: false,
                }
            } else if avail_w >= 104.0 {
                let total_w = 34.0 + 4.0 + 42.0 + 4.0 + 20.0;
                let sx = ((size.width - total_w) * 0.5).max(safe_left);
                let btn_orient = Rect::new(sx, cy, 34.0, 20.0);
                let btn_zero = Rect::new(btn_orient.right() + 4.0, cy, 42.0, 20.0);
                let btn_close = Rect::new(btn_zero.right() + 4.0, cy, 20.0, 20.0);
                RulerControlRects {
                    btn_orient,
                    btn_unit: Rect::ZERO,
                    btn_zero,
                    btn_close,
                    start_edge,
                    end_edge,
                    compact: true,
                }
            } else {
                let cw = 22.0f32.min(avail_w.max(16.0));
                let sx = ((size.width - cw) * 0.5).max(safe_left);
                RulerControlRects {
                    btn_orient: Rect::ZERO,
                    btn_unit: Rect::ZERO,
                    btn_zero: Rect::ZERO,
                    btn_close: Rect::new(sx, cy, cw, 20.0),
                    start_edge,
                    end_edge,
                    compact: true,
                }
            }
        }
        RulerOrientation::Vertical => {
            let start_edge = Rect::new(0.0, 0.0, size.width, EDGE_GRAB_DIP);
            let end_edge = Rect::new(
                0.0,
                (size.height - EDGE_GRAB_DIP).max(0.0),
                size.width,
                EDGE_GRAB_DIP,
            );
            let safe_top = EDGE_GRAB_DIP + 2.0;
            let avail_h = (size.height - safe_top * 2.0).max(0.0);
            let cx = (size.width - 42.0) * 0.5;

            if avail_h >= 106.0 {
                let total_h = 22.0 * 4.0 + 6.0 * 3.0;
                let sy = ((size.height - total_h) * 0.5).max(safe_top);
                let btn_orient = Rect::new(cx, sy, 42.0, 22.0);
                let btn_unit = Rect::new(cx, btn_orient.bottom() + 6.0, 42.0, 22.0);
                let btn_zero = Rect::new(cx, btn_unit.bottom() + 6.0, 42.0, 22.0);
                let btn_close = Rect::new(cx, btn_zero.bottom() + 6.0, 42.0, 22.0);
                RulerControlRects {
                    btn_orient,
                    btn_unit,
                    btn_zero,
                    btn_close,
                    start_edge,
                    end_edge,
                    compact: false,
                }
            } else if avail_h >= 78.0 {
                let total_h = 22.0 * 3.0 + 6.0 * 2.0;
                let sy = ((size.height - total_h) * 0.5).max(safe_top);
                let btn_orient = Rect::new(cx, sy, 42.0, 22.0);
                let btn_zero = Rect::new(cx, btn_orient.bottom() + 6.0, 42.0, 22.0);
                let btn_close = Rect::new(cx, btn_zero.bottom() + 6.0, 42.0, 22.0);
                RulerControlRects {
                    btn_orient,
                    btn_unit: Rect::ZERO,
                    btn_zero,
                    btn_close,
                    start_edge,
                    end_edge,
                    compact: true,
                }
            } else {
                let ch = 22.0f32.min(avail_h.max(16.0));
                let sy = ((size.height - ch) * 0.5).max(safe_top);
                RulerControlRects {
                    btn_orient: Rect::ZERO,
                    btn_unit: Rect::ZERO,
                    btn_zero: Rect::ZERO,
                    btn_close: Rect::new(cx, sy, 42.0, ch),
                    start_edge,
                    end_edge,
                    compact: true,
                }
            }
        }
    }
}

fn rect_hit(r: Rect, p: Point) -> bool {
    r.width > 0.0 && r.height > 0.0 && r.contains(p)
}

fn major_of_size(size: Size, orient: RulerOrientation) -> f32 {
    match orient {
        RulerOrientation::Horizontal => size.width,
        RulerOrientation::Vertical => size.height,
    }
}

fn minor_of_size(size: Size, orient: RulerOrientation) -> f32 {
    match orient {
        RulerOrientation::Horizontal => size.height,
        RulerOrientation::Vertical => size.width,
    }
}

fn major_of_point(p: Point, orient: RulerOrientation) -> f32 {
    match orient {
        RulerOrientation::Horizontal => p.x,
        RulerOrientation::Vertical => p.y,
    }
}

fn axis_point(major: f32, minor: f32, orient: RulerOrientation) -> Point {
    match orient {
        RulerOrientation::Horizontal => Point::new(major, minor),
        RulerOrientation::Vertical => Point::new(minor, major),
    }
}

struct RulerPalette {
    bg: Color,
    border: Color,
    tick_major: Color,
    tick_minor: Color,
    tick_micro: Color,
    text_col: Color,
    pill_bg: Color,
    pill_border: Color,
    zero_col: Color,
    accent: Color,
}

impl RulerPalette {
    fn for_theme(dark: bool, alpha: f32) -> Self {
        let (bg, border, tick_major, tick_minor, tick_micro, text_col, pill_bg, pill_border) =
            if dark {
                (
                    Color::from_hex(0x0B1120).with_alpha(alpha),
                    Color::from_hex(0x38BDF8).with_alpha(0.55),
                    Color::from_hex(0xF1F5F9).with_alpha(0.92),
                    Color::from_hex(0xCBD5E1).with_alpha(0.68),
                    Color::from_hex(0x94A3B8).with_alpha(0.36),
                    Color::from_hex(0xE2E8F0),
                    Color::from_hex(0x1E293B).with_alpha(0.92),
                    Color::from_hex(0x475569).with_alpha(0.75),
                )
            } else {
                (
                    Color::from_hex(0xF8FAFC).with_alpha(alpha),
                    Color::from_hex(0x0284C7).with_alpha(0.50),
                    Color::from_hex(0x0F172A).with_alpha(0.90),
                    Color::from_hex(0x334155).with_alpha(0.62),
                    Color::from_hex(0x64748B).with_alpha(0.35),
                    Color::from_hex(0x0F172A),
                    Color::from_hex(0xFFFFFF).with_alpha(0.95),
                    Color::from_hex(0xCBD5E1).with_alpha(0.90),
                )
            };
        Self {
            bg,
            border,
            tick_major,
            tick_minor,
            tick_micro,
            text_col,
            pill_bg,
            pill_border,
            zero_col: Color::from_hex(0xF59E0B),
            accent: Color::from_hex(0x38BDF8),
        }
    }
}

pub struct RulerWindowDelegate {
    state: Rc<RefCell<RulerSharedState>>,
    work_area: Rect,
    hwnd_raw: Rc<RefCell<isize>>,
    hook_flags: Arc<HookSharedFlags>,
    cursor_pos: Option<Point>,
    last_hover_sig: Option<(Option<i32>, u8)>,
    last_click: Option<(Instant, Point)>,
    resizing: Option<ActiveResize>,
    cached_raw_dpi: (f32, f32),
    label_rects_buf: Vec<Rect>,
    on_action: Box<dyn FnMut(RulerHostAction)>,
}

impl RulerWindowDelegate {
    pub fn spawn(
        state: Rc<RefCell<RulerSharedState>>,
        work_area: Rect,
        hook_flags: Arc<HookSharedFlags>,
        on_action: Box<dyn FnMut(RulerHostAction)>,
    ) -> Result<Rc<Win32Window>, zui_render::SurfaceError> {
        let cfg = state.borrow().config.clone();
        let saved_pt = cfg.pos_x.zip(cfg.pos_y);
        let (wa, scale) = monitor_work_area_and_dpi_for_point(saved_pt, work_area);
        let (pw, ph) = ruler_physical_dims(&cfg, scale);
        let wa_w = (wa.right - wa.left).max(1);
        let wa_h = (wa.bottom - wa.top).max(1);
        let default_x = wa.left + ((wa_w - pw) / 2).max(12);
        let default_y = wa.top + ((wa_h - ph) / 2).max(12);
        let max_x = (wa.right - pw).max(wa.left);
        let max_y = (wa.bottom - ph).max(wa.top);
        let x = cfg.pos_x.unwrap_or(default_x).clamp(wa.left, max_x);
        let y = cfg.pos_y.unwrap_or(default_y).clamp(wa.top, max_y);
        let initial_raw_dpi = (
            raw_dpi_for_point_or_primary(Some((x, y)), RulerOrientation::Horizontal),
            raw_dpi_for_point_or_primary(Some((x, y)), RulerOrientation::Vertical),
        );

        state.borrow_mut().applied_orientation = cfg.orientation;
        let hwnd_raw = Rc::new(RefCell::new(0isize));
        let delegate = Self {
            state,
            work_area,
            hwnd_raw: Rc::clone(&hwnd_raw),
            hook_flags,
            cursor_pos: None,
            last_hover_sig: None,
            last_click: None,
            resizing: None,
            cached_raw_dpi: initial_raw_dpi,
            label_rects_buf: Vec::with_capacity(64),
            on_action,
        };

        let win = Win32Window::create(
            WindowConfig {
                title: "Aitiy-RS 屏幕标尺".into(),
                class_name: "AitiyScreenRulerClass".into(),
                width: pw.max(1) as u32,
                height: ph.max(1) as u32,
                x: Some(x),
                y: Some(y),
                borderless: true,
                transparent: true,
                topmost: true,
                click_through: false,
                no_activate: false,
                tool_window: true,
                physical_bounds: true,
                initially_visible: true,
            },
            Box::new(delegate),
            false,
        )?;
        *hwnd_raw.borrow_mut() = win.hwnd().0 as isize;
        let rc = Rc::new(win);
        rc.show();
        rc.paint_now();
        Ok(rc)
    }

    fn current_hwnd(&self) -> HWND {
        HWND(*self.hwnd_raw.borrow() as *mut _)
    }

    fn current_dpi_scale(&self) -> f32 {
        let hwnd = self.current_hwnd();
        let dpi = if hwnd.0.is_null() {
            unsafe { GetDpiForSystem() }
        } else {
            unsafe { GetDpiForWindow(hwnd) }
        };
        if dpi == 0 {
            1.0
        } else {
            (dpi as f32 / 96.0).max(0.5)
        }
    }

    fn pointer_axis_px(&self, pos: Point, size: Size, orient: RulerOrientation) -> (i32, i32) {
        let scale = self.current_dpi_scale();
        let click_px = (major_of_point(pos, orient) * scale).round() as i32;
        let total_px = (major_of_size(size, orient) * scale).round().max(1.0) as i32;
        (click_px.clamp(0, total_px - 1), total_px)
    }

    fn toggle_orientation(&mut self, ctx: &mut EventCtx) {
        let cfg = {
            let mut st = self.state.borrow_mut();
            st.config.orientation = st.config.orientation.toggle();
            st.config.clone()
        };
        self.apply_config_resize(&cfg, ctx);
        self.emit_config_changed();
    }

    fn toggle_unit(&mut self) {
        {
            let mut st = self.state.borrow_mut();
            st.config.unit = st.config.unit.toggle();
        }
        self.emit_config_changed();
    }

    fn apply_config_resize(&mut self, cfg: &RulerConfig, ctx: &mut EventCtx) {
        let hwnd = self.current_hwnd();
        if hwnd.0.is_null() {
            return;
        }
        let scale = self.current_dpi_scale();
        let dims = ruler_physical_dims(cfg, scale);
        let wa = monitor_work_area_for(hwnd, self.work_area);
        let prev_orient = self.state.borrow().applied_orientation;
        let mut cur = RECT::default();
        let cur_opt = if unsafe { GetWindowRect(hwnd, &mut cur).is_ok() } {
            Some(cur)
        } else {
            None
        };
        let (nx, ny, pw, ph, applied_len) =
            compute_anchored_window_bounds(cur_opt, Some(prev_orient), cfg, dims, wa);
        // Dispatch via WindowCommand so SetWindowPos runs after `WindowBox::state` borrow ends
        // and synchronous `WM_SIZE` resizes the DCompSurface cleanly.
        ctx.push_command(WindowCommand::SetBoundsPhysical {
            x: nx,
            y: ny,
            width: pw.max(1) as u32,
            height: ph.max(1) as u32,
        });
        let mut st = self.state.borrow_mut();
        st.applied_orientation = cfg.orientation;
        st.config.length_px = applied_len;
        st.config.pos_x = Some(nx);
        st.config.pos_y = Some(ny);
    }

    fn emit_config_changed(&mut self) {
        let cfg = self.state.borrow().config.clone();
        (self.on_action)(RulerHostAction::ConfigChanged(cfg));
    }

    fn nudge_by_pixels(&mut self, dx: i32, dy: i32, ctx: &mut EventCtx) {
        let hwnd = self.current_hwnd();
        if hwnd.0.is_null() {
            return;
        }
        let mut cur = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut cur).is_ok() } {
            let pw = (cur.right - cur.left).max(1) as u32;
            let ph = (cur.bottom - cur.top).max(1) as u32;
            let nx = cur.left + dx;
            let ny = cur.top + dy;
            ctx.push_command(WindowCommand::SetBoundsPhysical {
                x: nx,
                y: ny,
                width: pw,
                height: ph,
            });
            {
                let mut st = self.state.borrow_mut();
                st.config.pos_x = Some(nx);
                st.config.pos_y = Some(ny);
            }
            self.emit_config_changed();
        }
    }

    fn cached_raw_dpi_for(&self, orient: RulerOrientation) -> f32 {
        match orient {
            RulerOrientation::Horizontal => self.cached_raw_dpi.0,
            RulerOrientation::Vertical => self.cached_raw_dpi.1,
        }
    }

    fn refresh_raw_dpi(&mut self) {
        self.cached_raw_dpi = raw_dpi_pair_for_hwnd(self.current_hwnd());
    }

    fn paint_static_scale(
        &mut self,
        canvas: &mut D2DCanvas<'_>,
        size: Size,
        scale: f32,
        cfg: &RulerConfig,
        ctrls: &RulerControlRects,
        pal: &RulerPalette,
    ) {
        let orient = cfg.orientation;
        let px_unit = 1.0 / scale;
        let major_dip = major_of_size(size, orient);
        let minor_dip = minor_of_size(size, orient);
        let total_px = (major_dip * scale).round().max(1.0) as i32;
        let cm_px = px_per_cm(self.cached_raw_dpi_for(orient), cfg.cm_scale_factor);
        let lead_px = zero_lead_padding_px(cfg.unit, cm_px, cfg.zero_lead_padding);
        let zero_px = resolved_zero_px_with_padding(cfg.zero_origin, total_px, lead_px);
        let stride = label_stride_px(scale, orient);

        // Sharp full-bleed precision ruler frame so 0px sits on the exact edge.
        canvas.fill_rect(Rect::new(0.0, 0.0, size.width, size.height), pal.bg);
        canvas.stroke_rect(
            Rect::new(
                px_unit * 0.5,
                px_unit * 0.5,
                (size.width - px_unit).max(1.0),
                (size.height - px_unit).max(1.0),
            ),
            pal.border,
            px_unit,
        );

        let vert_ctrl_zone = if orient == RulerOrientation::Vertical && ctrls.btn_close.width > 0.0
        {
            let top = if ctrls.btn_orient.height > 0.0 {
                ctrls.btn_orient.y
            } else {
                ctrls.btn_close.y
            };
            let left = ctrls.btn_close.x;
            Some(Rect::new(
                left - 4.0,
                top - 6.0,
                ctrls.btn_close.width + 8.0,
                (ctrls.btn_close.bottom() - top) + 12.0,
            ))
        } else {
            None
        };

        self.label_rects_buf.clear();
        let drawn_labels = &mut self.label_rects_buf;
        let mut tick_style = TextStyle {
            font_family: "Consolas".into(),
            font_size: 10.2,
            weight: FontWeight::Regular,
            color: pal.text_col,
            align: TextAlign::Center,
            ..Default::default()
        };
        let mut draw_tick_label =
            |canvas: &mut D2DCanvas<'_>, major_pos: f32, label: &str, is_zero: bool, is_major: bool| {
                let (lbl_rect, align) = match orient {
                    RulerOrientation::Horizontal => {
                        let lbl_w = 42.0;
                        if major_pos < lbl_w * 0.5 + 4.0 {
                            (Rect::new(4.0, 19.0, lbl_w, 14.0), TextAlign::Leading)
                        } else if major_pos > size.width - lbl_w * 0.5 - 4.0 {
                            (
                                Rect::new((size.width - lbl_w - 4.0).max(4.0), 19.0, lbl_w, 14.0),
                                TextAlign::Trailing,
                            )
                        } else {
                            (
                                Rect::new(major_pos - lbl_w * 0.5, 19.0, lbl_w, 14.0),
                                TextAlign::Center,
                            )
                        }
                    }
                    RulerOrientation::Vertical => {
                        if !is_zero && (major_pos < 16.0 || major_pos > size.height - 16.0) {
                            return;
                        }
                        let lbl_h = 14.0;
                        let ly = (major_pos - lbl_h * 0.5)
                            .clamp(10.0, (size.height - lbl_h - 10.0).max(10.0));
                        let r = Rect::new(18.0, ly, (size.width - 36.0).max(24.0), lbl_h);
                        if vert_ctrl_zone.is_some_and(|cz| rects_overlap(r, cz)) {
                            return;
                        }
                        (r, TextAlign::Center)
                    }
                };

                // Avoid drawing a non-zero label on top of an already-drawn label (especially "0").
                let approx_w = (label.len() as f32 * 6.5 + 6.0).min(lbl_rect.width);
                let tight = match align {
                    TextAlign::Leading => Rect::new(lbl_rect.x, lbl_rect.y, approx_w, lbl_rect.height),
                    TextAlign::Trailing => Rect::new(
                        lbl_rect.right() - approx_w,
                        lbl_rect.y,
                        approx_w,
                        lbl_rect.height,
                    ),
                    TextAlign::Center => Rect::new(
                        lbl_rect.x + (lbl_rect.width - approx_w) * 0.5,
                        lbl_rect.y,
                        approx_w,
                        lbl_rect.height,
                    ),
                };
                if !is_zero && drawn_labels.iter().any(|prev| rects_overlap(*prev, tight)) {
                    return;
                }
                drawn_labels.push(tight);

                let (font_major, font_minor) = match orient {
                    RulerOrientation::Horizontal => (10.2, 9.2),
                    RulerOrientation::Vertical => (10.0, 9.0),
                };
                tick_style.font_size = if is_zero || is_major {
                    font_major
                } else {
                    font_minor
                };
                tick_style.color = if is_zero {
                    pal.zero_col
                } else if is_major {
                    pal.text_col
                } else {
                    pal.text_col.with_alpha(0.62)
                };
                tick_style.align = align;
                canvas.draw_text(label, lbl_rect, &tick_style);
            };

        let z_pos = (zero_px as f32 + 0.5) * px_unit;
        // Draw "0" label first so it always has priority when adjacent labels are tight at high DPI.
        draw_tick_label(canvas, z_pos, "0", true, true);

        let mut num_buf = String::with_capacity(8);
        match cfg.unit {
            RulerUnit::Cm => {
                use std::fmt::Write as _;
                let mm_px = cm_px / 10.0;
                let allow_neg = !cfg.zero_lead_padding
                    || !matches!(cfg.zero_origin, RulerZeroOrigin::Start);
                let allow_pos = !cfg.zero_lead_padding
                    || !matches!(cfg.zero_origin, RulerZeroOrigin::End);
                let neg_mm = if allow_neg {
                    ((zero_px as f32) / mm_px).floor() as i32
                } else {
                    0
                };
                let pos_mm = if allow_pos {
                    (((total_px - 1 - zero_px).max(0) as f32) / mm_px).floor() as i32
                } else {
                    0
                };
                let skip_odd_mm = mm_px < 2.2;

                for mm in -neg_mm..=pos_mm {
                    let abs_mm = mm.abs();
                    if skip_odd_mm && abs_mm % 2 != 0 && abs_mm % 5 != 0 {
                        continue;
                    }
                    let phys = zero_px as f32 + 0.5 + mm as f32 * mm_px;
                    if phys < 0.0 || phys > total_px as f32 {
                        continue;
                    }
                    let major_pos = phys * px_unit;
                    let (len_dip, col, sw) = cm_tick_metrics(abs_mm, orient, px_unit, pal);
                    canvas.draw_line(
                        axis_point(major_pos, px_unit, orient),
                        axis_point(major_pos, len_dip, orient),
                        col,
                        sw,
                    );
                    canvas.draw_line(
                        axis_point(major_pos, minor_dip - px_unit, orient),
                        axis_point(major_pos, minor_dip - len_dip, orient),
                        col,
                        sw,
                    );
                    if abs_mm > 0 && abs_mm % 10 == 0 {
                        num_buf.clear();
                        let _ = write!(&mut num_buf, "{}", abs_mm / 10);
                        draw_tick_label(canvas, major_pos, &num_buf, false, true);
                    }
                }
            }
            RulerUnit::Px => {
                use std::fmt::Write as _;
                for px in 0..total_px {
                    if is_in_lead_blank_zone(cfg.zero_origin, px, zero_px, cfg.zero_lead_padding) {
                        continue;
                    }
                    let abs_d = (px - zero_px).abs();
                    if scale < 1.5 && abs_d % 2 != 0 && abs_d % 5 != 0 {
                        continue;
                    }
                    let is_zero = abs_d == 0;
                    let (len_dip, col, sw) = tick_metrics(abs_d, orient, px_unit, pal);

                    let major_pos = (px as f32 + 0.5) * px_unit;
                    canvas.draw_line(
                        axis_point(major_pos, px_unit, orient),
                        axis_point(major_pos, len_dip, orient),
                        col,
                        sw,
                    );
                    canvas.draw_line(
                        axis_point(major_pos, minor_dip - px_unit, orient),
                        axis_point(major_pos, minor_dip - len_dip, orient),
                        col,
                        sw,
                    );

                    if !is_zero && abs_d % stride == 0 {
                        num_buf.clear();
                        let _ = write!(&mut num_buf, "{abs_d}");
                        draw_tick_label(
                            canvas,
                            major_pos,
                            &num_buf,
                            false,
                            abs_d % 100 == 0,
                        );
                    }
                }
            }
        }

        // Subtle zero-origin full guide hairline
        canvas.draw_line(
            axis_point(z_pos, 0.0, orient),
            axis_point(z_pos, minor_dip, orient),
            pal.zero_col.with_alpha(0.35),
            px_unit,
        );

        // Subtle resize grip dots only on active resizable max-tick edge(s)
        for (edge, g_major) in [(ResizeEdge::Start, 4.5), (ResizeEdge::End, major_dip - 4.5)] {
            if edge_resizable(cfg.zero_origin, edge) {
                for dm in [-6.0, 0.0, 6.0] {
                    canvas.fill_circle(
                        axis_point(g_major, minor_dip * 0.5 + dm, orient),
                        1.2,
                        pal.text_col.with_alpha(0.42),
                    );
                }
            }
        }
    }

    fn paint_hover_cursor(
        &self,
        canvas: &mut D2DCanvas<'_>,
        size: Size,
        scale: f32,
        cfg: &RulerConfig,
        ctrls: &RulerControlRects,
        pal: &RulerPalette,
    ) {
        let orient = cfg.orientation;
        let px_unit = 1.0 / scale;
        let major_dip = major_of_size(size, orient);
        let minor_dip = minor_of_size(size, orient);
        let total_px = (major_dip * scale).round().max(1.0) as i32;
        let cm_px = px_per_cm(self.cached_raw_dpi_for(orient), cfg.cm_scale_factor);
        let lead_px = zero_lead_padding_px(cfg.unit, cm_px, cfg.zero_lead_padding);
        let zero_px = resolved_zero_px_with_padding(cfg.zero_origin, total_px, lead_px);

        // Live 1px precision cursor indicator + non-negative readout badge
        if let Some(cp) = self.cursor_pos {
            let over_ctrl = rect_hit(ctrls.btn_orient, cp)
                || rect_hit(ctrls.btn_unit, cp)
                || rect_hit(ctrls.btn_zero, cp)
                || rect_hit(ctrls.btn_close, cp);
            let cp_major = major_of_point(cp, orient);
            if !over_ctrl && cp_major >= 0.0 && cp_major <= major_dip {
                let hover_px =
                    (cp_major * scale).floor().clamp(0.0, (total_px - 1) as f32) as i32;
                if is_in_lead_blank_zone(cfg.zero_origin, hover_px, zero_px, cfg.zero_lead_padding)
                {
                    return;
                }
                let h_pos = (hover_px as f32 + 0.5) * px_unit;
                canvas.draw_line(
                    axis_point(h_pos, 0.0, orient),
                    axis_point(h_pos, minor_dip, orient),
                    pal.accent,
                    px_unit,
                );
                let dist_px = (hover_px - zero_px).abs();
                let badge_txt = match cfg.unit {
                    RulerUnit::Cm => format_cm_distance(dist_px as f32 / cm_px),
                    RulerUnit::Px => format_px_distance(dist_px),
                };
                let (badge, font_size) = match orient {
                    RulerOrientation::Horizontal => {
                        let bw = 68.0;
                        let bh = 18.0;
                        let bx = if h_pos + 8.0 + bw < size.width - 10.0 {
                            h_pos + 8.0
                        } else {
                            (h_pos - bw - 8.0).max(10.0)
                        };
                        let by = size.height - 20.0 - bh;
                        (Rect::new(bx, by, bw, bh), 10.2)
                    }
                    RulerOrientation::Vertical => {
                        let bw = (size.width - 28.0).max(52.0);
                        let bh = 18.0;
                        let by = if h_pos + 6.0 + bh < size.height - 10.0 {
                            h_pos + 6.0
                        } else {
                            (h_pos - bh - 6.0).max(10.0)
                        };
                        (Rect::new((size.width - bw) * 0.5, by, bw, bh), 9.8)
                    }
                };
                canvas.fill_rounded_rect(
                    badge,
                    CornerRadius::uniform(5.0),
                    Color::from_hex(0x0284C7).with_alpha(0.92),
                );
                canvas.draw_text(
                    &badge_txt,
                    badge,
                    &TextStyle {
                        font_family: "Consolas".into(),
                        font_size,
                        weight: FontWeight::Regular,
                        color: Color::WHITE,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            }
        }
    }

    fn paint_inline_controls(
        &self,
        canvas: &mut D2DCanvas<'_>,
        cfg: &RulerConfig,
        ctrls: &RulerControlRects,
        pal: &RulerPalette,
    ) {
        if ctrls.btn_orient.width > 0.0 {
            let ori_hov = self.cursor_pos.is_some_and(|p| ctrls.btn_orient.contains(p));
            canvas.fill_rounded_rect(
                ctrls.btn_orient,
                CornerRadius::uniform(6.0),
                if ori_hov {
                    Color::from_hex(0x0284C7)
                } else {
                    pal.pill_bg
                },
            );
            canvas.stroke_rounded_rect(
                ctrls.btn_orient,
                CornerRadius::uniform(6.0),
                if ori_hov { pal.accent } else { pal.pill_border },
                0.9,
            );
            canvas.draw_text(
                match cfg.orientation {
                    RulerOrientation::Horizontal => "横向",
                    RulerOrientation::Vertical => "竖向",
                },
                ctrls.btn_orient,
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: if ctrls.compact { 9.5 } else { 10.2 },
                    weight: FontWeight::Regular,
                    color: if ori_hov { Color::WHITE } else { pal.text_col },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        }

        if ctrls.btn_unit.width > 0.0 {
            let unit_hov = self.cursor_pos.is_some_and(|p| ctrls.btn_unit.contains(p));
            canvas.fill_rounded_rect(
                ctrls.btn_unit,
                CornerRadius::uniform(6.0),
                if unit_hov {
                    Color::from_hex(0x0284C7)
                } else {
                    pal.pill_bg
                },
            );
            canvas.stroke_rounded_rect(
                ctrls.btn_unit,
                CornerRadius::uniform(6.0),
                if unit_hov { pal.accent } else { pal.pill_border },
                0.9,
            );
            canvas.draw_text(
                cfg.unit.short_label(),
                ctrls.btn_unit,
                &TextStyle {
                    font_family: "Consolas".into(),
                    font_size: 10.2,
                    weight: FontWeight::Regular,
                    color: if unit_hov { Color::WHITE } else { pal.accent },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        }

        if ctrls.btn_zero.width > 0.0 {
            let zero_hov = self.cursor_pos.is_some_and(|p| ctrls.btn_zero.contains(p));
            canvas.fill_rounded_rect(
                ctrls.btn_zero,
                CornerRadius::uniform(6.0),
                if zero_hov {
                    pal.zero_col.with_alpha(0.88)
                } else {
                    pal.pill_bg
                },
            );
            canvas.stroke_rounded_rect(
                ctrls.btn_zero,
                CornerRadius::uniform(6.0),
                if zero_hov {
                    pal.zero_col
                } else {
                    pal.pill_border
                },
                0.9,
            );
            let short = cfg.zero_origin.short_label(cfg.orientation);
            let zero_lbl = if cfg.orientation == RulerOrientation::Horizontal && !ctrls.compact {
                format!("0:{short}")
            } else {
                short.to_string()
            };
            canvas.draw_text(
                &zero_lbl,
                ctrls.btn_zero,
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: if ctrls.compact { 9.2 } else { 10.0 },
                    weight: FontWeight::Regular,
                    color: if zero_hov { Color::WHITE } else { pal.zero_col },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        }

        if ctrls.btn_close.width > 0.0 {
            let close_hov = self.cursor_pos.is_some_and(|p| ctrls.btn_close.contains(p));
            canvas.fill_rounded_rect(
                ctrls.btn_close,
                CornerRadius::uniform(6.0),
                if close_hov {
                    Color::from_hex(0xDC2626)
                } else {
                    pal.pill_bg
                },
            );
            canvas.stroke_rounded_rect(
                ctrls.btn_close,
                CornerRadius::uniform(6.0),
                if close_hov {
                    Color::from_hex(0xEF4444)
                } else {
                    pal.pill_border
                },
                0.9,
            );
            canvas.draw_text(
                "×",
                ctrls.btn_close,
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 12.5,
                    weight: FontWeight::Regular,
                    color: if close_hov { Color::WHITE } else { pal.text_col },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        }
    }

    fn handle_key(&mut self, k: &KeyEvent, ctx: &mut EventCtx) -> EventResponse {
        let shift = unsafe { (GetAsyncKeyState(VK_SHIFT) as u16 & 0x8000) != 0 };
        let step = if shift { 10 } else { 1 };
        match k.vk_code {
            VK_ESCAPE => {
                (self.on_action)(RulerHostAction::CloseRequested);
                EventResponse::HANDLED
            }
            VK_LEFT => {
                self.nudge_by_pixels(-step, 0, ctx);
                EventResponse::HANDLED
            }
            VK_RIGHT => {
                self.nudge_by_pixels(step, 0, ctx);
                EventResponse::HANDLED
            }
            VK_UP => {
                self.nudge_by_pixels(0, -step, ctx);
                EventResponse::HANDLED
            }
            VK_DOWN => {
                self.nudge_by_pixels(0, step, ctx);
                EventResponse::HANDLED
            }
            VK_R | VK_SPACE => {
                self.toggle_orientation(ctx);
                EventResponse::HANDLED
            }
            VK_U => {
                self.toggle_unit();
                EventResponse::HANDLED
            }
            VK_0 | VK_NUMPAD0 => {
                self.state.borrow_mut().config.zero_origin = RulerZeroOrigin::Start;
                self.emit_config_changed();
                EventResponse::HANDLED
            }
            _ => EventResponse::IGNORED,
        }
    }

    fn handle_wheel(&mut self, w: &WheelEvent, ctx: &mut EventCtx) -> EventResponse {
        let ctrl = unsafe { (GetAsyncKeyState(VK_CONTROL) as u16 & 0x8000) != 0 };
        if ctrl {
            let delta = if w.delta_y > 0.0 { 0.05 } else { -0.05 };
            {
                let mut st = self.state.borrow_mut();
                st.config.opacity = (st.config.opacity + delta).clamp(0.55, 0.98);
            }
            self.emit_config_changed();
        } else {
            let step: i32 = if w.delta_y > 0.0 { 40 } else { -40 };
            let cfg = {
                let mut st = self.state.borrow_mut();
                let next = (st.config.length_px as i32 + step)
                    .clamp(RULER_MIN_LEN_PX as i32, RULER_MAX_LEN_PX as i32)
                    as u32;
                st.config.length_px = next;
                st.config.clone()
            };
            self.apply_config_resize(&cfg, ctx);
            self.emit_config_changed();
        }
        EventResponse::HANDLED
    }

    fn handle_resize_move(
        &mut self,
        orient: RulerOrientation,
        zero_origin: RulerZeroOrigin,
        force: bool,
        ctx: &mut EventCtx,
    ) -> bool {
        let Some(ref mut ar) = self.resizing else {
            return false;
        };
        let now = Instant::now();
        if !force && now.duration_since(ar.last_resize_at) < Duration::from_millis(8) {
            return false;
        }
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let wa = ar.work_area;
        let (nx, ny, nw, nh, new_len, next_custom_zero) = match orient {
            RulerOrientation::Horizontal => {
                let dx = pt.x - ar.start_cursor_phys.0;
                let (left, w, cz) = drag_resize_span(
                    ar.start_rect.left,
                    ar.start_rect.right,
                    dx,
                    ar.start_zero_screen,
                    zero_origin,
                    ar.edge,
                    wa.left,
                    wa.right,
                );
                (
                    left,
                    ar.start_rect.top,
                    w,
                    ar.start_rect.bottom - ar.start_rect.top,
                    w as u32,
                    cz,
                )
            }
            RulerOrientation::Vertical => {
                let dy = pt.y - ar.start_cursor_phys.1;
                let (top, h, cz) = drag_resize_span(
                    ar.start_rect.top,
                    ar.start_rect.bottom,
                    dy,
                    ar.start_zero_screen,
                    zero_origin,
                    ar.edge,
                    wa.top,
                    wa.bottom,
                );
                (
                    ar.start_rect.left,
                    top,
                    ar.start_rect.right - ar.start_rect.left,
                    h,
                    h as u32,
                    cz,
                )
            }
        };
        let bounds = (nx, ny, nw, nh);
        if bounds == ar.last_bounds {
            return false;
        }
        ar.last_bounds = bounds;
        ar.last_resize_at = now;

        ctx.push_command(WindowCommand::SetBoundsPhysical {
            x: nx,
            y: ny,
            width: nw.max(1) as u32,
            height: nh.max(1) as u32,
        });
        ctx.push_command(WindowCommand::SetCursor(match orient {
            RulerOrientation::Horizontal => CursorIcon::ResizeEw,
            RulerOrientation::Vertical => CursorIcon::ResizeNs,
        }));
        let mut st = self.state.borrow_mut();
        st.config.length_px = new_len;
        st.config.pos_x = Some(nx);
        st.config.pos_y = Some(ny);
        if let Some(cz) = next_custom_zero {
            st.config.zero_origin = RulerZeroOrigin::Custom(cz);
        }
        true
    }

    fn handle_context_menu(
        &mut self,
        pos: Point,
        size: Size,
        orient: RulerOrientation,
        ctx: &mut EventCtx,
    ) -> EventResponse {
        let hwnd = self.current_hwnd();
        let (is_horiz, is_cm, lead_pad, zmode) = {
            let c = &self.state.borrow().config;
            let zm = match c.zero_origin {
                RulerZeroOrigin::Start => RulerZeroMenuMode::Start,
                RulerZeroOrigin::Center => RulerZeroMenuMode::Center,
                RulerZeroOrigin::End => RulerZeroMenuMode::End,
                RulerZeroOrigin::Custom(_) => RulerZeroMenuMode::Custom,
            };
            (
                c.orientation == RulerOrientation::Horizontal,
                c.unit == RulerUnit::Cm,
                c.zero_lead_padding,
                zm,
            )
        };
        let (here_px, total_px) = self.pointer_axis_px(pos, size, orient);
        let in_blank = {
            let c = &self.state.borrow().config;
            let cm_px = px_per_cm(self.cached_raw_dpi_for(orient), c.cm_scale_factor);
            let lead_px = zero_lead_padding_px(c.unit, cm_px, c.zero_lead_padding);
            let zpx = resolved_zero_px_with_padding(c.zero_origin, total_px, lead_px);
            is_in_lead_blank_zone(c.zero_origin, here_px, zpx, c.zero_lead_padding)
        };

        // Guard against host GC dropping `Win32Window` (and thus `self`) while `TrackPopupMenu`
        // runs a re-entrant modal message loop on the UI thread.
        self.state.borrow_mut().menu_open = true;
        let prev_busy = self.hook_flags.overlay_busy.swap(true, Ordering::AcqRel);
        let cmd = show_ruler_context_menu(hwnd, is_horiz, is_cm, lead_pad, zmode);
        self.hook_flags
            .overlay_busy
            .store(prev_busy, Ordering::Release);
        let closed_while_open = {
            let mut st = self.state.borrow_mut();
            st.menu_open = false;
            !st.config.enabled
        };
        (self.on_action)(RulerHostAction::MenuClosed);

        if closed_while_open {
            return EventResponse::HANDLED;
        }
        if let Some(c) = cmd {
            match c {
                RulerMenuCommand::ToggleOrientation => self.toggle_orientation(ctx),
                RulerMenuCommand::ToggleUnit => self.toggle_unit(),
                RulerMenuCommand::ToggleZeroLeadPadding => {
                    {
                        let mut st = self.state.borrow_mut();
                        st.config.zero_lead_padding = !st.config.zero_lead_padding;
                    }
                    self.emit_config_changed();
                }
                RulerMenuCommand::SetZeroStart => {
                    self.state.borrow_mut().config.zero_origin = RulerZeroOrigin::Start;
                    self.emit_config_changed();
                }
                RulerMenuCommand::SetZeroCenter => {
                    self.state.borrow_mut().config.zero_origin = RulerZeroOrigin::Center;
                    self.emit_config_changed();
                }
                RulerMenuCommand::SetZeroEnd => {
                    self.state.borrow_mut().config.zero_origin = RulerZeroOrigin::End;
                    self.emit_config_changed();
                }
                RulerMenuCommand::SetZeroHere => {
                    if !in_blank {
                        self.state.borrow_mut().config.zero_origin =
                            RulerZeroOrigin::Custom(here_px);
                        self.emit_config_changed();
                    }
                }
                RulerMenuCommand::ResetLength => {
                    let cfg = {
                        let mut st = self.state.borrow_mut();
                        st.config.length_px = 720;
                        st.config.clone()
                    };
                    self.apply_config_resize(&cfg, ctx);
                    self.emit_config_changed();
                }
                RulerMenuCommand::OpenSettings => {
                    (self.on_action)(RulerHostAction::OpenSettingsTab);
                }
                RulerMenuCommand::Close => {
                    (self.on_action)(RulerHostAction::CloseRequested);
                }
            }
            return EventResponse::HANDLED;
        }
        EventResponse::IGNORED
    }
}

fn cm_tick_metrics(
    abs_mm: i32,
    orient: RulerOrientation,
    px_unit: f32,
    pal: &RulerPalette,
) -> (f32, Color, f32) {
    let (l0, l10, l5, l1) = match orient {
        RulerOrientation::Horizontal => (22.0, 18.0, 13.0, 7.5),
        RulerOrientation::Vertical => (20.0, 16.0, 12.0, 7.0),
    };
    if abs_mm == 0 {
        (l0, pal.zero_col, (px_unit * 1.5).max(px_unit))
    } else if abs_mm % 10 == 0 {
        (l10, pal.tick_major, px_unit)
    } else if abs_mm % 5 == 0 {
        (l5, pal.tick_major.with_alpha(0.82), px_unit)
    } else {
        (l1, pal.tick_minor, px_unit)
    }
}

fn tick_metrics(
    abs_d: i32,
    orient: RulerOrientation,
    px_unit: f32,
    pal: &RulerPalette,
) -> (f32, Color, f32) {
    let (l0, l100, l50, l10, l5, l1) = match orient {
        RulerOrientation::Horizontal => (22.0, 18.0, 13.0, 9.0, 6.0, 3.5),
        RulerOrientation::Vertical => (20.0, 16.0, 12.0, 8.5, 5.5, 3.2),
    };
    if abs_d == 0 {
        (l0, pal.zero_col, (px_unit * 1.5).max(px_unit))
    } else if abs_d % 100 == 0 {
        (l100, pal.tick_major, px_unit)
    } else if abs_d % 50 == 0 {
        (l50, pal.tick_major.with_alpha(0.82), px_unit)
    } else if abs_d % 10 == 0 {
        (l10, pal.tick_minor, px_unit)
    } else if abs_d % 5 == 0 {
        (l5, pal.tick_minor.with_alpha(0.8), px_unit)
    } else {
        (l1, pal.tick_micro, px_unit)
    }
}

impl WindowDelegate for RulerWindowDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, dpi_scale: f32) {
        canvas.clear(Color::TRANSPARENT);
        let (cfg, dark) = {
            let st = self.state.borrow();
            (st.config.clone(), st.dark_mode)
        };
        let scale = dpi_scale.max(0.5);
        let alpha = cfg.opacity.clamp(0.55, 0.98);
        let pal = RulerPalette::for_theme(dark, alpha);
        let ctrls = build_ruler_controls(size, cfg.orientation);

        // Cache the entire static ruler body (frame + up to 7,680 tick lines + labels + grip dots)
        // in a GPU offscreen bitmap so hover repaints only blit 1 bitmap + draw 1 hairline + pills.
        let static_key = ruler_static_cache_key(size, scale, self.cached_raw_dpi, &cfg, dark);
        canvas.draw_cached_layer(static_key, size, scale, |c| {
            self.paint_static_scale(c, size, scale, &cfg, &ctrls, &pal);
        });
        self.paint_hover_cursor(canvas, size, scale, &cfg, &ctrls, &pal);
        self.paint_inline_controls(canvas, &cfg, &ctrls, &pal);
    }

    fn on_event(&mut self, event: &Event, size: Size, ctx: &mut EventCtx) -> EventResponse {
        let orient = self.state.borrow().config.orientation;
        let ctrls = build_ruler_controls(size, orient);

        match event {
            Event::Key(k) if k.is_down => self.handle_key(k, ctx),
            Event::Wheel(w) => self.handle_wheel(w, ctx),
            Event::Mouse(m) => match m.kind {
                MouseEventKind::Move => {
                    self.cursor_pos = Some(m.position);
                    let (zero_origin, unit, cm_factor, lead_pad) = {
                        let c = &self.state.borrow().config;
                        (c.zero_origin, c.unit, c.cm_scale_factor, c.zero_lead_padding)
                    };
                    if self.resizing.is_some() {
                        let resized = self.handle_resize_move(orient, zero_origin, false, ctx);
                        return EventResponse {
                            handled: true,
                            needs_repaint: resized,
                        };
                    }

                    let on_start_resize = edge_resizable(zero_origin, ResizeEdge::Start)
                        && ctrls.start_edge.contains(m.position);
                    let on_end_resize = edge_resizable(zero_origin, ResizeEdge::End)
                        && ctrls.end_edge.contains(m.position);
                    let btn_mask = (u8::from(rect_hit(ctrls.btn_orient, m.position)))
                        | (u8::from(rect_hit(ctrls.btn_unit, m.position)) << 1)
                        | (u8::from(rect_hit(ctrls.btn_zero, m.position)) << 2)
                        | (u8::from(rect_hit(ctrls.btn_close, m.position)) << 3);
                    let cur = if btn_mask != 0 {
                        CursorIcon::Pointer
                    } else if on_start_resize || on_end_resize {
                        match orient {
                            RulerOrientation::Horizontal => CursorIcon::ResizeEw,
                            RulerOrientation::Vertical => CursorIcon::ResizeNs,
                        }
                    } else {
                        CursorIcon::Pointer
                    };
                    ctx.push_command(WindowCommand::SetCursor(cur));

                    // Dirty-check visual hover signature so perpendicular or sub-pixel mouse moves
                    // at 1000Hz never trigger redundant full-ruler repaints.
                    let scale = self.current_dpi_scale();
                    let major_dip = major_of_size(size, orient);
                    let total_px = (major_dip * scale).round().max(1.0) as i32;
                    let cp_major = major_of_point(m.position, orient);
                    let hover_px = if btn_mask == 0 && cp_major >= 0.0 && cp_major <= major_dip {
                        let hp = (cp_major * scale).floor().clamp(0.0, (total_px - 1) as f32) as i32;
                        let cm_px = px_per_cm(self.cached_raw_dpi_for(orient), cm_factor);
                        let lead_px = zero_lead_padding_px(unit, cm_px, lead_pad);
                        let zpx = resolved_zero_px_with_padding(zero_origin, total_px, lead_px);
                        if is_in_lead_blank_zone(zero_origin, hp, zpx, lead_pad) {
                            None
                        } else {
                            Some(hp)
                        }
                    } else {
                        None
                    };
                    let sig = Some((hover_px, btn_mask));
                    let dirty = sig != self.last_hover_sig;
                    self.last_hover_sig = sig;
                    EventResponse {
                        handled: true,
                        needs_repaint: dirty,
                    }
                }
                MouseEventKind::Leave => {
                    self.last_hover_sig = None;
                    if self.resizing.is_none() && self.cursor_pos.take().is_some() {
                        EventResponse::HANDLED
                    } else {
                        EventResponse::IGNORED
                    }
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    if rect_hit(ctrls.btn_close, m.position) {
                        (self.on_action)(RulerHostAction::CloseRequested);
                        return EventResponse::HANDLED;
                    }
                    if rect_hit(ctrls.btn_orient, m.position) {
                        self.toggle_orientation(ctx);
                        return EventResponse::HANDLED;
                    }
                    if rect_hit(ctrls.btn_unit, m.position) {
                        self.toggle_unit();
                        return EventResponse::HANDLED;
                    }
                    if rect_hit(ctrls.btn_zero, m.position) {
                        {
                            let mut st = self.state.borrow_mut();
                            st.config.zero_origin = st.config.zero_origin.cycle_preset();
                        }
                        self.emit_config_changed();
                        return EventResponse::HANDLED;
                    }
                    let zero_origin = self.state.borrow().config.zero_origin;
                    let hit_start = edge_resizable(zero_origin, ResizeEdge::Start)
                        && ctrls.start_edge.contains(m.position);
                    let hit_end = edge_resizable(zero_origin, ResizeEdge::End)
                        && ctrls.end_edge.contains(m.position);
                    if hit_start || hit_end {
                        let edge = if hit_start {
                            ResizeEdge::Start
                        } else {
                            ResizeEdge::End
                        };
                        let hwnd = self.current_hwnd();
                        let mut pt = POINT::default();
                        let mut rect = RECT::default();
                        unsafe {
                            let _ = GetCursorPos(&mut pt);
                            let _ = GetWindowRect(hwnd, &mut rect);
                            let _ = SetCapture(hwnd);
                        }
                        let (origin_start, total_l) = match orient {
                            RulerOrientation::Horizontal => (rect.left, rect.right - rect.left),
                            RulerOrientation::Vertical => (rect.top, rect.bottom - rect.top),
                        };
                        let (unit, cm_factor, lead_pad) = {
                            let c = &self.state.borrow().config;
                            (c.unit, c.cm_scale_factor, c.zero_lead_padding)
                        };
                        let cm_px = px_per_cm(self.cached_raw_dpi_for(orient), cm_factor);
                        let lead_px = zero_lead_padding_px(unit, cm_px, lead_pad);
                        let start_zero_screen =
                            origin_start + resolved_zero_px_with_padding(zero_origin, total_l, lead_px);
                        let wa = monitor_work_area_for(hwnd, self.work_area);
                        self.resizing = Some(ActiveResize {
                            edge,
                            start_cursor_phys: (pt.x, pt.y),
                            start_rect: rect,
                            start_zero_screen,
                            work_area: wa,
                            last_bounds: (
                                rect.left,
                                rect.top,
                                rect.right - rect.left,
                                rect.bottom - rect.top,
                            ),
                            last_resize_at: Instant::now() - Duration::from_millis(16),
                        });
                        return EventResponse::HANDLED;
                    }

                    // Double-click anywhere on the active tick area snaps 0-tick to that pixel.
                    let now = Instant::now();
                    if let Some((prev_t, prev_p)) = self.last_click {
                        let dist = (m.position.x - prev_p.x).hypot(m.position.y - prev_p.y);
                        if now.duration_since(prev_t) <= Duration::from_millis(360) && dist <= 8.0 {
                            self.last_click = None;
                            let (click_px, total_px) = self.pointer_axis_px(m.position, size, orient);
                            let in_blank = {
                                let c = &self.state.borrow().config;
                                let cm_px =
                                    px_per_cm(self.cached_raw_dpi_for(orient), c.cm_scale_factor);
                                let lead_px = zero_lead_padding_px(c.unit, cm_px, c.zero_lead_padding);
                                let zpx =
                                    resolved_zero_px_with_padding(c.zero_origin, total_px, lead_px);
                                is_in_lead_blank_zone(
                                    c.zero_origin,
                                    click_px,
                                    zpx,
                                    c.zero_lead_padding,
                                )
                            };
                            if !in_blank {
                                self.state.borrow_mut().config.zero_origin =
                                    RulerZeroOrigin::Custom(click_px);
                                self.emit_config_changed();
                            }
                            return EventResponse::HANDLED;
                        }
                    }
                    self.last_click = Some((now, m.position));
                    ctx.push_command(WindowCommand::BeginDrag);
                    EventResponse::HANDLED
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    if self.resizing.is_some() {
                        let zero_origin = self.state.borrow().config.zero_origin;
                        let _ = self.handle_resize_move(orient, zero_origin, true, ctx);
                        self.resizing = None;
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                        self.emit_config_changed();
                        EventResponse::HANDLED
                    } else {
                        EventResponse::IGNORED
                    }
                }
                MouseEventKind::Up(MouseButton::Right) => {
                    self.handle_context_menu(m.position, size, orient, ctx)
                }
                _ => EventResponse::IGNORED,
            },
            _ => EventResponse::IGNORED,
        }
    }

    fn on_close_requested(&mut self) -> bool {
        (self.on_action)(RulerHostAction::CloseRequested);
        true
    }

    fn on_dpi_changed(&mut self, _hwnd: HWND, dpi_scale: f32, suggested: RECT) -> Option<RECT> {
        // Resolve raw DPI from `suggested` because `SetWindowPos` has not moved `hwnd` to the target monitor yet.
        let cx = suggested.left.saturating_add(suggested.right) / 2;
        let cy = suggested.top.saturating_add(suggested.bottom) / 2;
        self.cached_raw_dpi = raw_dpi_pair_for_point(cx, cy);
        let cfg = self.state.borrow().config.clone();
        let (pw, ph) = ruler_physical_dims(&cfg, dpi_scale);
        {
            let mut st = self.state.borrow_mut();
            st.config.pos_x = Some(suggested.left);
            st.config.pos_y = Some(suggested.top);
        }
        Some(RECT {
            left: suggested.left,
            top: suggested.top,
            right: suggested.left + pw,
            bottom: suggested.top + ph,
        })
    }

    fn on_custom_message(
        &mut self,
        _hwnd: HWND,
        msg: u32,
        _wparam: usize,
        _lparam: isize,
    ) -> bool {
        if msg == WM_CAPTURECHANGED {
            if self.resizing.take().is_some() {
                self.emit_config_changed();
            }
            return true;
        }
        if msg == WM_EXITSIZEMOVE {
            // Clear pending double-click anchor so a quick drag never triggers a false double-click.
            self.last_click = None;
            self.refresh_raw_dpi();
            let hwnd = self.current_hwnd();
            if !hwnd.0.is_null() {
                let mut cur = RECT::default();
                if unsafe { GetWindowRect(hwnd, &mut cur).is_ok() } {
                    {
                        let mut st = self.state.borrow_mut();
                        st.config.pos_x = Some(cur.left);
                        st.config.pos_y = Some(cur.top);
                    }
                    self.emit_config_changed();
                }
            }
            return true;
        }
        false
    }
}

fn ruler_static_cache_key(
    size: Size,
    scale: f32,
    raw_dpi: (f32, f32),
    cfg: &RulerConfig,
    dark: bool,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    size.width.to_bits().hash(&mut h);
    size.height.to_bits().hash(&mut h);
    scale.to_bits().hash(&mut h);
    raw_dpi.0.to_bits().hash(&mut h);
    raw_dpi.1.to_bits().hash(&mut h);
    (cfg.orientation as u8).hash(&mut h);
    (cfg.unit as u8).hash(&mut h);
    match cfg.zero_origin {
        RulerZeroOrigin::Start => 0u8.hash(&mut h),
        RulerZeroOrigin::Center => 1u8.hash(&mut h),
        RulerZeroOrigin::End => 2u8.hash(&mut h),
        RulerZeroOrigin::Custom(v) => {
            3u8.hash(&mut h);
            v.hash(&mut h);
        }
    }
    cfg.zero_lead_padding.hash(&mut h);
    cfg.cm_scale_factor.to_bits().hash(&mut h);
    cfg.opacity.to_bits().hash(&mut h);
    dark.hash(&mut h);
    h.finish()
}

fn format_px_distance(dist: i32) -> String {
    format!("{} px", dist.abs())
}

fn format_cm_distance(dist_cm: f32) -> String {
    format!("{:.2} cm", dist_cm.abs())
}

fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.x < b.right() && a.right() > b.x && a.y < b.bottom() && a.bottom() > b.y
}

// ================================================================================================
// Control Center "屏幕标尺" Settings Tab Layout, Interaction & Painter
// ================================================================================================

pub struct RulerTabRects {
    pub btn_toggle: Rect,
    pub btn_lead_padding: Rect,
    pub btn_reset_pos: Rect,
    pub orient_cards: [Rect; 2], // [Horizontal, Vertical]
    pub zero_cards: [Rect; 4],   // [Start, Center, End, Custom]
    pub custom_steps: [Rect; 6], // [-50, -10, -1, +1, +10, +50]
    pub unit_pills: [Rect; 2],   // [Cm, Px]
    pub calib_steps: [Rect; 5],  // [-5%, -1%, Reset, +1%, +5%]
    pub len_pills: [Rect; 4],    // [10cm/480px, 15cm/720px, 20cm/1080px, Full]
    pub btn_opacity: Rect,
}

pub enum RulerSettingsClickOutcome {
    None,
    ToggleEnabled,
    ResetPosition,
    ConfigChanged,
}

pub fn build_ruler_tab_rects(area: Rect) -> RulerTabRects {
    let x = area.x + 20.0;
    let w = area.width - 40.0;

    let hero_y = area.y + 52.0;
    let btn_toggle = Rect::new(x, hero_y, (w - 246.0).max(180.0), 38.0);
    let btn_lead_padding = Rect::new(btn_toggle.right() + 10.0, hero_y, 124.0, 38.0);
    let btn_reset_pos = Rect::new(btn_lead_padding.right() + 10.0, hero_y, 102.0, 38.0);

    let ori_y = hero_y + 68.0;
    let gap = 14.0;
    let ow = (w - gap) * 0.5;
    let oh = 80.0;
    let orient_cards = [
        Rect::new(x, ori_y, ow, oh),
        Rect::new(x + ow + gap, ori_y, ow, oh),
    ];

    let zero_y = ori_y + oh + 36.0;
    let z_gap = 10.0;
    let zw = (w - z_gap * 3.0) / 4.0;
    let zh = 52.0;
    let zero_cards = [
        Rect::new(x, zero_y, zw, zh),
        Rect::new(x + zw + z_gap, zero_y, zw, zh),
        Rect::new(x + (zw + z_gap) * 2.0, zero_y, zw, zh),
        Rect::new(x + (zw + z_gap) * 3.0, zero_y, zw, zh),
    ];

    let step_y = zero_y + zh + 10.0;
    let step_w = 50.0;
    let step_gap = 6.0;
    let step_start_x = x + w - (step_w * 6.0 + step_gap * 5.0);
    let mut custom_steps = [Rect::ZERO; 6];
    for (i, slot) in custom_steps.iter_mut().enumerate() {
        *slot = Rect::new(
            step_start_x + i as f32 * (step_w + step_gap),
            step_y + 4.0,
            step_w,
            24.0,
        );
    }

    // Unit selector (left) + physical cm calibration stepper (right)
    let unit_y = step_y + 64.0;
    let unit_w = 96.0;
    let unit_gap = 8.0;
    let unit_h = 34.0;
    let unit_pills = [
        Rect::new(x, unit_y, unit_w, unit_h),
        Rect::new(x + unit_w + unit_gap, unit_y, unit_w, unit_h),
    ];
    let cal_w = 48.0;
    let cal_gap = 6.0;
    let cal_start_x = x + w - (cal_w * 5.0 + cal_gap * 4.0) - 6.0;
    let mut calib_steps = [Rect::ZERO; 5];
    for (i, slot) in calib_steps.iter_mut().enumerate() {
        *slot = Rect::new(
            cal_start_x + i as f32 * (cal_w + cal_gap),
            unit_y + 5.0,
            cal_w,
            24.0,
        );
    }

    let len_y = unit_y + unit_h + 32.0;
    let op_w = 136.0;
    let len_total_w = w - op_w - 14.0;
    let l_gap = 10.0;
    let lw = (len_total_w - l_gap * 3.0) / 4.0;
    let lh = 36.0;
    let len_pills = [
        Rect::new(x, len_y, lw, lh),
        Rect::new(x + lw + l_gap, len_y, lw, lh),
        Rect::new(x + (lw + l_gap) * 2.0, len_y, lw, lh),
        Rect::new(x + (lw + l_gap) * 3.0, len_y, lw, lh),
    ];
    let btn_opacity = Rect::new(x + w - op_w, len_y, op_w, lh);

    RulerTabRects {
        btn_toggle,
        btn_lead_padding,
        btn_reset_pos,
        orient_cards,
        zero_cards,
        custom_steps,
        unit_pills,
        calib_steps,
        len_pills,
        btn_opacity,
    }
}

pub fn ruler_settings_hover_id(area: Rect, pos: Point) -> u8 {
    let rr = build_ruler_tab_rects(area);
    if rr.btn_toggle.contains(pos) {
        return 1;
    }
    if rr.btn_lead_padding.contains(pos) {
        return 2;
    }
    if rr.btn_reset_pos.contains(pos) {
        return 3;
    }
    if rr.btn_opacity.contains(pos) {
        return 4;
    }
    for (i, x) in rr.orient_cards.iter().enumerate() {
        if x.contains(pos) {
            return 10 + i as u8;
        }
    }
    for (i, x) in rr.zero_cards.iter().enumerate() {
        if x.contains(pos) {
            return 20 + i as u8;
        }
    }
    for (i, x) in rr.custom_steps.iter().enumerate() {
        if x.contains(pos) {
            return 30 + i as u8;
        }
    }
    for (i, x) in rr.unit_pills.iter().enumerate() {
        if x.contains(pos) {
            return 40 + i as u8;
        }
    }
    for (i, x) in rr.calib_steps.iter().enumerate() {
        if x.contains(pos) {
            return 50 + i as u8;
        }
    }
    for (i, x) in rr.len_pills.iter().enumerate() {
        if x.contains(pos) {
            return 60 + i as u8;
        }
    }
    0
}

pub fn handle_ruler_settings_wheel(
    area: Rect,
    pos: Point,
    delta_y: f32,
    cfg: &mut RulerConfig,
) -> bool {
    let rr = build_ruler_tab_rects(area);
    if !rr.btn_opacity.contains(pos) {
        return false;
    }
    let delta = if delta_y > 0.0 { 0.05 } else { -0.05 };
    cfg.opacity = (cfg.opacity + delta).clamp(0.55, 0.98);
    true
}

pub fn handle_ruler_settings_click(
    area: Rect,
    pos: Point,
    cfg: &mut RulerConfig,
    work_area: Rect,
) -> RulerSettingsClickOutcome {
    let rr = build_ruler_tab_rects(area);
    if rr.btn_toggle.contains(pos) {
        return RulerSettingsClickOutcome::ToggleEnabled;
    }
    if rr.btn_lead_padding.contains(pos) {
        cfg.zero_lead_padding = !cfg.zero_lead_padding;
        return RulerSettingsClickOutcome::ConfigChanged;
    }
    if rr.btn_reset_pos.contains(pos) {
        cfg.pos_x = None;
        cfg.pos_y = None;
        return RulerSettingsClickOutcome::ResetPosition;
    }
    if rr.orient_cards[0].contains(pos) {
        cfg.orientation = RulerOrientation::Horizontal;
        return RulerSettingsClickOutcome::ConfigChanged;
    }
    if rr.orient_cards[1].contains(pos) {
        cfg.orientation = RulerOrientation::Vertical;
        return RulerSettingsClickOutcome::ConfigChanged;
    }
    if rr.zero_cards[0].contains(pos) {
        cfg.zero_origin = RulerZeroOrigin::Start;
        return RulerSettingsClickOutcome::ConfigChanged;
    }
    if rr.zero_cards[1].contains(pos) {
        cfg.zero_origin = RulerZeroOrigin::Center;
        return RulerSettingsClickOutcome::ConfigChanged;
    }
    if rr.zero_cards[2].contains(pos) {
        cfg.zero_origin = RulerZeroOrigin::End;
        return RulerSettingsClickOutcome::ConfigChanged;
    }
    if rr.zero_cards[3].contains(pos) {
        let len = cfg.length_px as i32;
        let cm_px = px_per_cm(
            raw_dpi_for_point_or_primary(cfg.pos_x.zip(cfg.pos_y), cfg.orientation),
            cfg.cm_scale_factor,
        );
        let lead_px = zero_lead_padding_px(cfg.unit, cm_px, cfg.zero_lead_padding);
        let cur = resolved_zero_px_with_padding(cfg.zero_origin, len, lead_px);
        cfg.zero_origin = RulerZeroOrigin::Custom(cur);
        return RulerSettingsClickOutcome::ConfigChanged;
    }
    if rr.btn_opacity.contains(pos) {
        cfg.opacity = if cfg.opacity < 0.80 {
            0.90
        } else if cfg.opacity < 0.94 {
            0.96
        } else {
            0.72
        };
        return RulerSettingsClickOutcome::ConfigChanged;
    }
    for (i, d) in RULER_ZERO_STEP_DELTAS.iter().enumerate() {
        if rr.custom_steps[i].contains(pos) {
            let len = cfg.length_px as i32;
            let cm_px = px_per_cm(
                raw_dpi_for_point_or_primary(cfg.pos_x.zip(cfg.pos_y), cfg.orientation),
                cfg.cm_scale_factor,
            );
            let lead_px = zero_lead_padding_px(cfg.unit, cm_px, cfg.zero_lead_padding);
            let cur = resolved_zero_px_with_padding(cfg.zero_origin, len, lead_px);
            cfg.zero_origin = RulerZeroOrigin::Custom((cur + *d).clamp(0, (len - 1).max(0)));
            return RulerSettingsClickOutcome::ConfigChanged;
        }
    }
    if rr.unit_pills[0].contains(pos) {
        cfg.unit = RulerUnit::Cm;
        return RulerSettingsClickOutcome::ConfigChanged;
    }
    if rr.unit_pills[1].contains(pos) {
        cfg.unit = RulerUnit::Px;
        return RulerSettingsClickOutcome::ConfigChanged;
    }
    for (i, (delta_opt, _)) in RULER_CM_CALIB_STEPS.iter().enumerate() {
        if rr.calib_steps[i].contains(pos) {
            cfg.cm_scale_factor = match delta_opt {
                Some(d) => (cfg.cm_scale_factor + *d).clamp(RULER_CM_SCALE_MIN, RULER_CM_SCALE_MAX),
                None => 1.0,
            };
            return RulerSettingsClickOutcome::ConfigChanged;
        }
    }
    let full_len = match cfg.orientation {
        RulerOrientation::Horizontal => work_area.width as u32,
        RulerOrientation::Vertical => work_area.height as u32,
    };
    match cfg.unit {
        RulerUnit::Cm => {
            let cm_px = px_per_cm(
                raw_dpi_for_point_or_primary(cfg.pos_x.zip(cfg.pos_y), cfg.orientation),
                cfg.cm_scale_factor,
            );
            for (i, (preset_cm, _)) in RULER_CM_LENGTH_PRESETS.iter().enumerate() {
                if rr.len_pills[i].contains(pos) {
                    let target_len = preset_cm
                        .map(|cm| (cm * cm_px).round() as u32)
                        .unwrap_or(full_len);
                    cfg.length_px = target_len.clamp(RULER_MIN_LEN_PX, RULER_MAX_LEN_PX);
                    return RulerSettingsClickOutcome::ConfigChanged;
                }
            }
        }
        RulerUnit::Px => {
            for (i, (preset, _)) in RULER_LENGTH_PRESETS.iter().enumerate() {
                if rr.len_pills[i].contains(pos) {
                    let target_len = preset.unwrap_or(full_len);
                    cfg.length_px = target_len.clamp(RULER_MIN_LEN_PX, RULER_MAX_LEN_PX);
                    return RulerSettingsClickOutcome::ConfigChanged;
                }
            }
        }
    }
    RulerSettingsClickOutcome::None
}

#[allow(clippy::too_many_arguments)]
pub fn paint_ruler_settings(
    canvas: &mut D2DCanvas<'_>,
    area: Rect,
    cfg: &RulerConfig,
    cursor_pos: Option<Point>,
    dark: bool,
    row_bg: Color,
    border: Color,
    text_primary: Color,
    text_muted: Color,
) {
    let rr = build_ruler_tab_rects(area);
    let x = area.x + 20.0;
    let w = area.width - 40.0;
    let accent = Color::from_hex(0x0284C7);
    let accent_hi = Color::from_hex(0x38BDF8);
    let amber = Color::from_hex(0xF59E0B);

    // 1. Hero Toggle + Reset Position
    let tog_hov = cursor_pos.is_some_and(|p| rr.btn_toggle.contains(p));
    canvas.fill_rounded_rect(
        rr.btn_toggle,
        CornerRadius::uniform(10.0),
        if cfg.enabled {
            if tog_hov {
                Color::from_hex(0x047857)
            } else {
                Color::from_hex(0x059669)
            }
        } else if tog_hov {
            Color::from_hex(0x0369A1)
        } else {
            accent
        },
    );
    canvas.draw_text(
        if cfg.enabled {
            "屏幕标尺显示中 · 点击关闭并释放内存 (Ctrl+Alt+L)"
        } else {
            "立即打开高精度屏幕标尺 (Ctrl+Alt+L)"
        },
        rr.btn_toggle,
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 12.8,
            weight: FontWeight::Regular,
            color: Color::WHITE,
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    let pad_hov = cursor_pos.is_some_and(|p| rr.btn_lead_padding.contains(p));
    canvas.fill_rounded_rect(
        rr.btn_lead_padding,
        CornerRadius::uniform(10.0),
        if cfg.zero_lead_padding {
            amber.with_alpha(if dark { 0.22 } else { 0.16 })
        } else if pad_hov {
            accent.with_alpha(0.18)
        } else {
            row_bg
        },
    );
    canvas.stroke_rounded_rect(
        rr.btn_lead_padding,
        CornerRadius::uniform(10.0),
        if cfg.zero_lead_padding {
            amber
        } else if pad_hov {
            accent_hi
        } else {
            border
        },
        if cfg.zero_lead_padding { 1.3 } else { 1.0 },
    );
    canvas.draw_text(
        if cfg.zero_lead_padding {
            "0前留白：开"
        } else {
            "0前留白：关"
        },
        rr.btn_lead_padding,
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.6,
            weight: FontWeight::Regular,
            color: if cfg.zero_lead_padding {
                amber
            } else {
                text_primary
            },
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    let rst_hov = cursor_pos.is_some_and(|p| rr.btn_reset_pos.contains(p));
    canvas.fill_rounded_rect(
        rr.btn_reset_pos,
        CornerRadius::uniform(10.0),
        if rst_hov { accent.with_alpha(0.18) } else { row_bg },
    );
    canvas.stroke_rounded_rect(
        rr.btn_reset_pos,
        CornerRadius::uniform(10.0),
        if rst_hov { accent_hi } else { border },
        1.0,
    );
    canvas.draw_text(
        "重置位置",
        rr.btn_reset_pos,
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 12.0,
            weight: FontWeight::Regular,
            color: text_primary,
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    // 2. Orientation cards
    canvas.draw_text(
        "标尺方向",
        Rect::new(x, rr.orient_cards[0].y - 24.0, 200.0, 18.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.8,
            weight: FontWeight::Regular,
            color: text_muted,
            ..Default::default()
        },
    );
    let orient_meta = [
        (
            RulerOrientation::Horizontal,
            "横向标尺",
            "水平贴边测量元素宽度与间距",
        ),
        (
            RulerOrientation::Vertical,
            "竖向标尺",
            "垂直贴边测量元素高度与行距",
        ),
    ];
    for (idx, (ori, title, desc)) in orient_meta.iter().enumerate() {
        let rc = rr.orient_cards[idx];
        let active = cfg.orientation == *ori;
        let hov = cursor_pos.is_some_and(|p| rc.contains(p));
        canvas.fill_rounded_rect(rc, CornerRadius::uniform(11.0), row_bg);
        canvas.stroke_rounded_rect(
            rc,
            CornerRadius::uniform(11.0),
            if active {
                accent_hi
            } else if hov {
                accent_hi.with_alpha(0.55)
            } else {
                border
            },
            if active { 1.5 } else { 1.0 },
        );

        let icon_box = Rect::new(rc.x + 14.0, rc.y + 12.0, 56.0, 56.0);
        canvas.fill_rounded_rect(
            icon_box,
            CornerRadius::uniform(9.0),
            if active {
                accent.with_alpha(0.16)
            } else {
                border.with_alpha(if dark { 0.25 } else { 0.30 })
            },
        );
        let stroke_c = if active { accent_hi } else { text_muted };
        if *ori == RulerOrientation::Horizontal {
            let bar = Rect::new(icon_box.x + 6.0, icon_box.y + 20.0, 44.0, 16.0);
            canvas.stroke_rounded_rect(bar, CornerRadius::uniform(2.0), stroke_c, 1.1);
            for t in 0..=4 {
                let tx = bar.x + 6.0 + t as f32 * 8.0;
                let th = if t % 2 == 0 { 6.5 } else { 4.0 };
                canvas.draw_line(
                    Point::new(tx, bar.y),
                    Point::new(tx, bar.y + th),
                    if t == 0 { amber } else { stroke_c },
                    1.1,
                );
            }
        } else {
            let bar = Rect::new(icon_box.x + 20.0, icon_box.y + 6.0, 16.0, 44.0);
            canvas.stroke_rounded_rect(bar, CornerRadius::uniform(2.0), stroke_c, 1.1);
            for t in 0..=4 {
                let ty = bar.y + 6.0 + t as f32 * 8.0;
                let tw = if t % 2 == 0 { 6.5 } else { 4.0 };
                canvas.draw_line(
                    Point::new(bar.x, ty),
                    Point::new(bar.x + tw, ty),
                    if t == 0 { amber } else { stroke_c },
                    1.1,
                );
            }
        }

        canvas.draw_text(
            title,
            Rect::new(icon_box.right() + 14.0, rc.y + 18.0, rc.width - 96.0, 22.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 13.2,
                weight: FontWeight::Regular,
                color: if active { accent_hi } else { text_primary },
                ..Default::default()
            },
        );
        canvas.draw_text(
            desc,
            Rect::new(icon_box.right() + 14.0, rc.y + 42.0, rc.width - 96.0, 20.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 10.8,
                weight: FontWeight::Regular,
                color: text_muted,
                ..Default::default()
            },
        );
    }

    // 3. Zero-Origin Position selector
    canvas.draw_text(
        "零刻度位置 (0 刻度基准点)",
        Rect::new(x, rr.zero_cards[0].y - 24.0, 260.0, 18.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.8,
            weight: FontWeight::Regular,
            color: text_muted,
            ..Default::default()
        },
    );
    let raw_dpi = raw_dpi_for_point_or_primary(cfg.pos_x.zip(cfg.pos_y), cfg.orientation);
    let cm_px = px_per_cm(raw_dpi, cfg.cm_scale_factor);
    let lead_px = zero_lead_padding_px(cfg.unit, cm_px, cfg.zero_lead_padding);
    let cur_zero_px = resolved_zero_px_with_padding(cfg.zero_origin, cfg.length_px as i32, lead_px);
    let is_h = cfg.orientation == RulerOrientation::Horizontal;
    let zero_meta = [
        (
            matches!(cfg.zero_origin, RulerZeroOrigin::Start),
            if is_h { "左端起点" } else { "顶端起点" },
            "0 px",
        ),
        (
            matches!(cfg.zero_origin, RulerZeroOrigin::Center),
            "居中双向",
            "N · 0 · N",
        ),
        (
            matches!(cfg.zero_origin, RulerZeroOrigin::End),
            if is_h { "右端终点" } else { "底端终点" },
            "反向测量",
        ),
        (
            matches!(cfg.zero_origin, RulerZeroOrigin::Custom(_)),
            "自定义偏移",
            "双击刻度亦可",
        ),
    ];
    for (idx, (active, title, sub)) in zero_meta.iter().enumerate() {
        let rc = rr.zero_cards[idx];
        let hov = cursor_pos.is_some_and(|p| rc.contains(p));
        canvas.fill_rounded_rect(
            rc,
            CornerRadius::uniform(9.0),
            if *active {
                amber.with_alpha(if dark { 0.18 } else { 0.12 })
            } else if hov {
                amber.with_alpha(0.08)
            } else {
                row_bg
            },
        );
        canvas.stroke_rounded_rect(
            rc,
            CornerRadius::uniform(9.0),
            if *active {
                amber
            } else if hov {
                amber.with_alpha(0.55)
            } else {
                border
            },
            if *active { 1.4 } else { 1.0 },
        );
        canvas.draw_text(
            title,
            Rect::new(rc.x + 8.0, rc.y + 10.0, rc.width - 16.0, 20.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 12.2,
                weight: FontWeight::Regular,
                color: if *active { amber } else { text_primary },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        canvas.draw_text(
            sub,
            Rect::new(rc.x + 8.0, rc.y + 32.0, rc.width - 16.0, 16.0),
            &TextStyle {
                font_family: "Consolas".into(),
                font_size: 10.0,
                weight: FontWeight::Regular,
                color: text_muted,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    // Fine-tune custom zero offset strip
    let step_strip = Rect::new(x, rr.custom_steps[0].y - 4.0, w, 32.0);
    canvas.fill_rounded_rect(step_strip, CornerRadius::uniform(8.0), row_bg);
    canvas.stroke_rounded_rect(
        step_strip,
        CornerRadius::uniform(8.0),
        border.with_alpha(0.6),
        1.0,
    );
    let zero_summary = match cfg.unit {
        RulerUnit::Cm => format!(
            "零刻度偏移: {:.2} cm ({cur_zero_px} px)",
            cur_zero_px as f32 / cm_px
        ),
        RulerUnit::Px => format!("零刻度偏移: {cur_zero_px} px / {} px", cfg.length_px),
    };
    canvas.draw_text(
        &zero_summary,
        Rect::new(step_strip.x + 12.0, step_strip.y, 260.0, step_strip.height),
        &TextStyle {
            font_family: "Consolas".into(),
            font_size: 11.0,
            weight: FontWeight::Regular,
            color: text_primary,
            ..Default::default()
        },
    );
    for (idx, lbl) in RULER_ZERO_STEP_LABELS.iter().enumerate() {
        let rc = rr.custom_steps[idx];
        let hov = cursor_pos.is_some_and(|p| rc.contains(p));
        canvas.fill_rounded_rect(
            rc,
            CornerRadius::uniform(6.0),
            if hov {
                accent.with_alpha(0.22)
            } else if dark {
                Color::from_hex(0x111827)
            } else {
                Color::WHITE
            },
        );
        canvas.stroke_rounded_rect(
            rc,
            CornerRadius::uniform(6.0),
            if hov { accent_hi } else { border },
            0.9,
        );
        canvas.draw_text(
            lbl,
            rc,
            &TextStyle {
                font_family: "Consolas".into(),
                font_size: 10.6,
                weight: FontWeight::Regular,
                color: text_primary,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    // 4. Unit selector & physical cm calibration strip
    canvas.draw_text(
        &format!(
            "测量单位与物理校准 · 屏幕 {:.0} DPI (1 cm ≈ {:.1} px · 校准 {:.0}% · 银行卡宽 8.56 cm)",
            raw_dpi,
            cm_px,
            cfg.cm_scale_factor.clamp(RULER_CM_SCALE_MIN, RULER_CM_SCALE_MAX) * 100.0
        ),
        Rect::new(x, rr.unit_pills[0].y - 22.0, w, 18.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.4,
            weight: FontWeight::Regular,
            color: text_muted,
            ..Default::default()
        },
    );
    let unit_meta = [
        (RulerUnit::Cm, "厘米 (cm)"),
        (RulerUnit::Px, "像素 (px)"),
    ];
    for (idx, (unit, lbl)) in unit_meta.iter().enumerate() {
        let rc = rr.unit_pills[idx];
        let active = cfg.unit == *unit;
        let hov = cursor_pos.is_some_and(|p| rc.contains(p));
        canvas.fill_rounded_rect(
            rc,
            CornerRadius::uniform(8.0),
            if active {
                accent
            } else if hov {
                accent.with_alpha(0.18)
            } else {
                row_bg
            },
        );
        canvas.stroke_rounded_rect(
            rc,
            CornerRadius::uniform(8.0),
            if active { accent_hi } else { border },
            1.0,
        );
        canvas.draw_text(
            lbl,
            rc,
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 11.6,
                weight: FontWeight::Regular,
                color: if active { Color::WHITE } else { text_primary },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }
    let cal_strip_x = rr.unit_pills[1].right() + 10.0;
    let cal_strip = Rect::new(
        cal_strip_x,
        rr.unit_pills[0].y,
        (x + w - cal_strip_x).max(200.0),
        rr.unit_pills[0].height,
    );
    canvas.fill_rounded_rect(cal_strip, CornerRadius::uniform(8.0), row_bg);
    canvas.stroke_rounded_rect(
        cal_strip,
        CornerRadius::uniform(8.0),
        border.with_alpha(0.6),
        1.0,
    );
    canvas.draw_text(
        "厘米校准",
        Rect::new(cal_strip.x + 10.0, cal_strip.y, 70.0, cal_strip.height),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.0,
            weight: FontWeight::Regular,
            color: text_muted,
            ..Default::default()
        },
    );
    for (idx, (_, lbl)) in RULER_CM_CALIB_STEPS.iter().enumerate() {
        let rc = rr.calib_steps[idx];
        let hov = cursor_pos.is_some_and(|p| rc.contains(p));
        canvas.fill_rounded_rect(
            rc,
            CornerRadius::uniform(6.0),
            if hov {
                accent.with_alpha(0.22)
            } else if dark {
                Color::from_hex(0x111827)
            } else {
                Color::WHITE
            },
        );
        canvas.stroke_rounded_rect(
            rc,
            CornerRadius::uniform(6.0),
            if hov { accent_hi } else { border },
            0.9,
        );
        canvas.draw_text(
            lbl,
            rc,
            &TextStyle {
                font_family: "Consolas".into(),
                font_size: 10.4,
                weight: FontWeight::Regular,
                color: text_primary,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    // 5. Length presets & opacity
    let len_header = match cfg.unit {
        RulerUnit::Cm => format!(
            "标尺长度 (当前 {:.1} cm · {} px)",
            cfg.length_px as f32 / cm_px,
            cfg.length_px
        ),
        RulerUnit::Px => format!("标尺长度 (1:1 物理像素 · 当前 {} px)", cfg.length_px),
    };
    canvas.draw_text(
        &len_header,
        Rect::new(x, rr.len_pills[0].y - 22.0, 360.0, 18.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.8,
            weight: FontWeight::Regular,
            color: text_muted,
            ..Default::default()
        },
    );
    for idx in 0..4 {
        let rc = rr.len_pills[idx];
        let (active, lbl) = match cfg.unit {
            RulerUnit::Cm => {
                let (val_cm, l) = RULER_CM_LENGTH_PRESETS[idx];
                let hit = val_cm.is_some_and(|cm| {
                    let target = (cm * cm_px).round() as i32;
                    (cfg.length_px as i32 - target).abs() <= 2
                });
                (hit, l)
            }
            RulerUnit::Px => {
                let (val, l) = RULER_LENGTH_PRESETS[idx];
                (val.is_some_and(|v| cfg.length_px == v), l)
            }
        };
        let hov = cursor_pos.is_some_and(|p| rc.contains(p));
        canvas.fill_rounded_rect(
            rc,
            CornerRadius::uniform(8.0),
            if active {
                accent
            } else if hov {
                accent.with_alpha(0.18)
            } else {
                row_bg
            },
        );
        canvas.stroke_rounded_rect(
            rc,
            CornerRadius::uniform(8.0),
            if active { accent_hi } else { border },
            1.0,
        );
        canvas.draw_text(
            lbl,
            rc,
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 11.6,
                weight: FontWeight::Regular,
                color: if active { Color::WHITE } else { text_primary },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    let op_hov = cursor_pos.is_some_and(|p| rr.btn_opacity.contains(p));
    canvas.fill_rounded_rect(
        rr.btn_opacity,
        CornerRadius::uniform(8.0),
        if op_hov { accent.with_alpha(0.18) } else { row_bg },
    );
    canvas.stroke_rounded_rect(
        rr.btn_opacity,
        CornerRadius::uniform(8.0),
        if op_hov { accent_hi } else { border },
        1.0,
    );
    canvas.draw_text(
        &format!("透明度 {:.0}%", cfg.opacity * 100.0),
        rr.btn_opacity,
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.6,
            weight: FontWeight::Regular,
            color: text_primary,
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    // 6. Interaction & Zero-Idle-Memory Guide Footer
    let foot = Rect::new(
        x,
        rr.len_pills[0].bottom() + 18.0,
        w,
        (area.bottom() - rr.len_pills[0].bottom() - 32.0).max(58.0),
    );
    canvas.fill_rounded_rect(foot, CornerRadius::uniform(10.0), row_bg);
    canvas.stroke_rounded_rect(
        foot,
        CornerRadius::uniform(10.0),
        border.with_alpha(0.55),
        1.0,
    );
    canvas.draw_text(
        "交互说明：  拖拽标尺移动 · 拖拽两端缩放 · R/Space 切方向 · U 切单位(cm/px) · 滚轮调长度 / Ctrl+滚轮调透明度\n双击刻度线设 0 刻度 · 右键快捷菜单 · 默认关闭不占内存，关闭时立即销毁窗口并回收显存",
        Rect::new(
            foot.x + 14.0,
            foot.y + 12.0,
            foot.width - 28.0,
            foot.height - 18.0,
        ),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.0,
            weight: FontWeight::Regular,
            color: text_muted,
            top_aligned: true,
            ..Default::default()
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ruler_physical_dims_preserves_exact_pixel_length() {
        let mut cfg = RulerConfig::default();
        assert!(!cfg.enabled);
        cfg.length_px = 720;
        cfg.orientation = RulerOrientation::Horizontal;
        assert_eq!(ruler_physical_dims(&cfg, 1.0), (720, 84));
        assert_eq!(ruler_physical_dims(&cfg, 1.5), (720, 126));
        assert_eq!(ruler_physical_dims(&cfg, 3.5), (720, 294));

        cfg.orientation = RulerOrientation::Vertical;
        assert_eq!(ruler_physical_dims(&cfg, 1.25), (110, 720));
    }

    #[test]
    fn format_distance_never_outputs_negative_sign() {
        assert_eq!(format_px_distance(0), "0 px");
        assert_eq!(format_px_distance(128), "128 px");
        assert_eq!(format_px_distance(-42), "42 px");
        assert_eq!(format_cm_distance(0.0), "0.00 cm");
        assert_eq!(format_cm_distance(8.56), "8.56 cm");
        assert_eq!(format_cm_distance(-2.345), "2.35 cm");
    }

    #[test]
    fn px_per_cm_respects_raw_dpi_and_calibration_clamps() {
        // 96 DPI -> 96 / 2.54 ≈ 37.795 px/cm
        let p96 = px_per_cm(96.0, 1.0);
        assert!((p96 - 37.795277).abs() < 1e-3);
        // +10% calibration
        let p_cal = px_per_cm(96.0, 1.1);
        assert!((p_cal - p96 * 1.1).abs() < 1e-3);
        // Clamping extreme & non-finite factors
        assert!((px_per_cm(96.0, 0.1) - p96 * RULER_CM_SCALE_MIN).abs() < 1e-3);
        assert!((px_per_cm(96.0, 5.0) - p96 * RULER_CM_SCALE_MAX).abs() < 1e-3);
        assert!((px_per_cm(f32::NAN, f32::NAN) - p96).abs() < 1e-3);
    }

    #[test]
    fn zero_lead_padding_shifts_zero_and_blanks_front_zone() {
        assert_eq!(zero_lead_padding_px(RulerUnit::Cm, 40.0, false), 0);
        assert_eq!(zero_lead_padding_px(RulerUnit::Cm, 40.0, true), 20);
        assert_eq!(zero_lead_padding_px(RulerUnit::Px, 40.0, true), 20);

        // Start origin shifted inward by 20px, pixels 0..20 are blank
        let z_start = resolved_zero_px_with_padding(RulerZeroOrigin::Start, 720, 20);
        assert_eq!(z_start, 20);
        assert!(is_in_lead_blank_zone(RulerZeroOrigin::Start, 0, z_start, true));
        assert!(is_in_lead_blank_zone(RulerZeroOrigin::Start, 19, z_start, true));
        assert!(!is_in_lead_blank_zone(RulerZeroOrigin::Start, 20, z_start, true));
        assert!(!is_in_lead_blank_zone(RulerZeroOrigin::Start, 0, z_start, false));

        // End origin shifted inward by 20px from right end, pixels > z_end are blank
        let z_end = resolved_zero_px_with_padding(RulerZeroOrigin::End, 720, 20);
        assert_eq!(z_end, 699);
        assert!(is_in_lead_blank_zone(RulerZeroOrigin::End, 710, z_end, true));
        assert!(!is_in_lead_blank_zone(RulerZeroOrigin::End, 699, z_end, true));
        assert!(!is_in_lead_blank_zone(RulerZeroOrigin::End, 500, z_end, true));

        // Center and Custom stay bidirectional
        assert!(!is_in_lead_blank_zone(RulerZeroOrigin::Center, 10, 360, true));
        assert!(!is_in_lead_blank_zone(RulerZeroOrigin::Custom(200), 10, 200, true));
    }

    #[test]
    fn label_stride_adapts_to_high_dpi() {
        assert_eq!(label_stride_px(1.0, RulerOrientation::Horizontal), 50);
        assert_eq!(label_stride_px(1.25, RulerOrientation::Horizontal), 50);
        assert_eq!(label_stride_px(1.5, RulerOrientation::Horizontal), 100);
        assert_eq!(label_stride_px(2.0, RulerOrientation::Horizontal), 100);
        assert_eq!(label_stride_px(3.0, RulerOrientation::Horizontal), 200);
        assert_eq!(label_stride_px(2.0, RulerOrientation::Vertical), 50);
        assert_eq!(label_stride_px(3.0, RulerOrientation::Vertical), 100);
    }

    #[test]
    fn edge_resizable_matches_zero_origin() {
        assert!(!edge_resizable(RulerZeroOrigin::Start, ResizeEdge::Start));
        assert!(edge_resizable(RulerZeroOrigin::Start, ResizeEdge::End));
        assert!(edge_resizable(RulerZeroOrigin::End, ResizeEdge::Start));
        assert!(!edge_resizable(RulerZeroOrigin::End, ResizeEdge::End));
        assert!(edge_resizable(RulerZeroOrigin::Center, ResizeEdge::Start));
        assert!(edge_resizable(RulerZeroOrigin::Center, ResizeEdge::End));
        assert!(edge_resizable(RulerZeroOrigin::Custom(100), ResizeEdge::Start));
        assert!(edge_resizable(RulerZeroOrigin::Custom(100), ResizeEdge::End));
    }

    #[test]
    fn anchored_resize_keeps_zero_tick_fixed_and_clamps() {
        // Growing 720 -> 900
        assert_eq!(
            anchored_resize_span(200, 720, 900, RulerZeroOrigin::Start, 0, 1920),
            (200, 900)
        );
        let (s2, l2) = anchored_resize_span(200, 720, 900, RulerZeroOrigin::End, 0, 1920);
        assert_eq!((s2, l2), (20, 900));
        assert_eq!(s2 + l2, 920);

        let (s3, l3) = anchored_resize_span(200, 720, 900, RulerZeroOrigin::Center, 0, 1920);
        assert_eq!((s3, l3), (110, 900));
        assert_eq!(s3 + l3 / 2, 560);

        // Shrinking 720 -> 400
        assert_eq!(
            anchored_resize_span(200, 720, 400, RulerZeroOrigin::End, 0, 1920),
            (520, 400)
        );
        assert_eq!(
            anchored_resize_span(200, 720, 400, RulerZeroOrigin::Custom(150), 0, 1920),
            (200, 400)
        );

        // Work-area & min/max clamping
        assert_eq!(
            anchored_resize_span(1500, 400, 800, RulerZeroOrigin::Start, 0, 1920),
            (1120, 800)
        );
        assert_eq!(
            anchored_resize_span(200, 720, 50, RulerZeroOrigin::Start, 0, 1920),
            (200, RULER_MIN_LEN_PX as i32)
        );
    }

    #[test]
    fn drag_resize_respects_work_area_and_custom_zero_anchor() {
        // End-edge growth stops at monitor right edge (1920)
        let (s, l, cz) = drag_resize_span(
            1200,
            1700,
            500,
            1200,
            RulerZeroOrigin::Start,
            ResizeEdge::End,
            0,
            1920,
        );
        assert_eq!((s, l, cz), (1200, 720, None));

        // Start-edge growth stops at monitor left edge (0)
        let (s, l, cz) = drag_resize_span(
            100,
            600,
            -300,
            599,
            RulerZeroOrigin::End,
            ResizeEdge::Start,
            0,
            1920,
        );
        assert_eq!((s, l, cz), (0, 600, None));

        // Custom(400) shrinking End edge cannot pass zero_screen (start + 400)
        let (s, l, cz) = drag_resize_span(
            100,
            820,
            -500,
            500,
            RulerZeroOrigin::Custom(400),
            ResizeEdge::End,
            0,
            1920,
        );
        assert_eq!(s, 100);
        assert_eq!(l, 401);
        assert_eq!(cz, None);

        // Custom(200) shrinking Start edge cannot pass zero_screen (300) and updates offset cleanly
        let (s, l, cz) = drag_resize_span(
            100,
            820,
            400,
            300,
            RulerZeroOrigin::Custom(200),
            ResizeEdge::Start,
            0,
            1920,
        );
        assert_eq!(s, 300);
        assert_eq!(l, 520);
        assert_eq!(cz, Some(0));

        // Center-mode symmetric clamping near right edge
        let (s, l, cz) = drag_resize_span(
            1300,
            1800,
            300,
            1550,
            RulerZeroOrigin::Center,
            ResizeEdge::End,
            0,
            1920,
        );
        assert_eq!(s + l / 2, 1550);
        assert!(s + l <= 1920);
        assert_eq!(cz, None);
    }

    #[test]
    fn narrow_high_dpi_controls_keep_close_button_inside_bounds() {
        // 260px at 200% DPI = 130 DIP wide
        let c = build_ruler_controls(Size::new(130.0, 84.0), RulerOrientation::Horizontal);
        assert!(c.btn_close.right() <= 130.0 - EDGE_GRAB_DIP);
        assert!(c.btn_close.x >= EDGE_GRAB_DIP);
        assert!(c.btn_zero.right() <= c.end_edge.x);

        // 260px at 300% DPI = 86.7 DIP wide
        let c3 = build_ruler_controls(Size::new(86.7, 84.0), RulerOrientation::Horizontal);
        assert_eq!(c3.btn_orient.width, 0.0);
        assert_eq!(c3.btn_zero.width, 0.0);
        assert!(c3.btn_close.right() <= 86.7 - EDGE_GRAB_DIP);
    }
}
