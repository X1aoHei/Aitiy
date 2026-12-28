use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aitiy_config::{RulerConfig, RulerOrientation, RulerZeroOrigin};
use aitiy_platform_win32::{show_ruler_context_menu, HookSharedFlags, RulerMenuCommand};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
};
use zui_backend_win32::{D2DCanvas, Win32Window, WindowDelegate};
use zui_core::{
    Color, CornerRadius, CursorIcon, Event, EventCtx, EventResponse, MouseButton, MouseEventKind,
    Point, Rect, Size, WindowCommand,
};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextStyle, WindowConfig};

const WM_EXITSIZEMOVE: u32 = 0x0232;
pub const RULER_MIN_LEN_PX: u32 = 260;
pub const RULER_MAX_LEN_PX: u32 = 3840;
const RULER_BREADTH_H_DIP: f32 = 84.0;
const RULER_BREADTH_V_DIP: f32 = 88.0;
const EDGE_GRAB_DIP: f32 = 9.0;

pub enum RulerHostAction {
    ConfigChanged(RulerConfig),
    OpenSettingsTab,
    CloseRequested,
}

pub struct RulerSharedState {
    pub config: RulerConfig,
    pub dark_mode: bool,
}

impl RulerSharedState {
    pub fn new(config: RulerConfig, dark_mode: bool) -> Self {
        Self { config, dark_mode }
    }
}

/// Computes physical window `(width, height)` for the ruler at `dpi_scale` so the major axis
/// equals `length_px` in exact 1:1 physical screen pixels.
pub fn ruler_physical_dims(cfg: &RulerConfig, dpi_scale: f32) -> (i32, i32) {
    let len = cfg.length_px.clamp(RULER_MIN_LEN_PX, RULER_MAX_LEN_PX) as i32;
    let scale = dpi_scale.clamp(1.0, 3.0);
    match cfg.orientation {
        RulerOrientation::Horizontal => (len, (RULER_BREADTH_H_DIP * scale).round() as i32),
        RulerOrientation::Vertical => ((RULER_BREADTH_V_DIP * scale).round() as i32, len),
    }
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
    RECT {
        left: fallback.x as i32,
        top: fallback.y as i32,
        right: fallback.right() as i32,
        bottom: fallback.bottom() as i32,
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

/// Synchronizes an active floating ruler window's physical size, position, and repaint.
/// When length changes without an explicit position reset, anchors the 0-tick so only the max tick changes.
/// Returns `Some((x, y))` if the window moved while clamping inside the monitor work area.
pub fn sync_active_ruler_window(
    win: &Win32Window,
    cfg: &RulerConfig,
    work_area: Rect,
) -> Option<(i32, i32)> {
    let hwnd = win.hwnd();
    let mut moved = None;
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
        let (pw, ph) = ruler_physical_dims(cfg, scale);
        let wa = monitor_work_area_for(hwnd, work_area);
        let max_x = (wa.right - pw).max(wa.left);
        let max_y = (wa.bottom - ph).max(wa.top);

        let mut cur = RECT::default();
        let has_rect = GetWindowRect(hwnd, &mut cur).is_ok();
        let (nx, ny) = if has_rect && cfg.pos_x.is_some() && cfg.pos_y.is_some() {
            let cur_w = cur.right - cur.left;
            let cur_h = cur.bottom - cur.top;
            let same_orient = (cur_w >= cur_h && pw >= ph) || (cur_h > cur_w && ph > pw);
            if same_orient && (cur_w != pw || cur_h != ph) {
                match cfg.orientation {
                    RulerOrientation::Horizontal => {
                        let (ax, _) = anchored_resize_span(
                            cur.left,
                            cur_w,
                            pw,
                            cfg.zero_origin,
                            wa.left,
                            wa.right,
                        );
                        (ax, cur.top.clamp(wa.top, max_y))
                    }
                    RulerOrientation::Vertical => {
                        let (ay, _) = anchored_resize_span(
                            cur.top,
                            cur_h,
                            ph,
                            cfg.zero_origin,
                            wa.top,
                            wa.bottom,
                        );
                        (cur.left.clamp(wa.left, max_x), ay)
                    }
                }
            } else {
                (
                    cfg.pos_x.unwrap_or(cur.left).clamp(wa.left, max_x),
                    cfg.pos_y.unwrap_or(cur.top).clamp(wa.top, max_y),
                )
            }
        } else {
            let target_x = cfg
                .pos_x
                .unwrap_or_else(|| wa.left + (wa.right - wa.left - pw) / 2);
            let target_y = cfg
                .pos_y
                .unwrap_or_else(|| wa.top + (wa.bottom - wa.top - ph) / 2);
            (target_x.clamp(wa.left, max_x), target_y.clamp(wa.top, max_y))
        };

        let _ = SetWindowPos(
            hwnd,
            None,
            nx,
            ny,
            pw,
            ph,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        if !has_rect || nx != cur.left || ny != cur.top {
            moved = Some((nx, ny));
        }
    }
    win.invalidate();
    moved
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResizeEdge {
    Start,
    End,
}

struct ActiveResize {
    edge: ResizeEdge,
    start_cursor_phys: (i32, i32),
    start_rect: RECT,
    start_zero_screen: i32,
}

fn edge_resizable(zero_origin: RulerZeroOrigin, edge: ResizeEdge) -> bool {
    match zero_origin {
        // 0 at Start -> only the End (max-tick) edge resizes
        RulerZeroOrigin::Start => edge == ResizeEdge::End,
        // 0 at End -> only the Start (max-tick) edge resizes
        RulerZeroOrigin::End => edge == ResizeEdge::Start,
        // 0 at Center or Custom -> either outer edge resizes while anchoring 0 in place
        RulerZeroOrigin::Center | RulerZeroOrigin::Custom(_) => true,
    }
}

struct RulerControlRects {
    btn_orient: Rect,
    btn_zero: Rect,
    btn_close: Rect,
    start_edge: Rect,
    end_edge: Rect,
}

fn build_ruler_controls(size: Size, orient: RulerOrientation) -> RulerControlRects {
    match orient {
        RulerOrientation::Horizontal => {
            // Place compact controls in the lower center band (y = 41..63) so ALL top tick
            // labels (y = 19..33, including 0 / 300 / 350 / 400) remain 100% unobstructed!
            let cy = (size.height - 20.0 - 22.0).max(34.0);
            let total_w = 42.0 + 6.0 + 70.0 + 6.0 + 24.0;
            let sx = ((size.width - total_w) * 0.5).max(16.0);
            let btn_orient = Rect::new(sx, cy, 42.0, 22.0);
            let btn_zero = Rect::new(btn_orient.right() + 6.0, cy, 70.0, 22.0);
            let btn_close = Rect::new(btn_zero.right() + 6.0, cy, 24.0, 22.0);
            RulerControlRects {
                btn_orient,
                btn_zero,
                btn_close,
                start_edge: Rect::new(0.0, 0.0, EDGE_GRAB_DIP, size.height),
                end_edge: Rect::new((size.width - EDGE_GRAB_DIP).max(0.0), 0.0, EDGE_GRAB_DIP, size.height),
            }
        }
        RulerOrientation::Vertical => {
            let cx = (size.width - 42.0) * 0.5;
            let total_h = 22.0 + 6.0 + 22.0 + 6.0 + 22.0;
            let sy = ((size.height - total_h) * 0.5).max(16.0);
            let btn_orient = Rect::new(cx, sy, 42.0, 22.0);
            let btn_zero = Rect::new(cx, btn_orient.bottom() + 6.0, 42.0, 22.0);
            let btn_close = Rect::new(cx, btn_zero.bottom() + 6.0, 42.0, 22.0);
            RulerControlRects {
                btn_orient,
                btn_zero,
                btn_close,
                start_edge: Rect::new(0.0, 0.0, size.width, EDGE_GRAB_DIP),
                end_edge: Rect::new(0.0, (size.height - EDGE_GRAB_DIP).max(0.0), size.width, EDGE_GRAB_DIP),
            }
        }
    }
}

pub struct RulerWindowDelegate {
    state: Rc<RefCell<RulerSharedState>>,
    work_area: Rect,
    hwnd_raw: Rc<RefCell<isize>>,
    hook_flags: Arc<HookSharedFlags>,
    cursor_pos: Option<Point>,
    last_click: Option<(Instant, Point)>,
    resizing: Option<ActiveResize>,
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
        let sys_dpi = unsafe { GetDpiForSystem() };
        let scale = if sys_dpi == 0 {
            1.0
        } else {
            sys_dpi as f32 / 96.0
        };
        let (pw, ph) = ruler_physical_dims(&cfg, scale);
        let default_x = (work_area.x + (work_area.width - pw as f32) * 0.5)
            .max(work_area.x + 12.0) as i32;
        let default_y = (work_area.y + (work_area.height - ph as f32) * 0.5)
            .max(work_area.y + 12.0) as i32;
        let max_x = (work_area.right() as i32 - pw).max(work_area.x as i32);
        let max_y = (work_area.bottom() as i32 - ph).max(work_area.y as i32);
        let x = cfg.pos_x.unwrap_or(default_x).clamp(work_area.x as i32, max_x);
        let y = cfg.pos_y.unwrap_or(default_y).clamp(work_area.y as i32, max_y);

        let hwnd_raw = Rc::new(RefCell::new(0isize));
        let delegate = Self {
            state,
            work_area,
            hwnd_raw: Rc::clone(&hwnd_raw),
            hook_flags,
            cursor_pos: None,
            last_click: None,
            resizing: None,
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
            (dpi as f32 / 96.0).clamp(1.0, 3.0)
        }
    }

    fn apply_config_resize(&mut self, cfg: &RulerConfig) {
        let hwnd = self.current_hwnd();
        if hwnd.0.is_null() {
            return;
        }
        let scale = self.current_dpi_scale();
        let (pw, ph) = ruler_physical_dims(cfg, scale);
        let wa = monitor_work_area_for(hwnd, self.work_area);
        let max_x = (wa.right - pw).max(wa.left);
        let max_y = (wa.bottom - ph).max(wa.top);
        unsafe {
            let mut cur = RECT::default();
            let has_rect = GetWindowRect(hwnd, &mut cur).is_ok();
            let (nx, ny) = if has_rect {
                let cur_w = cur.right - cur.left;
                let cur_h = cur.bottom - cur.top;
                let same_orient = (cur_w >= cur_h && pw >= ph) || (cur_h > cur_w && ph > pw);
                if same_orient {
                    match cfg.orientation {
                        RulerOrientation::Horizontal => {
                            let (ax, _) = anchored_resize_span(
                                cur.left,
                                cur_w,
                                pw,
                                cfg.zero_origin,
                                wa.left,
                                wa.right,
                            );
                            (ax, cur.top.clamp(wa.top, max_y))
                        }
                        RulerOrientation::Vertical => {
                            let (ay, _) = anchored_resize_span(
                                cur.top,
                                cur_h,
                                ph,
                                cfg.zero_origin,
                                wa.top,
                                wa.bottom,
                            );
                            (cur.left.clamp(wa.left, max_x), ay)
                        }
                    }
                } else {
                    (cur.left.clamp(wa.left, max_x), cur.top.clamp(wa.top, max_y))
                }
            } else {
                (wa.left, wa.top)
            };
            let _ = SetWindowPos(hwnd, None, nx, ny, pw, ph, SWP_NOZORDER | SWP_NOACTIVATE);
            let mut st = self.state.borrow_mut();
            st.config.pos_x = Some(nx);
            st.config.pos_y = Some(ny);
        }
    }

    fn emit_config_changed(&mut self) {
        let cfg = self.state.borrow().config.clone();
        (self.on_action)(RulerHostAction::ConfigChanged(cfg));
    }

    fn nudge_by_pixels(&mut self, dx: i32, dy: i32) {
        let hwnd = self.current_hwnd();
        if hwnd.0.is_null() {
            return;
        }
        unsafe {
            let mut cur = RECT::default();
            if GetWindowRect(hwnd, &mut cur).is_ok() {
                let pw = cur.right - cur.left;
                let ph = cur.bottom - cur.top;
                let nx = cur.left + dx;
                let ny = cur.top + dy;
                let _ = SetWindowPos(hwnd, None, nx, ny, pw, ph, SWP_NOZORDER | SWP_NOACTIVATE);
                {
                    let mut st = self.state.borrow_mut();
                    st.config.pos_x = Some(nx);
                    st.config.pos_y = Some(ny);
                }
                self.emit_config_changed();
            }
        }
    }
}

impl WindowDelegate for RulerWindowDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, dpi_scale: f32) {
        canvas.clear(Color::TRANSPARENT);
        let (cfg, dark) = {
            let st = self.state.borrow();
            (st.config.clone(), st.dark_mode)
        };
        let scale = dpi_scale.clamp(1.0, 3.0);
        let px_unit = 1.0 / scale;
        let alpha = cfg.opacity.clamp(0.55, 0.98);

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

        let zero_col = Color::from_hex(0xF59E0B);
        let accent = Color::from_hex(0x38BDF8);

        // Sharp full-bleed precision ruler frame (no rounded corner offset so 0px sits on the exact edge!)
        let frame = Rect::new(0.0, 0.0, size.width, size.height);
        canvas.fill_rect(frame, bg);
        canvas.stroke_rect(
            Rect::new(
                px_unit * 0.5,
                px_unit * 0.5,
                (size.width - px_unit).max(1.0),
                (size.height - px_unit).max(1.0),
            ),
            border,
            px_unit,
        );

        let ctrls = build_ruler_controls(size, cfg.orientation);

        match cfg.orientation {
            RulerOrientation::Horizontal => {
                let total_px = (size.width * scale).round().max(1.0) as i32;
                let zero_px = cfg.zero_origin.resolved_px(total_px).min(total_px - 1);

                // Draw precision 1:1 physical pixel ticks along both top and bottom edges
                for px in 0..total_px {
                    let abs_d = (px - zero_px).abs();
                    if scale < 1.5 && abs_d % 2 != 0 && abs_d % 5 != 0 {
                        continue;
                    }
                    let is_zero = abs_d == 0;

                    let (len_dip, col, sw) = if is_zero {
                        (22.0, zero_col, (px_unit * 1.5).max(px_unit))
                    } else if abs_d % 100 == 0 {
                        (18.0, tick_major, px_unit)
                    } else if abs_d % 50 == 0 {
                        (13.0, tick_major.with_alpha(0.82), px_unit)
                    } else if abs_d % 10 == 0 {
                        (9.0, tick_minor, px_unit)
                    } else if abs_d % 5 == 0 {
                        (6.0, tick_minor.with_alpha(0.8), px_unit)
                    } else {
                        (3.5, tick_micro, px_unit)
                    };

                    // Snap to physical pixel center for razor-sharp 1-pixel ticks
                    let x_dip = (px as f32 + 0.5) * px_unit;
                    canvas.draw_line(
                        Point::new(x_dip, px_unit),
                        Point::new(x_dip, len_dip),
                        col,
                        sw,
                    );
                    canvas.draw_line(
                        Point::new(x_dip, size.height - px_unit),
                        Point::new(x_dip, size.height - len_dip),
                        col,
                        sw,
                    );

                    // Numeric labels at 0 and every 50px (always non-negative distance from 0, no minus sign!)
                    if is_zero || abs_d % 50 == 0 {
                        let label = if is_zero {
                            "0".to_string()
                        } else {
                            format!("{abs_d}")
                        };
                        let lbl_w = 42.0;
                        let lx = (x_dip - lbl_w * 0.5).clamp(4.0, (size.width - lbl_w - 4.0).max(4.0));
                        let lbl_rect = Rect::new(lx, 19.0, lbl_w, 14.0);
                        canvas.draw_text(
                            &label,
                            lbl_rect,
                            &TextStyle {
                                font_family: "Consolas".into(),
                                font_size: if is_zero || abs_d % 100 == 0 { 10.2 } else { 9.2 },
                                weight: FontWeight::Regular,
                                color: if is_zero {
                                    zero_col
                                } else if abs_d % 100 == 0 {
                                    text_col
                                } else {
                                    text_col.with_alpha(0.62)
                                },
                                align: TextAlign::Center,
                                ..Default::default()
                            },
                        );
                    }
                }

                // Subtle zero-origin full guide hairline
                let zx = (zero_px as f32 + 0.5) * px_unit;
                canvas.draw_line(
                    Point::new(zx, 0.0),
                    Point::new(zx, size.height),
                    zero_col.with_alpha(0.35),
                    px_unit,
                );

                // Subtle resize grip dots only on active resizable max-tick edge(s)
                for (edge, gx) in [
                    (ResizeEdge::Start, 4.5),
                    (ResizeEdge::End, size.width - 4.5),
                ] {
                    if edge_resizable(cfg.zero_origin, edge) {
                        for dy in [-6.0, 0.0, 6.0] {
                            canvas.fill_circle(
                                Point::new(gx, size.height * 0.5 + dy),
                                1.2,
                                text_col.with_alpha(0.42),
                            );
                        }
                    }
                }

                // Live 1px precision cursor indicator + non-negative readout badge
                if let Some(cp) = self.cursor_pos {
                    let over_ctrl = ctrls.btn_orient.contains(cp)
                        || ctrls.btn_zero.contains(cp)
                        || ctrls.btn_close.contains(cp);
                    if !over_ctrl && cp.x >= 0.0 && cp.x <= size.width {
                        let hover_px = (cp.x * scale).floor().clamp(0.0, (total_px - 1) as f32) as i32;
                        let hx = (hover_px as f32 + 0.5) * px_unit;
                        canvas.draw_line(
                            Point::new(hx, 0.0),
                            Point::new(hx, size.height),
                            accent,
                            px_unit,
                        );
                        let badge_txt = format_px_distance((hover_px - zero_px).abs());
                        let bw = 62.0;
                        let bh = 18.0;
                        let bx = if hx + 8.0 + bw < size.width - 10.0 {
                            hx + 8.0
                        } else {
                            (hx - bw - 8.0).max(10.0)
                        };
                        let by = size.height - 20.0 - bh;
                        let badge = Rect::new(bx, by, bw, bh);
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
                                font_size: 10.2,
                                weight: FontWeight::Regular,
                                color: Color::WHITE,
                                align: TextAlign::Center,
                                ..Default::default()
                            },
                        );
                    }
                }
            }
            RulerOrientation::Vertical => {
                let total_px = (size.height * scale).round().max(1.0) as i32;
                let zero_px = cfg.zero_origin.resolved_px(total_px).min(total_px - 1);

                for px in 0..total_px {
                    let abs_d = (px - zero_px).abs();
                    if scale < 1.5 && abs_d % 2 != 0 && abs_d % 5 != 0 {
                        continue;
                    }
                    let is_zero = abs_d == 0;

                    let (len_dip, col, sw) = if is_zero {
                        (20.0, zero_col, (px_unit * 1.5).max(px_unit))
                    } else if abs_d % 100 == 0 {
                        (16.0, tick_major, px_unit)
                    } else if abs_d % 50 == 0 {
                        (12.0, tick_major.with_alpha(0.82), px_unit)
                    } else if abs_d % 10 == 0 {
                        (8.5, tick_minor, px_unit)
                    } else if abs_d % 5 == 0 {
                        (5.5, tick_minor.with_alpha(0.8), px_unit)
                    } else {
                        (3.2, tick_micro, px_unit)
                    };

                    let y_dip = (px as f32 + 0.5) * px_unit;
                    canvas.draw_line(
                        Point::new(px_unit, y_dip),
                        Point::new(len_dip, y_dip),
                        col,
                        sw,
                    );
                    canvas.draw_line(
                        Point::new(size.width - px_unit, y_dip),
                        Point::new(size.width - len_dip, y_dip),
                        col,
                        sw,
                    );

                    if (is_zero || abs_d % 50 == 0)
                        && (is_zero || (y_dip >= 16.0 && y_dip <= size.height - 16.0))
                    {
                        let label = if is_zero {
                            "0".to_string()
                        } else {
                            format!("{abs_d}")
                        };
                        let lbl_h = 14.0;
                        let ly = (y_dip - lbl_h * 0.5)
                            .clamp(10.0, (size.height - lbl_h - 10.0).max(10.0));
                        let lbl_rect = Rect::new(18.0, ly, (size.width - 36.0).max(24.0), lbl_h);
                        let ctrl_zone = Rect::new(
                            ctrls.btn_orient.x - 4.0,
                            ctrls.btn_orient.y - 6.0,
                            ctrls.btn_orient.width + 8.0,
                            (ctrls.btn_close.bottom() - ctrls.btn_orient.y) + 12.0,
                        );
                        if !rects_overlap(lbl_rect, ctrl_zone) {
                            canvas.draw_text(
                                &label,
                                lbl_rect,
                                &TextStyle {
                                    font_family: "Consolas".into(),
                                    font_size: if is_zero || abs_d % 100 == 0 { 10.0 } else { 9.0 },
                                    weight: FontWeight::Regular,
                                    color: if is_zero {
                                        zero_col
                                    } else if abs_d % 100 == 0 {
                                        text_col
                                    } else {
                                        text_col.with_alpha(0.62)
                                    },
                                    align: TextAlign::Center,
                                    ..Default::default()
                                },
                            );
                        }
                    }
                }

                let zy = (zero_px as f32 + 0.5) * px_unit;
                canvas.draw_line(
                    Point::new(0.0, zy),
                    Point::new(size.width, zy),
                    zero_col.with_alpha(0.35),
                    px_unit,
                );

                // Subtle resize grip dots only on active resizable max-tick edge(s)
                for (edge, gy) in [
                    (ResizeEdge::Start, 4.5),
                    (ResizeEdge::End, size.height - 4.5),
                ] {
                    if edge_resizable(cfg.zero_origin, edge) {
                        for dx in [-6.0, 0.0, 6.0] {
                            canvas.fill_circle(
                                Point::new(size.width * 0.5 + dx, gy),
                                1.2,
                                text_col.with_alpha(0.42),
                            );
                        }
                    }
                }

                // Live 1px precision cursor indicator + non-negative readout badge
                if let Some(cp) = self.cursor_pos {
                    let over_ctrl = ctrls.btn_orient.contains(cp)
                        || ctrls.btn_zero.contains(cp)
                        || ctrls.btn_close.contains(cp);
                    if !over_ctrl && cp.y >= 0.0 && cp.y <= size.height {
                        let hover_px = (cp.y * scale).floor().clamp(0.0, (total_px - 1) as f32) as i32;
                        let hy = (hover_px as f32 + 0.5) * px_unit;
                        canvas.draw_line(
                            Point::new(0.0, hy),
                            Point::new(size.width, hy),
                            accent,
                            px_unit,
                        );
                        let badge_txt = format_px_distance((hover_px - zero_px).abs());
                        let bw = (size.width - 28.0).max(52.0);
                        let bh = 18.0;
                        let by = if hy + 6.0 + bh < size.height - 10.0 {
                            hy + 6.0
                        } else {
                            (hy - bh - 6.0).max(10.0)
                        };
                        let badge = Rect::new((size.width - bw) * 0.5, by, bw, bh);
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
                                font_size: 9.8,
                                weight: FontWeight::Regular,
                                color: Color::WHITE,
                                align: TextAlign::Center,
                                ..Default::default()
                            },
                        );
                    }
                }
            }
        }

        // Compact inline control pills (Orientation / Zero Origin / Close)
        let ori_hov = self.cursor_pos.is_some_and(|p| ctrls.btn_orient.contains(p));
        canvas.fill_rounded_rect(
            ctrls.btn_orient,
            CornerRadius::uniform(6.0),
            if ori_hov {
                Color::from_hex(0x0284C7)
            } else {
                pill_bg
            },
        );
        canvas.stroke_rounded_rect(
            ctrls.btn_orient,
            CornerRadius::uniform(6.0),
            if ori_hov { accent } else { pill_border },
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
                font_size: 10.2,
                weight: FontWeight::Regular,
                color: if ori_hov { Color::WHITE } else { text_col },
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        let zero_hov = self.cursor_pos.is_some_and(|p| ctrls.btn_zero.contains(p));
        canvas.fill_rounded_rect(
            ctrls.btn_zero,
            CornerRadius::uniform(6.0),
            if zero_hov {
                zero_col.with_alpha(0.88)
            } else {
                pill_bg
            },
        );
        canvas.stroke_rounded_rect(
            ctrls.btn_zero,
            CornerRadius::uniform(6.0),
            if zero_hov { zero_col } else { pill_border },
            0.9,
        );
        let zero_lbl = match cfg.orientation {
            RulerOrientation::Horizontal => format!("0:{}", cfg.zero_origin.short_label(cfg.orientation)),
            RulerOrientation::Vertical => cfg.zero_origin.short_label(cfg.orientation).to_string(),
        };
        canvas.draw_text(
            &zero_lbl,
            ctrls.btn_zero,
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 10.0,
                weight: FontWeight::Regular,
                color: if zero_hov { Color::WHITE } else { zero_col },
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        let close_hov = self.cursor_pos.is_some_and(|p| ctrls.btn_close.contains(p));
        canvas.fill_rounded_rect(
            ctrls.btn_close,
            CornerRadius::uniform(6.0),
            if close_hov {
                Color::from_hex(0xDC2626)
            } else {
                pill_bg
            },
        );
        canvas.stroke_rounded_rect(
            ctrls.btn_close,
            CornerRadius::uniform(6.0),
            if close_hov {
                Color::from_hex(0xEF4444)
            } else {
                pill_border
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
                color: if close_hov { Color::WHITE } else { text_col },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    fn on_event(&mut self, event: &Event, size: Size, ctx: &mut EventCtx) -> EventResponse {
        let orient = self.state.borrow().config.orientation;
        let ctrls = build_ruler_controls(size, orient);

        match event {
            Event::Key(k) if k.is_down => {
                let shift = unsafe { (GetAsyncKeyState(0x10) as u16 & 0x8000) != 0 };
                let step = if shift { 10 } else { 1 };
                match k.vk_code {
                    0x1B => {
                        (self.on_action)(RulerHostAction::CloseRequested);
                        return EventResponse::HANDLED;
                    }
                    0x25 => {
                        self.nudge_by_pixels(-step, 0);
                        return EventResponse::HANDLED;
                    }
                    0x27 => {
                        self.nudge_by_pixels(step, 0);
                        return EventResponse::HANDLED;
                    }
                    0x26 => {
                        self.nudge_by_pixels(0, -step);
                        return EventResponse::HANDLED;
                    }
                    0x28 => {
                        self.nudge_by_pixels(0, step);
                        return EventResponse::HANDLED;
                    }
                    0x52 | 0x20 => {
                        // R or Space: flip orientation
                        let cfg = {
                            let mut st = self.state.borrow_mut();
                            st.config.orientation = st.config.orientation.toggle();
                            st.config.clone()
                        };
                        self.apply_config_resize(&cfg);
                        self.emit_config_changed();
                        return EventResponse::HANDLED;
                    }
                    0x30 | 0x60 => {
                        // 0: reset zero origin to Start
                        self.state.borrow_mut().config.zero_origin = RulerZeroOrigin::Start;
                        self.emit_config_changed();
                        return EventResponse::HANDLED;
                    }
                    _ => {}
                }
            }
            Event::Wheel(w) => {
                let ctrl = unsafe { (GetAsyncKeyState(0x11) as u16 & 0x8000) != 0 };
                if ctrl {
                    let delta = if w.delta_y > 0.0 { 0.05 } else { -0.05 };
                    {
                        let mut st = self.state.borrow_mut();
                        st.config.opacity = (st.config.opacity + delta).clamp(0.55, 0.98);
                    }
                    self.emit_config_changed();
                    return EventResponse::HANDLED;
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
                    self.apply_config_resize(&cfg);
                    self.emit_config_changed();
                    return EventResponse::HANDLED;
                }
            }
            Event::Mouse(m) => match m.kind {
                MouseEventKind::Move => {
                    self.cursor_pos = Some(m.position);
                    let zero_origin = self.state.borrow().config.zero_origin;
                    if let Some(ref ar) = self.resizing {
                        let hwnd = self.current_hwnd();
                        let mut pt = POINT::default();
                        unsafe {
                            let _ = GetCursorPos(&mut pt);
                        }
                        let dx = pt.x - ar.start_cursor_phys.0;
                        let dy = pt.y - ar.start_cursor_phys.1;
                        let wa = monitor_work_area_for(hwnd, self.work_area);
                        let min_l = RULER_MIN_LEN_PX as i32;
                        let max_l = match orient {
                            RulerOrientation::Horizontal => {
                                (wa.right - wa.left).clamp(min_l, RULER_MAX_LEN_PX as i32)
                            }
                            RulerOrientation::Vertical => {
                                (wa.bottom - wa.top).clamp(min_l, RULER_MAX_LEN_PX as i32)
                            }
                        };
                        let (nx, ny, nw, nh, new_len, next_custom_zero) = match (orient, zero_origin, ar.edge) {
                            (RulerOrientation::Horizontal, RulerZeroOrigin::Center, edge) => {
                                let center = ar.start_zero_screen;
                                let old_half = (ar.start_rect.right - ar.start_rect.left) / 2;
                                let delta_half = if edge == ResizeEdge::End { dx } else { -dx };
                                let max_half = (center - wa.left).min(wa.right - center).min(max_l / 2);
                                let half = (old_half + delta_half).clamp(min_l / 2, max_half.max(min_l / 2));
                                let w = (half * 2).clamp(min_l, max_l);
                                let left = (center - w / 2).clamp(wa.left, (wa.right - w).max(wa.left));
                                (left, ar.start_rect.top, w, ar.start_rect.bottom - ar.start_rect.top, w as u32, None)
                            }
                            (RulerOrientation::Vertical, RulerZeroOrigin::Center, edge) => {
                                let center = ar.start_zero_screen;
                                let old_half = (ar.start_rect.bottom - ar.start_rect.top) / 2;
                                let delta_half = if edge == ResizeEdge::End { dy } else { -dy };
                                let max_half = (center - wa.top).min(wa.bottom - center).min(max_l / 2);
                                let half = (old_half + delta_half).clamp(min_l / 2, max_half.max(min_l / 2));
                                let h = (half * 2).clamp(min_l, max_l);
                                let top = (center - h / 2).clamp(wa.top, (wa.bottom - h).max(wa.top));
                                (ar.start_rect.left, top, ar.start_rect.right - ar.start_rect.left, h, h as u32, None)
                            }
                            (RulerOrientation::Horizontal, _, ResizeEdge::End) => {
                                let w = (ar.start_rect.right - ar.start_rect.left + dx)
                                    .clamp(min_l, max_l);
                                (
                                    ar.start_rect.left,
                                    ar.start_rect.top,
                                    w,
                                    ar.start_rect.bottom - ar.start_rect.top,
                                    w as u32,
                                    None,
                                )
                            }
                            (RulerOrientation::Horizontal, _, ResizeEdge::Start) => {
                                let w = (ar.start_rect.right - ar.start_rect.left - dx)
                                    .clamp(min_l, max_l);
                                let left = ar.start_rect.right - w;
                                let cz = if matches!(zero_origin, RulerZeroOrigin::Custom(_)) {
                                    Some((ar.start_zero_screen - left).clamp(0, w))
                                } else {
                                    None
                                };
                                (
                                    left,
                                    ar.start_rect.top,
                                    w,
                                    ar.start_rect.bottom - ar.start_rect.top,
                                    w as u32,
                                    cz,
                                )
                            }
                            (RulerOrientation::Vertical, _, ResizeEdge::End) => {
                                let h = (ar.start_rect.bottom - ar.start_rect.top + dy)
                                    .clamp(min_l, max_l);
                                (
                                    ar.start_rect.left,
                                    ar.start_rect.top,
                                    ar.start_rect.right - ar.start_rect.left,
                                    h,
                                    h as u32,
                                    None,
                                )
                            }
                            (RulerOrientation::Vertical, _, ResizeEdge::Start) => {
                                let h = (ar.start_rect.bottom - ar.start_rect.top - dy)
                                    .clamp(min_l, max_l);
                                let top = ar.start_rect.bottom - h;
                                let cz = if matches!(zero_origin, RulerZeroOrigin::Custom(_)) {
                                    Some((ar.start_zero_screen - top).clamp(0, h))
                                } else {
                                    None
                                };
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
                        unsafe {
                            let _ = SetWindowPos(
                                hwnd,
                                None,
                                nx,
                                ny,
                                nw,
                                nh,
                                SWP_NOZORDER | SWP_NOACTIVATE,
                            );
                        }
                        {
                            let mut st = self.state.borrow_mut();
                            st.config.length_px = new_len;
                            st.config.pos_x = Some(nx);
                            st.config.pos_y = Some(ny);
                            if let Some(cz) = next_custom_zero {
                                st.config.zero_origin = RulerZeroOrigin::Custom(cz);
                            }
                        }
                        return EventResponse::HANDLED;
                    }

                    let on_start_resize = edge_resizable(zero_origin, ResizeEdge::Start)
                        && ctrls.start_edge.contains(m.position);
                    let on_end_resize = edge_resizable(zero_origin, ResizeEdge::End)
                        && ctrls.end_edge.contains(m.position);
                    let cur = if ctrls.btn_orient.contains(m.position)
                        || ctrls.btn_zero.contains(m.position)
                        || ctrls.btn_close.contains(m.position)
                    {
                        CursorIcon::Pointer
                    } else if on_start_resize || on_end_resize {
                        match orient {
                            RulerOrientation::Horizontal => CursorIcon::ResizeEw,
                            RulerOrientation::Vertical => CursorIcon::ResizeNs,
                        }
                    } else {
                        // Dragging/moving cursor uses the sleek little hand (IDC_HAND)
                        CursorIcon::Pointer
                    };
                    ctx.push_command(WindowCommand::SetCursor(cur));
                    return EventResponse::HANDLED;
                }
                MouseEventKind::Leave => {
                    if self.resizing.is_none() && self.cursor_pos.take().is_some() {
                        return EventResponse::HANDLED;
                    }
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    if ctrls.btn_close.contains(m.position) {
                        (self.on_action)(RulerHostAction::CloseRequested);
                        return EventResponse::HANDLED;
                    }
                    if ctrls.btn_orient.contains(m.position) {
                        let cfg = {
                            let mut st = self.state.borrow_mut();
                            st.config.orientation = st.config.orientation.toggle();
                            st.config.clone()
                        };
                        self.apply_config_resize(&cfg);
                        self.emit_config_changed();
                        return EventResponse::HANDLED;
                    }
                    if ctrls.btn_zero.contains(m.position) {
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
                        }
                        let total_l = match orient {
                            RulerOrientation::Horizontal => rect.right - rect.left,
                            RulerOrientation::Vertical => rect.bottom - rect.top,
                        };
                        let origin_start = match orient {
                            RulerOrientation::Horizontal => rect.left,
                            RulerOrientation::Vertical => rect.top,
                        };
                        let start_zero_screen = origin_start + zero_origin.resolved_px(total_l);
                        self.resizing = Some(ActiveResize {
                            edge,
                            start_cursor_phys: (pt.x, pt.y),
                            start_rect: rect,
                            start_zero_screen,
                        });
                        return EventResponse::HANDLED;
                    }

                    // Double-click anywhere on the ruler body snaps 0-tick to that exact physical pixel!
                    let now = Instant::now();
                    if let Some((prev_t, prev_p)) = self.last_click {
                        let dist = (m.position.x - prev_p.x).hypot(m.position.y - prev_p.y);
                        if now.duration_since(prev_t) <= Duration::from_millis(360) && dist <= 8.0 {
                            self.last_click = None;
                            let scale = self.current_dpi_scale();
                            let click_px = match orient {
                                RulerOrientation::Horizontal => (m.position.x * scale).round() as i32,
                                RulerOrientation::Vertical => (m.position.y * scale).round() as i32,
                            };
                            let total_px = match orient {
                                RulerOrientation::Horizontal => (size.width * scale).round() as i32,
                                RulerOrientation::Vertical => (size.height * scale).round() as i32,
                            };
                            self.state.borrow_mut().config.zero_origin =
                                RulerZeroOrigin::Custom(click_px.clamp(0, total_px.max(1)));
                            self.emit_config_changed();
                            return EventResponse::HANDLED;
                        }
                    }
                    self.last_click = Some((now, m.position));
                    ctx.push_command(WindowCommand::BeginDrag);
                    return EventResponse::HANDLED;
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    if self.resizing.take().is_some() {
                        self.emit_config_changed();
                        return EventResponse::HANDLED;
                    }
                }
                MouseEventKind::Up(MouseButton::Right) => {
                    let hwnd = self.current_hwnd();
                    let (is_horiz, zmode) = {
                        let c = &self.state.borrow().config;
                        let zm = match c.zero_origin {
                            RulerZeroOrigin::Start => 0,
                            RulerZeroOrigin::Center => 1,
                            RulerZeroOrigin::End => 2,
                            RulerZeroOrigin::Custom(_) => 3,
                        };
                        (c.orientation == RulerOrientation::Horizontal, zm)
                    };
                    let scale = self.current_dpi_scale();
                    let here_px = match orient {
                        RulerOrientation::Horizontal => (m.position.x * scale).round() as i32,
                        RulerOrientation::Vertical => (m.position.y * scale).round() as i32,
                    };
                    let total_px = match orient {
                        RulerOrientation::Horizontal => (size.width * scale).round() as i32,
                        RulerOrientation::Vertical => (size.height * scale).round() as i32,
                    };

                    let prev_busy = self
                        .hook_flags
                        .overlay_busy
                        .swap(true, Ordering::AcqRel);
                    let cmd = show_ruler_context_menu(hwnd, is_horiz, zmode);
                    self.hook_flags
                        .overlay_busy
                        .store(prev_busy, Ordering::Release);

                    if let Some(c) = cmd {
                        match c {
                            RulerMenuCommand::ToggleOrientation => {
                                let cfg = {
                                    let mut st = self.state.borrow_mut();
                                    st.config.orientation = st.config.orientation.toggle();
                                    st.config.clone()
                                };
                                self.apply_config_resize(&cfg);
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
                                self.state.borrow_mut().config.zero_origin =
                                    RulerZeroOrigin::Custom(here_px.clamp(0, total_px.max(1)));
                                self.emit_config_changed();
                            }
                            RulerMenuCommand::ResetLength => {
                                let cfg = {
                                    let mut st = self.state.borrow_mut();
                                    st.config.length_px = 720;
                                    st.config.clone()
                                };
                                self.apply_config_resize(&cfg);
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
                }
                _ => {}
            },
            _ => {}
        }
        EventResponse::IGNORED
    }

    fn on_custom_message(
        &mut self,
        _hwnd: HWND,
        msg: u32,
        _wparam: usize,
        _lparam: isize,
    ) -> bool {
        if msg == WM_EXITSIZEMOVE {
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

fn format_px_distance(dist: i32) -> String {
    format!("{} px", dist.abs())
}

fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.x < b.right() && a.right() > b.x && a.y < b.bottom() && a.bottom() > b.y
}

// ================================================================================================
// Control Center "屏幕标尺" Settings Tab Layout & Painter
// ================================================================================================

pub struct RulerTabRects {
    pub btn_toggle: Rect,
    pub btn_reset_pos: Rect,
    pub orient_cards: [Rect; 2], // [Horizontal, Vertical]
    pub zero_cards: [Rect; 4],   // [Start, Center, End, Custom]
    pub custom_steps: [Rect; 6], // [-50, -10, -1, +1, +10, +50]
    pub len_pills: [Rect; 4],    // [480, 720, 1080, Full]
    pub btn_opacity: Rect,
}

pub fn build_ruler_tab_rects(area: Rect) -> RulerTabRects {
    let x = area.x + 20.0;
    let w = area.width - 40.0;

    let hero_y = area.y + 60.0;
    let btn_toggle = Rect::new(x, hero_y, (w - 122.0).max(200.0), 40.0);
    let btn_reset_pos = Rect::new(btn_toggle.right() + 12.0, hero_y, 110.0, 40.0);

    // Orientation section (2 spacious cards with live miniature vector ruler preview)
    let ori_y = hero_y + 76.0;
    let gap = 14.0;
    let ow = (w - gap) * 0.5;
    let oh = 92.0;
    let orient_cards = [
        Rect::new(x, ori_y, ow, oh),
        Rect::new(x + ow + gap, ori_y, ow, oh),
    ];

    // Zero-origin section (4 equal cards)
    let zero_y = ori_y + oh + 44.0;
    let z_gap = 10.0;
    let zw = (w - z_gap * 3.0) / 4.0;
    let zh = 58.0;
    let zero_cards = [
        Rect::new(x, zero_y, zw, zh),
        Rect::new(x + zw + z_gap, zero_y, zw, zh),
        Rect::new(x + (zw + z_gap) * 2.0, zero_y, zw, zh),
        Rect::new(x + (zw + z_gap) * 3.0, zero_y, zw, zh),
    ];

    // Custom zero-offset fine-tune stepper bar right below zero_cards
    let step_y = zero_y + zh + 12.0;
    let step_w = 54.0;
    let step_gap = 8.0;
    let step_start_x = x + w - (step_w * 6.0 + step_gap * 5.0);
    let mut custom_steps = [Rect::ZERO; 6];
    for (i, slot) in custom_steps.iter_mut().enumerate() {
        *slot = Rect::new(
            step_start_x + i as f32 * (step_w + step_gap),
            step_y + 4.0,
            step_w,
            26.0,
        );
    }

    // Length presets & opacity row
    let len_y = step_y + 72.0;
    let op_w = 136.0;
    let len_total_w = w - op_w - 14.0;
    let l_gap = 10.0;
    let lw = (len_total_w - l_gap * 3.0) / 4.0;
    let lh = 38.0;
    let len_pills = [
        Rect::new(x, len_y, lw, lh),
        Rect::new(x + lw + l_gap, len_y, lw, lh),
        Rect::new(x + (lw + l_gap) * 2.0, len_y, lw, lh),
        Rect::new(x + (lw + l_gap) * 3.0, len_y, lw, lh),
    ];
    let btn_opacity = Rect::new(x + w - op_w, len_y, op_w, lh);

    RulerTabRects {
        btn_toggle,
        btn_reset_pos,
        orient_cards,
        zero_cards,
        custom_steps,
        len_pills,
        btn_opacity,
    }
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

        // Miniature ruler illustration badge on the left
        let icon_box = Rect::new(rc.x + 14.0, rc.y + 18.0, 56.0, 56.0);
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
            Rect::new(icon_box.right() + 14.0, rc.y + 22.0, rc.width - 96.0, 22.0),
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
            Rect::new(icon_box.right() + 14.0, rc.y + 46.0, rc.width - 96.0, 20.0),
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
    let cur_zero_px = cfg.zero_origin.resolved_px(cfg.length_px as i32);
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

    // Fine-tune custom zero offset strip (aligned on exact horizontal centerline!)
    let step_strip = Rect::new(x, rr.custom_steps[0].y - 4.0, w, 34.0);
    canvas.fill_rounded_rect(step_strip, CornerRadius::uniform(8.0), row_bg);
    canvas.stroke_rounded_rect(step_strip, CornerRadius::uniform(8.0), border.with_alpha(0.6), 1.0);
    canvas.draw_text(
        &format!("当前零刻度偏移: {cur_zero_px} px / {} px", cfg.length_px),
        Rect::new(step_strip.x + 12.0, step_strip.y, 260.0, step_strip.height),
        &TextStyle {
            font_family: "Consolas".into(),
            font_size: 11.2,
            weight: FontWeight::Regular,
            color: text_primary,
            ..Default::default()
        },
    );
    let step_labels = ["-50", "-10", "-1", "+1", "+10", "+50"];
    for (idx, lbl) in step_labels.iter().enumerate() {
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
                font_size: 10.8,
                weight: FontWeight::Regular,
                color: text_primary,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    // 4. Length presets & opacity
    canvas.draw_text(
        &format!("标尺长度 (1:1 物理像素 · 当前 {} px)", cfg.length_px),
        Rect::new(x, rr.len_pills[0].y - 24.0, 320.0, 18.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.8,
            weight: FontWeight::Regular,
            color: text_muted,
            ..Default::default()
        },
    );
    let len_presets: [(u32, &str); 4] = [
        (480, "480 px"),
        (720, "720 px"),
        (1080, "1080 px"),
        (0, "适配满屏"),
    ];
    for (idx, (val, lbl)) in len_presets.iter().enumerate() {
        let rc = rr.len_pills[idx];
        let active = *val != 0 && cfg.length_px == *val;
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

    // 5. Interaction & Zero-Idle-Memory Guide Footer
    let foot = Rect::new(
        x,
        rr.len_pills[0].bottom() + 24.0,
        w,
        (area.bottom() - rr.len_pills[0].bottom() - 44.0).max(66.0),
    );
    canvas.fill_rounded_rect(foot, CornerRadius::uniform(10.0), row_bg);
    canvas.stroke_rounded_rect(foot, CornerRadius::uniform(10.0), border.with_alpha(0.55), 1.0);
    canvas.draw_text(
        "交互说明：  拖拽标尺任意处移动  ·  拖拽两端缩放长度  ·  滚轮调长度 / Ctrl+滚轮调透明度  ·  方向键 1px 精调\n双击刻度线可将此处设为 0 刻度  ·  右键更多快捷菜单  ·  默认关闭不占内存，关闭时立即销毁窗口并回收显存",
        Rect::new(foot.x + 14.0, foot.y + 14.0, foot.width - 28.0, foot.height - 20.0),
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
        let (w1, h1) = ruler_physical_dims(&cfg, 1.0);
        assert_eq!(w1, 720);
        assert_eq!(h1, 84);

        let (w15, h15) = ruler_physical_dims(&cfg, 1.5);
        assert_eq!(w15, 720);
        assert_eq!(h15, 126);

        cfg.orientation = RulerOrientation::Vertical;
        let (vw, vh) = ruler_physical_dims(&cfg, 1.25);
        assert_eq!(vh, 720);
        assert_eq!(vw, 110);
    }

    #[test]
    fn format_distance_never_outputs_negative_sign() {
        assert_eq!(format_px_distance(0), "0 px");
        assert_eq!(format_px_distance(128), "128 px");
        assert_eq!(format_px_distance(-42), "42 px");
    }

    #[test]
    fn anchored_resize_keeps_zero_tick_fixed_on_screen() {
        // Start=0 at x=200: growing 720 -> 900 keeps left=200 fixed (only max tick grows)
        let (s1, l1) = anchored_resize_span(200, 720, 900, RulerZeroOrigin::Start, 0, 1920);
        assert_eq!((s1, l1), (200, 900));

        // End=0 at x=920 (200+720): growing 720 -> 900 shifts start to 20 so right=920 stays fixed!
        let (s2, l2) = anchored_resize_span(200, 720, 900, RulerZeroOrigin::End, 0, 1920);
        assert_eq!((s2, l2), (20, 900));
        assert_eq!(s2 + l2, 920);

        // Center=0 at x=560 (200+360): growing 720 -> 900 shifts start to 110 so center=560 stays fixed!
        let (s3, l3) = anchored_resize_span(200, 720, 900, RulerZeroOrigin::Center, 0, 1920);
        assert_eq!((s3, l3), (110, 900));
        assert_eq!(s3 + l3 / 2, 560);
    }
}
