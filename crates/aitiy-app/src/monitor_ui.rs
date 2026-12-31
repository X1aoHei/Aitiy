use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use aitiy_config::MonitorConfig;
use aitiy_platform_win32::{
    format_gb_pair, format_net_speed, show_monitor_context_menu, HardwareSnapshot, HookSharedFlags,
    MonitorMenuCommand,
};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongW, GetWindowRect, SetWindowLongW, SetWindowPos, GWL_EXSTYLE, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};
use zui_backend_win32::{D2DCanvas, Win32Window, WindowDelegate};
use zui_core::{
    Color, CornerRadius, CursorIcon, Event, EventCtx, EventResponse, MouseButton, MouseEventKind,
    Point, Rect, Size, WindowCommand,
};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextStyle, WindowConfig};

pub const MONITOR_HISTORY_CAP: usize = 60;
const WM_EXITSIZEMOVE: u32 = 0x0232;
const COMPACT_H: u32 = 40;
const CARD_W: u32 = 300;

/// Computes the exact logical `(width, height)` in DIPs for the floating monitor window
/// based on layout mode and the user's selected visible metrics.
pub fn monitor_logical_size(cfg: &MonitorConfig) -> (u32, u32) {
    if cfg.compact_mode {
        let mut w = 15.0_f32;
        let mut groups = 0usize;
        let mut add_group = |seg_w: f32| {
            if groups > 0 {
                w += 9.0;
            }
            w += seg_w;
            groups += 1;
        };
        if cfg.show_cpu_usage {
            add_group(78.0);
        }
        if cfg.show_ram {
            add_group(113.0);
        }
        if cfg.show_vram {
            add_group(113.0);
        }
        if cfg.show_net {
            add_group(172.0);
        }
        let temp_cnt = usize::from(cfg.show_cpu_temp) + usize::from(cfg.show_gpu_temp);
        if temp_cnt > 0 {
            let temp_w = if temp_cnt == 2 { 146.0 } else { 70.0 };
            add_group(temp_w);
        }
        // Reserve space on the right for hover quick buttons (mode + close)
        let total_w = (w + 56.0).ceil().clamp(180.0, 760.0) as u32;
        (total_w, COMPACT_H)
    } else {
        let mut h = 38.0_f32; // header
        if cfg.show_cpu_usage {
            h += 36.0;
        }
        if cfg.show_ram {
            h += 36.0;
        }
        if cfg.show_vram {
            h += 36.0;
        }
        if cfg.show_net {
            h += 58.0;
        }
        if cfg.show_cpu_temp || cfg.show_gpu_temp {
            h += 54.0;
        }
        h += 24.0; // bottom hint
        (CARD_W, h.ceil().clamp(120.0, 320.0) as u32)
    }
}

pub enum MonitorHostAction {
    ConfigChanged(MonitorConfig),
    OpenMonitorTab,
}

/// Shared live hardware telemetry & rolling 60-second history buffers for both the
/// floating desktop widget and the Control Center dashboard.
pub struct MonitorSharedState {
    pub config: MonitorConfig,
    pub dark_mode: bool,
    pub latest: HardwareSnapshot,
    pub history_cpu_usage: VecDeque<f32>,
    pub history_ram: VecDeque<f32>,
    pub history_vram: VecDeque<f32>,
    pub history_down_kbs: VecDeque<f32>,
    pub history_up_kbs: VecDeque<f32>,
    pub history_cpu_temp: VecDeque<f32>,
    pub history_gpu_temp: VecDeque<f32>,
}

impl MonitorSharedState {
    pub fn new(config: MonitorConfig, dark_mode: bool) -> Self {
        Self {
            config,
            dark_mode,
            latest: HardwareSnapshot::default(),
            history_cpu_usage: VecDeque::with_capacity(MONITOR_HISTORY_CAP),
            history_ram: VecDeque::with_capacity(MONITOR_HISTORY_CAP),
            history_vram: VecDeque::with_capacity(MONITOR_HISTORY_CAP),
            history_down_kbs: VecDeque::with_capacity(MONITOR_HISTORY_CAP),
            history_up_kbs: VecDeque::with_capacity(MONITOR_HISTORY_CAP),
            history_cpu_temp: VecDeque::with_capacity(MONITOR_HISTORY_CAP),
            history_gpu_temp: VecDeque::with_capacity(MONITOR_HISTORY_CAP),
        }
    }

    pub fn push_snapshot(&mut self, snap: HardwareSnapshot) {
        push_ring(&mut self.history_cpu_usage, snap.cpu_usage_pct);
        push_ring(&mut self.history_ram, snap.ram_usage_pct);
        push_ring(&mut self.history_vram, snap.vram_usage_pct);
        push_ring(&mut self.history_down_kbs, (snap.net_down_bps / 1024.0) as f32);
        push_ring(&mut self.history_up_kbs, (snap.net_up_bps / 1024.0) as f32);
        push_ring(&mut self.history_cpu_temp, snap.cpu_temp_c.unwrap_or(0.0));
        push_ring(&mut self.history_gpu_temp, snap.gpu_temp_c.unwrap_or(0.0));
        self.latest = snap;
    }
}

fn push_ring(buf: &mut VecDeque<f32>, v: f32) {
    if buf.len() >= MONITOR_HISTORY_CAP {
        buf.pop_front();
    }
    buf.push_back(v);
}

pub fn load_color(pct: f32) -> Color {
    if pct >= 88.0 {
        Color::from_hex(0xEF4444)
    } else if pct >= 72.0 {
        Color::from_hex(0xF59E0B)
    } else {
        Color::from_hex(0x38BDF8)
    }
}

pub fn temp_color(temp_c: Option<f32>) -> Color {
    match temp_c {
        Some(t) if t >= 85.0 => Color::from_hex(0xEF4444),
        Some(t) if t >= 70.0 => Color::from_hex(0xF59E0B),
        Some(_) => Color::from_hex(0x10B981),
        None => Color::from_hex(0x94A3B8),
    }
}

pub fn format_temp_short(temp_c: Option<f32>) -> String {
    match temp_c {
        Some(t) => format!("{t:.0}°C"),
        None => "--°C".into(),
    }
}

/// Applies live window properties (visibility, size, click-through, capture exclusion)
/// onto the persistent floating monitor window without recreating it.
/// When the layout size changes (compact <-> card), preserves the nearest screen edge
/// and clamps the window cleanly inside its monitor's work area, returning the new
/// `(x, y)` coordinates if moved so callers can persist them.
pub fn sync_monitor_window(win: &Win32Window, cfg: &MonitorConfig) -> Option<(i32, i32)> {
    let hwnd = win.hwnd();
    win.set_exclude_from_capture(cfg.exclude_from_capture);
    let mut moved_pos = None;

    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let want_pass = cfg.click_through;
        let pass_bits = (WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as i32;
        let has_pass = (ex & pass_bits) == pass_bits;
        let has_any = (ex & pass_bits) != 0;
        if (want_pass && !has_pass) || (!want_pass && has_any) {
            let next_ex = if want_pass {
                ex | pass_bits
            } else {
                ex & !pass_bits
            };
            let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, next_ex);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }

        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
        let (lw, lh) = monitor_logical_size(cfg);
        let pw = (lw as f32 * scale).round() as i32;
        let ph = (lh as f32 * scale).round() as i32;

        let mut cur = RECT::default();
        if GetWindowRect(hwnd, &mut cur).is_ok()
            && (cur.right - cur.left != pw || cur.bottom - cur.top != ph)
        {
            let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let wa = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                mi.rcWork
            } else {
                RECT {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1040,
                }
            };
            let max_x = (wa.right - pw).max(wa.left);
            let max_y = (wa.bottom - ph).max(wa.top);
            let anchor_right = (wa.right - cur.right).abs() < (cur.left - wa.left).abs();
            let anchor_bottom = (wa.bottom - cur.bottom).abs() < (cur.top - wa.top).abs();
            let target_x = if anchor_right { cur.right - pw } else { cur.left };
            let target_y = if anchor_bottom { cur.bottom - ph } else { cur.top };
            let new_x = target_x.clamp(wa.left, max_x);
            let new_y = target_y.clamp(wa.top, max_y);
            let _ = SetWindowPos(
                hwnd,
                None,
                new_x,
                new_y,
                pw,
                ph,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            moved_pos = Some((new_x, new_y));
        } else {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                pw,
                ph,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    if cfg.enabled {
        win.show();
        win.invalidate();
    } else {
        win.hide();
    }
    moved_pos
}

pub fn reset_monitor_position(win: &Win32Window, cfg: &mut MonitorConfig, work_area: Rect) {
    let hwnd = win.hwnd();
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
        let (lw, lh) = monitor_logical_size(cfg);
        let pw = (lw as f32 * scale).round() as i32;
        let ph = (lh as f32 * scale).round() as i32;
        let x = (work_area.right() - pw as f32 - 16.0).max(work_area.x + 12.0) as i32;
        let y = (work_area.bottom() - ph as f32 - 16.0).max(work_area.y + 12.0) as i32;
        cfg.pos_x = Some(x);
        cfg.pos_y = Some(y);
        let _ = SetWindowPos(hwnd, None, x, y, pw, ph, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

pub struct MonitorWindowDelegate {
    state: Rc<RefCell<MonitorSharedState>>,
    work_area: Rect,
    hwnd_raw: Rc<RefCell<isize>>,
    hook_flags: Arc<HookSharedFlags>,
    cursor_pos: Option<Point>,
    last_click_at: Option<Instant>,
    on_action: Box<dyn FnMut(MonitorHostAction)>,
}

impl MonitorWindowDelegate {
    pub fn spawn(
        state: Rc<RefCell<MonitorSharedState>>,
        work_area: Rect,
        hook_flags: Arc<HookSharedFlags>,
        on_action: Box<dyn FnMut(MonitorHostAction)>,
    ) -> Result<Rc<Win32Window>, zui_render::SurfaceError> {
        let cfg = state.borrow().config.clone();
        let (w, h) = monitor_logical_size(&cfg);
        let sys_dpi = unsafe { GetDpiForSystem() };
        let dpi_scale = if sys_dpi == 0 {
            1.0
        } else {
            (sys_dpi as f32 / 96.0).clamp(1.0, 3.0)
        };
        let phys_w = (w as f32 * dpi_scale).round();
        let phys_h = (h as f32 * dpi_scale).round();
        let min_x = work_area.x.round() as i32;
        let min_y = work_area.y.round() as i32;
        let max_x = ((work_area.right() - phys_w).round() as i32).max(min_x);
        let max_y = ((work_area.bottom() - phys_h).round() as i32).max(min_y);
        let default_x = ((work_area.right() - phys_w - 20.0).round() as i32).clamp(min_x, max_x);
        let default_y = ((work_area.bottom() - phys_h - 18.0).round() as i32).clamp(min_y, max_y);
        let x = cfg.pos_x.unwrap_or(default_x).clamp(min_x, max_x);
        let y = cfg.pos_y.unwrap_or(default_y).clamp(min_y, max_y);

        let hwnd_raw = Rc::new(RefCell::new(0isize));
        let delegate = Self {
            state: Rc::clone(&state),
            work_area,
            hwnd_raw: Rc::clone(&hwnd_raw),
            hook_flags,
            cursor_pos: None,
            last_click_at: None,
            on_action,
        };
        let win = Win32Window::create(
            WindowConfig {
                title: "Aitiy 硬件实时监控".into(),
                class_name: "AitiyRS.SysMon".into(),
                x: Some(x),
                y: Some(y),
                width: w,
                height: h,
                borderless: true,
                transparent: true,
                topmost: true,
                click_through: cfg.click_through,
                no_activate: true,
                tool_window: true,
                initially_visible: cfg.enabled,
                physical_bounds: false,
            },
            Box::new(delegate),
            false,
        )?;
        *hwnd_raw.borrow_mut() = win.hwnd().0 as isize;
        win.set_exclude_from_capture(cfg.exclude_from_capture);
        Ok(Rc::new(win))
    }

    fn compact_buttons(&self, size: Size) -> (Rect, Rect) {
        let btn_close = Rect::new(size.width - 24.0, (size.height - 18.0) * 0.5, 18.0, 18.0);
        let btn_mode = Rect::new(btn_close.x - 22.0, (size.height - 18.0) * 0.5, 18.0, 18.0);
        (btn_mode, btn_close)
    }

    fn card_buttons(&self, size: Size) -> (Rect, Rect) {
        let btn_close = Rect::new(size.width - 28.0, 9.0, 20.0, 20.0);
        let btn_mode = Rect::new(btn_close.x - 24.0, 9.0, 20.0, 20.0);
        (btn_mode, btn_close)
    }

    fn save_current_pos(&mut self) {
        let raw = *self.hwnd_raw.borrow();
        if raw == 0 {
            return;
        }
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        let mut rc = RECT::default();
        unsafe {
            if GetWindowRect(hwnd, &mut rc).is_ok() {
                let w = rc.right - rc.left;
                let h = rc.bottom - rc.top;
                let wa_l = self.work_area.x as i32;
                let wa_t = self.work_area.y as i32;
                let wa_r = self.work_area.right() as i32;
                let wa_b = self.work_area.bottom() as i32;
                let margin = 12;
                let snap = 18;

                let mut nx = rc.left;
                let mut ny = rc.top;
                if (nx - wa_l).abs() <= snap {
                    nx = wa_l + margin;
                } else if (wa_r - (nx + w)).abs() <= snap {
                    nx = wa_r - w - margin;
                }
                if (ny - wa_t).abs() <= snap {
                    ny = wa_t + margin;
                } else if (wa_b - (ny + h)).abs() <= snap {
                    ny = wa_b - h - margin;
                }
                if nx != rc.left || ny != rc.top {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        nx,
                        ny,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }

                let mut st = self.state.borrow_mut();
                if st.config.pos_x != Some(nx) || st.config.pos_y != Some(ny) {
                    st.config.pos_x = Some(nx);
                    st.config.pos_y = Some(ny);
                    let cfg = st.config.clone();
                    drop(st);
                    (self.on_action)(MonitorHostAction::ConfigChanged(cfg));
                }
            }
        }
    }

    fn paint_compact(&self, canvas: &mut D2DCanvas<'_>, size: Size, st: &MonitorSharedState) {
        let alpha = st.config.opacity.clamp(0.55, 0.98);
        let (bg, border, text_pri, text_mut, sep, track) = if st.dark_mode {
            (
                Color::from_hex(0x0B1220).with_alpha(alpha),
                Color::from_hex(0x38BDF8).with_alpha(0.36),
                Color::from_hex(0xF8FAFC),
                Color::from_hex(0x94A3B8),
                Color::from_hex(0x334155).with_alpha(0.72),
                Color::from_hex(0x1E293B),
            )
        } else {
            (
                Color::from_hex(0xFFFFFF).with_alpha(alpha),
                Color::from_hex(0xCBD5E1),
                Color::from_hex(0x0F172A),
                Color::from_hex(0x64748B),
                Color::from_hex(0xE2E8F0),
                Color::from_hex(0xE2E8F0),
            )
        };

        let box_r = Rect::new(1.0, 1.0, size.width - 2.0, size.height - 2.0);
        let radius = box_r.height * 0.5;
        canvas.fill_rounded_rect(box_r, CornerRadius::uniform(radius), bg);
        canvas.stroke_rounded_rect(box_r, CornerRadius::uniform(radius), border, 1.1);
        // Subtle top glass specular highlight
        canvas.draw_line(
            Point::new(radius, 2.0),
            Point::new(size.width - radius, 2.0),
            Color::WHITE.with_alpha(if st.dark_mode { 0.14 } else { 0.55 }),
            1.0,
        );

        let snap = &st.latest;
        let hovered = self.cursor_pos.is_some();
        let mut x = 15.0;
        let cy = size.height * 0.5;

        let lbl_st = TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 10.4,
            color: text_mut,
            ..Default::default()
        };
        let val_st = |col: Color| TextStyle {
            font_family: "Consolas".into(),
            font_size: 11.4,
            weight: FontWeight::Bold,
            color: col,
            ..Default::default()
        };

        let cfg = &st.config;
        let mut drawn_any = false;
        let draw_sep = |canvas: &mut D2DCanvas<'_>, x: &mut f32, drawn: &mut bool| {
            if *drawn {
                canvas.draw_line(
                    Point::new(*x, 10.0),
                    Point::new(*x, size.height - 10.0),
                    sep,
                    1.0,
                );
                *x += 9.0;
            }
            *drawn = true;
        };

        // 0. CPU Utilization % + sleek micro fill bar
        if cfg.show_cpu_usage {
            draw_sep(canvas, &mut x, &mut drawn_any);
            let cpu_load_col = load_color(snap.cpu_usage_pct);
            canvas.fill_circle(Point::new(x + 3.0, cy), 3.2, cpu_load_col);
            canvas.draw_text("CPU", Rect::new(x + 10.0, 0.0, 26.0, size.height), &lbl_st);
            canvas.draw_text(
                &format!("{:.0}%", snap.cpu_usage_pct),
                Rect::new(x + 36.0, 4.0, 40.0, 22.0),
                &val_st(text_pri),
            );
            let cpu_bar = Rect::new(x + 36.0, size.height - 9.0, 36.0, 3.0);
            canvas.fill_rounded_rect(cpu_bar, CornerRadius::uniform(1.5), track);
            let cpu_fw = (cpu_bar.width * (snap.cpu_usage_pct / 100.0).clamp(0.0, 1.0)).max(3.0);
            canvas.fill_rounded_rect(
                Rect::new(cpu_bar.x, cpu_bar.y, cpu_fw, cpu_bar.height),
                CornerRadius::uniform(1.5),
                cpu_load_col,
            );
            x += 78.0;
        }

        // 1. RAM (Used / Total GB + sleek micro fill bar)
        if cfg.show_ram {
            draw_sep(canvas, &mut x, &mut drawn_any);
            let ram_col = load_color(snap.ram_usage_pct);
            canvas.fill_circle(Point::new(x + 3.0, cy), 3.2, ram_col);
            canvas.draw_text("内存", Rect::new(x + 10.0, 0.0, 26.0, size.height), &lbl_st);
            let ram_txt = if snap.ram_total_bytes > 0 {
                format_gb_pair(snap.ram_used_bytes, snap.ram_total_bytes)
            } else {
                "--".into()
            };
            canvas.draw_text(
                &ram_txt,
                Rect::new(x + 36.0, 4.0, 76.0, 22.0),
                &val_st(text_pri),
            );
            let ram_bar = Rect::new(x + 36.0, size.height - 9.0, 68.0, 3.0);
            canvas.fill_rounded_rect(ram_bar, CornerRadius::uniform(1.5), track);
            let ram_fw = (ram_bar.width * (snap.ram_usage_pct / 100.0).clamp(0.0, 1.0)).max(3.0);
            canvas.fill_rounded_rect(
                Rect::new(ram_bar.x, ram_bar.y, ram_fw, ram_bar.height),
                CornerRadius::uniform(1.5),
                ram_col,
            );
            x += 113.0;
        }

        // 2. VRAM (Used / Total GB + sleek micro fill bar)
        if cfg.show_vram {
            draw_sep(canvas, &mut x, &mut drawn_any);
            let vram_col = if snap.vram_usage_pct >= 85.0 {
                Color::from_hex(0xEF4444)
            } else if snap.vram_usage_pct >= 70.0 {
                Color::from_hex(0xF59E0B)
            } else {
                Color::from_hex(0xA855F7)
            };
            canvas.fill_circle(Point::new(x + 3.0, cy), 3.2, vram_col);
            canvas.draw_text("显存", Rect::new(x + 10.0, 0.0, 26.0, size.height), &lbl_st);
            let vram_txt = if snap.vram_total_bytes > 0 {
                format_gb_pair(snap.vram_used_bytes, snap.vram_total_bytes)
            } else {
                "--".into()
            };
            canvas.draw_text(
                &vram_txt,
                Rect::new(x + 36.0, 4.0, 76.0, 22.0),
                &val_st(text_pri),
            );
            let vram_bar = Rect::new(x + 36.0, size.height - 9.0, 68.0, 3.0);
            canvas.fill_rounded_rect(vram_bar, CornerRadius::uniform(1.5), track);
            if snap.vram_total_bytes > 0 {
                let vram_fw =
                    (vram_bar.width * (snap.vram_usage_pct / 100.0).clamp(0.0, 1.0)).max(3.0);
                canvas.fill_rounded_rect(
                    Rect::new(vram_bar.x, vram_bar.y, vram_fw, vram_bar.height),
                    CornerRadius::uniform(1.5),
                    vram_col,
                );
            }
            x += 113.0;
        }

        // 3. Network Down & Up
        if cfg.show_net {
            draw_sep(canvas, &mut x, &mut drawn_any);
            let down_txt = format!("↓{}", format_net_speed(snap.net_down_bps));
            let up_txt = format!("↑{}", format_net_speed(snap.net_up_bps));
            canvas.draw_text(
                &down_txt,
                Rect::new(x, 0.0, 86.0, size.height),
                &val_st(Color::from_hex(0x10B981)),
            );
            x += 86.0;
            canvas.draw_text(
                &up_txt,
                Rect::new(x, 0.0, 86.0, size.height),
                &val_st(Color::from_hex(0x38BDF8)),
            );
            x += 86.0;
        }

        // 4. CPU / GPU Temp tinted badges
        if cfg.show_cpu_temp || cfg.show_gpu_temp {
            draw_sep(canvas, &mut x, &mut drawn_any);
            if cfg.show_cpu_temp {
                let cpu_col = temp_color(snap.cpu_temp_c);
                let cpu_chip = Rect::new(x, 7.0, 70.0, size.height - 14.0);
                canvas.fill_rounded_rect(
                    cpu_chip,
                    CornerRadius::uniform(7.0),
                    cpu_col.with_alpha(if st.dark_mode { 0.14 } else { 0.11 }),
                );
                canvas.draw_text(
                    "CPU",
                    Rect::new(cpu_chip.x + 6.0, cpu_chip.y, 24.0, cpu_chip.height),
                    &lbl_st,
                );
                canvas.draw_text(
                    &format_temp_short(snap.cpu_temp_c),
                    Rect::new(cpu_chip.x + 30.0, cpu_chip.y, 38.0, cpu_chip.height),
                    &val_st(cpu_col),
                );
                x += 76.0;
            }
            if cfg.show_gpu_temp {
                let gpu_col = temp_color(snap.gpu_temp_c);
                let gpu_chip = Rect::new(x, 7.0, 70.0, size.height - 14.0);
                canvas.fill_rounded_rect(
                    gpu_chip,
                    CornerRadius::uniform(7.0),
                    gpu_col.with_alpha(if st.dark_mode { 0.14 } else { 0.11 }),
                );
                canvas.draw_text(
                    "GPU",
                    Rect::new(gpu_chip.x + 6.0, gpu_chip.y, 24.0, gpu_chip.height),
                    &lbl_st,
                );
                canvas.draw_text(
                    &format_temp_short(snap.gpu_temp_c),
                    Rect::new(gpu_chip.x + 30.0, gpu_chip.y, 38.0, gpu_chip.height),
                    &val_st(gpu_col),
                );
            }
        }

        // Hover quick buttons (switch to Dashboard Card / Hide)
        if hovered {
            let (btn_mode, btn_close) = self.compact_buttons(size);
            let m_hov = self.cursor_pos.is_some_and(|p| btn_mode.contains(p));
            let c_hov = self.cursor_pos.is_some_and(|p| btn_close.contains(p));
            canvas.fill_rounded_rect(
                btn_mode,
                CornerRadius::uniform(5.0),
                if m_hov {
                    Color::from_hex(0x0284C7)
                } else {
                    sep.with_alpha(0.55)
                },
            );
            canvas.draw_text(
                "⊞",
                btn_mode,
                &TextStyle {
                    font_family: "Segoe UI Symbol".into(),
                    font_size: 10.5,
                    color: if m_hov { Color::WHITE } else { text_pri },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
            canvas.fill_rounded_rect(
                btn_close,
                CornerRadius::uniform(5.0),
                if c_hov {
                    Color::from_hex(0xEF4444)
                } else {
                    sep.with_alpha(0.55)
                },
            );
            canvas.draw_text(
                "×",
                btn_close,
                &TextStyle {
                    font_family: "Segoe UI".into(),
                    font_size: 12.0,
                    weight: FontWeight::Bold,
                    color: if c_hov { Color::WHITE } else { text_pri },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        }
    }

    fn paint_card(&self, canvas: &mut D2DCanvas<'_>, size: Size, st: &MonitorSharedState) {
        let alpha = st.config.opacity.clamp(0.55, 0.98);
        let (bg, sub_bg, border, text_pri, text_mut, track) = if st.dark_mode {
            (
                Color::from_hex(0x0B1220).with_alpha(alpha),
                Color::from_hex(0x1E293B).with_alpha(0.72),
                Color::from_hex(0x38BDF8).with_alpha(0.32),
                Color::from_hex(0xF8FAFC),
                Color::from_hex(0x94A3B8),
                Color::from_hex(0x1E293B),
            )
        } else {
            (
                Color::from_hex(0xFFFFFF).with_alpha(alpha),
                Color::from_hex(0xF1F5F9),
                Color::from_hex(0xCBD5E1),
                Color::from_hex(0x0F172A),
                Color::from_hex(0x64748B),
                Color::from_hex(0xE2E8F0),
            )
        };

        let box_r = Rect::new(1.0, 1.0, size.width - 2.0, size.height - 2.0);
        canvas.fill_rounded_rect(box_r, CornerRadius::uniform(13.0), bg);
        canvas.stroke_rounded_rect(box_r, CornerRadius::uniform(13.0), border, 1.1);

        let snap = &st.latest;

        // Header
        canvas.fill_circle(Point::new(16.0, 19.0), 3.6, Color::from_hex(0x10B981));
        canvas.draw_text(
            "硬件监控",
            Rect::new(25.0, 9.0, 72.0, 20.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 12.2,
                weight: FontWeight::Bold,
                color: text_pri,
                ..Default::default()
            },
        );
        if !snap.gpu_name.is_empty() {
            canvas.draw_text(
                &snap.gpu_name,
                Rect::new(86.0, 10.0, size.width - 144.0, 18.0),
                &TextStyle {
                    font_family: "Segoe UI".into(),
                    font_size: 10.2,
                    color: text_mut,
                    ..Default::default()
                },
            );
        }

        let (btn_mode, btn_close) = self.card_buttons(size);
        let m_hov = self.cursor_pos.is_some_and(|p| btn_mode.contains(p));
        let c_hov = self.cursor_pos.is_some_and(|p| btn_close.contains(p));
        canvas.fill_rounded_rect(
            btn_mode,
            CornerRadius::uniform(5.0),
            if m_hov { Color::from_hex(0x0284C7) } else { sub_bg },
        );
        canvas.draw_text(
            "▭",
            btn_mode,
            &TextStyle {
                font_family: "Segoe UI Symbol".into(),
                font_size: 10.5,
                color: if m_hov { Color::WHITE } else { text_mut },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        canvas.fill_rounded_rect(
            btn_close,
            CornerRadius::uniform(5.0),
            if c_hov { Color::from_hex(0xEF4444) } else { sub_bg },
        );
        canvas.draw_text(
            "×",
            btn_close,
            &TextStyle {
                font_family: "Segoe UI".into(),
                font_size: 12.0,
                weight: FontWeight::Bold,
                color: if c_hov { Color::WHITE } else { text_mut },
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        let pad = 14.0;
        let inner_w = size.width - pad * 2.0;
        let cfg = &st.config;
        let mut cur_y = 38.0;

        // 0. CPU Utilization progress row
        if cfg.show_cpu_usage {
            let cpu_load_col = load_color(snap.cpu_usage_pct);
            draw_metric_bar(
                canvas,
                Rect::new(pad, cur_y, inner_w, 30.0),
                "CPU 利用率",
                &format!("{:.1}%", snap.cpu_usage_pct),
                snap.cpu_usage_pct / 100.0,
                cpu_load_col,
                track,
                text_pri,
                text_mut,
            );
            cur_y += 36.0;
        }

        // 1. RAM usage progress row
        if cfg.show_ram {
            let ram_col = load_color(snap.ram_usage_pct);
            draw_metric_bar(
                canvas,
                Rect::new(pad, cur_y, inner_w, 30.0),
                "内存占用",
                &format!(
                    "{}  ({:.0}%)",
                    format_gb_pair(snap.ram_used_bytes, snap.ram_total_bytes),
                    snap.ram_usage_pct
                ),
                snap.ram_usage_pct / 100.0,
                ram_col,
                track,
                text_pri,
                text_mut,
            );
            cur_y += 36.0;
        }

        // 2. VRAM usage progress row
        if cfg.show_vram {
            let vram_col = if snap.vram_usage_pct >= 85.0 {
                Color::from_hex(0xEF4444)
            } else if snap.vram_usage_pct >= 70.0 {
                Color::from_hex(0xF59E0B)
            } else {
                Color::from_hex(0xA855F7)
            };
            let vram_right = if snap.vram_total_bytes > 0 {
                format!(
                    "{}  ({:.0}%)",
                    format_gb_pair(snap.vram_used_bytes, snap.vram_total_bytes),
                    snap.vram_usage_pct
                )
            } else {
                "未检测到独立显存".into()
            };
            draw_metric_bar(
                canvas,
                Rect::new(pad, cur_y, inner_w, 30.0),
                "显存占用",
                &vram_right,
                snap.vram_usage_pct / 100.0,
                vram_col,
                track,
                text_pri,
                text_mut,
            );
            cur_y += 36.0;
        }

        // 3. Network Upload & Download card with live sparkline
        if cfg.show_net {
            let net_r = Rect::new(pad, cur_y, inner_w, 50.0);
            canvas.fill_rounded_rect(net_r, CornerRadius::uniform(9.0), sub_bg);
            canvas.draw_text(
                &format!("↓ 下载  {}", format_net_speed(snap.net_down_bps)),
                Rect::new(net_r.x + 10.0, net_r.y + 5.0, net_r.width * 0.52, 18.0),
                &TextStyle {
                    font_family: "Consolas".into(),
                    font_size: 11.2,
                    weight: FontWeight::Bold,
                    color: Color::from_hex(0x10B981),
                    ..Default::default()
                },
            );
            canvas.draw_text(
                &format!("↑ 上传  {}", format_net_speed(snap.net_up_bps)),
                Rect::new(
                    net_r.x + net_r.width * 0.50,
                    net_r.y + 5.0,
                    net_r.width * 0.48 - 6.0,
                    18.0,
                ),
                &TextStyle {
                    font_family: "Consolas".into(),
                    font_size: 11.2,
                    weight: FontWeight::Bold,
                    color: Color::from_hex(0x38BDF8),
                    align: TextAlign::Trailing,
                    ..Default::default()
                },
            );
            let spark_r = Rect::new(net_r.x + 8.0, net_r.y + 26.0, net_r.width - 16.0, 19.0);
            let max_net = st
                .history_down_kbs
                .iter()
                .chain(st.history_up_kbs.iter())
                .copied()
                .fold(64.0_f32, f32::max);
            paint_sparkline(canvas, spark_r, &st.history_down_kbs, max_net, Color::from_hex(0x10B981));
            paint_sparkline(canvas, spark_r, &st.history_up_kbs, max_net, Color::from_hex(0x38BDF8));
            cur_y += 58.0;
        }

        // 4. Thermal Cards (CPU Temp / GPU Temp; single enabled tile spans full width)
        if cfg.show_cpu_temp || cfg.show_gpu_temp {
            let gap = 8.0;
            let both = cfg.show_cpu_temp && cfg.show_gpu_temp;
            let tile_w = if both { (inner_w - gap) * 0.5 } else { inner_w };
            let mut tx = pad;
            if cfg.show_cpu_temp {
                let cpu_sub = if !snap.cpu_temp_source.is_empty() {
                    format!("CPU 温度 ({})", snap.cpu_temp_source)
                } else {
                    "CPU 温度".into()
                };
                draw_thermal_tile(
                    canvas,
                    Rect::new(tx, cur_y, tile_w, 46.0),
                    &cpu_sub,
                    &format_temp_short(snap.cpu_temp_c),
                    temp_color(snap.cpu_temp_c),
                    sub_bg,
                    text_mut,
                );
                tx += tile_w + gap;
            }
            if cfg.show_gpu_temp {
                let gpu_sub = match snap.gpu_usage_pct {
                    Some(u) => format!("GPU · {u:.0}%"),
                    None => "GPU 温度".into(),
                };
                draw_thermal_tile(
                    canvas,
                    Rect::new(tx, cur_y, tile_w, 46.0),
                    &gpu_sub,
                    &format_temp_short(snap.gpu_temp_c),
                    temp_color(snap.gpu_temp_c),
                    sub_bg,
                    text_mut,
                );
            }
        }

        // Subtle footer interaction hint
        canvas.draw_text(
            "双击趋势图 · 滚轮调透明 · 右键菜单",
            Rect::new(pad, size.height - 20.0, inner_w, 15.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 9.6,
                color: text_mut.with_alpha(0.75),
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_metric_bar(
    canvas: &mut D2DCanvas<'_>,
    r: Rect,
    label: &str,
    value_text: &str,
    ratio: f32,
    fill_col: Color,
    track_col: Color,
    text_pri: Color,
    text_mut: Color,
) {
    canvas.draw_text(
        label,
        Rect::new(r.x, r.y, 76.0, 17.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.2,
            weight: FontWeight::Medium,
            color: text_mut,
            ..Default::default()
        },
    );
    canvas.draw_text(
        value_text,
        Rect::new(r.x + 76.0, r.y, r.width - 76.0, 17.0),
        &TextStyle {
            font_family: "Consolas".into(),
            font_size: 11.0,
            weight: FontWeight::Bold,
            color: text_pri,
            align: TextAlign::Trailing,
            ..Default::default()
        },
    );
    let bar = Rect::new(r.x, r.y + 21.0, r.width, 6.5);
    canvas.fill_rounded_rect(bar, CornerRadius::uniform(3.2), track_col);
    let fill_w = (bar.width * ratio.clamp(0.0, 1.0)).max(if ratio > 0.005 { 4.0 } else { 0.0 });
    if fill_w > 0.0 {
        canvas.fill_rounded_rect(
            Rect::new(bar.x, bar.y, fill_w, bar.height),
            CornerRadius::uniform(3.2),
            fill_col,
        );
    }
}

fn draw_thermal_tile(
    canvas: &mut D2DCanvas<'_>,
    r: Rect,
    label: &str,
    temp_str: &str,
    accent: Color,
    bg: Color,
    text_mut: Color,
) {
    canvas.fill_rounded_rect(r, CornerRadius::uniform(9.0), bg);
    canvas.stroke_rounded_rect(r, CornerRadius::uniform(9.0), accent.with_alpha(0.35), 1.0);
    canvas.draw_text(
        label,
        Rect::new(r.x + 10.0, r.y + 5.0, r.width - 20.0, 15.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 10.0,
            color: text_mut,
            ..Default::default()
        },
    );
    canvas.draw_text(
        temp_str,
        Rect::new(r.x + 10.0, r.y + 20.0, r.width - 20.0, 22.0),
        &TextStyle {
            font_family: "Consolas".into(),
            font_size: 15.5,
            weight: FontWeight::Bold,
            color: accent,
            ..Default::default()
        },
    );
}

pub fn paint_sparkline(
    canvas: &mut D2DCanvas<'_>,
    r: Rect,
    samples: &VecDeque<f32>,
    max_val: f32,
    color: Color,
) {
    if samples.len() < 2 || max_val <= 0.0 {
        return;
    }
    let n = samples.len();
    let step_x = r.width / (MONITOR_HISTORY_CAP.max(2) - 1) as f32;
    let start_slot = MONITOR_HISTORY_CAP.saturating_sub(n);
    let mut pts = Vec::with_capacity(n);
    for (i, &val) in samples.iter().enumerate() {
        let px = r.x + (start_slot + i) as f32 * step_x;
        let norm = (val / max_val).clamp(0.0, 1.0);
        let py = r.bottom() - norm * (r.height - 2.0) - 1.0;
        pts.push(Point::new(px, py));
    }
    canvas.draw_polyline(&pts, color.with_alpha(0.26), 3.8);
    canvas.draw_polyline(&pts, color, 1.7);
    if let Some(&last) = pts.last() {
        canvas.fill_circle(last, 4.0, color.with_alpha(0.32));
        canvas.fill_circle(last, 2.2, color);
    }
}

impl WindowDelegate for MonitorWindowDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, _dpi_scale: f32) {
        canvas.clear(Color::TRANSPARENT);
        let st = self.state.borrow();
        if st.config.compact_mode {
            self.paint_compact(canvas, size, &st);
        } else {
            self.paint_card(canvas, size, &st);
        }
    }

    fn on_event(&mut self, event: &Event, size: Size, ctx: &mut EventCtx) -> EventResponse {
        let compact = self.state.borrow().config.compact_mode;
        let (btn_mode, btn_close) = if compact {
            self.compact_buttons(size)
        } else {
            self.card_buttons(size)
        };

        // Mouse wheel smoothly adjusts floating widget opacity (55%..98%)
        if let Event::Wheel(w) = event {
            let delta = if w.delta_y > 0.0 { 0.05 } else { -0.05 };
            let cfg = {
                let mut st = self.state.borrow_mut();
                st.config.opacity = (st.config.opacity + delta).clamp(0.55, 0.98);
                st.config.clone()
            };
            (self.on_action)(MonitorHostAction::ConfigChanged(cfg));
            return EventResponse::HANDLED;
        }

        if let Event::Mouse(m) = event {
            match m.kind {
                MouseEventKind::Move => {
                    let prev = self.cursor_pos;
                    self.cursor_pos = Some(m.position);
                    if btn_mode.contains(m.position) || btn_close.contains(m.position) {
                        ctx.push_command(WindowCommand::SetCursor(CursorIcon::Pointer));
                    } else {
                        ctx.push_command(WindowCommand::SetCursor(CursorIcon::Move));
                    }
                    let changed = prev.is_none()
                        || prev.is_some_and(|p| {
                            btn_mode.contains(p) != btn_mode.contains(m.position)
                                || btn_close.contains(p) != btn_close.contains(m.position)
                        });
                    return EventResponse {
                        handled: true,
                        needs_repaint: changed,
                    };
                }
                MouseEventKind::Leave => {
                    if self.cursor_pos.take().is_some() {
                        self.save_current_pos();
                        return EventResponse::HANDLED;
                    }
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    if btn_mode.contains(m.position) {
                        self.save_current_pos();
                        let cfg = {
                            let mut st = self.state.borrow_mut();
                            st.config.compact_mode = !st.config.compact_mode;
                            st.config.clone()
                        };
                        (self.on_action)(MonitorHostAction::ConfigChanged(cfg));
                        return EventResponse::HANDLED;
                    }
                    if btn_close.contains(m.position) {
                        self.save_current_pos();
                        let cfg = {
                            let mut st = self.state.borrow_mut();
                            st.config.enabled = false;
                            st.config.clone()
                        };
                        (self.on_action)(MonitorHostAction::ConfigChanged(cfg));
                        return EventResponse::HANDLED;
                    }
                    let now = Instant::now();
                    if self
                        .last_click_at
                        .is_some_and(|t| now.duration_since(t).as_millis() <= 340)
                    {
                        self.last_click_at = None;
                        (self.on_action)(MonitorHostAction::OpenMonitorTab);
                        return EventResponse::HANDLED;
                    }
                    self.last_click_at = Some(now);
                    ctx.push_command(WindowCommand::BeginDrag);
                    return EventResponse::HANDLED;
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    self.save_current_pos();
                    return EventResponse::HANDLED;
                }
                MouseEventKind::Up(MouseButton::Right) => {
                    let raw = *self.hwnd_raw.borrow();
                    if raw == 0 {
                        return EventResponse::HANDLED;
                    }
                    let (cm, ct, ec) = {
                        let c = &self.state.borrow().config;
                        (c.compact_mode, c.click_through, c.exclude_from_capture)
                    };
                    let prev_busy = self.hook_flags.overlay_busy.swap(true, Ordering::AcqRel);
                    let menu_cmd = show_monitor_context_menu(
                        HWND(raw as *mut std::ffi::c_void),
                        cm,
                        ct,
                        ec,
                    );
                    self.hook_flags
                        .overlay_busy
                        .store(prev_busy, Ordering::Release);
                    self.hook_flags.arm_right_click_cooldown(200);
                    if let Some(cmd) = menu_cmd {
                        match cmd {
                            MonitorMenuCommand::ToggleLayout => {
                                self.save_current_pos();
                                let cfg = {
                                    let mut st = self.state.borrow_mut();
                                    st.config.compact_mode = !st.config.compact_mode;
                                    st.config.clone()
                                };
                                (self.on_action)(MonitorHostAction::ConfigChanged(cfg));
                            }
                            MonitorMenuCommand::ToggleClickThrough => {
                                self.save_current_pos();
                                let cfg = {
                                    let mut st = self.state.borrow_mut();
                                    st.config.click_through = !st.config.click_through;
                                    st.config.clone()
                                };
                                (self.on_action)(MonitorHostAction::ConfigChanged(cfg));
                            }
                            MonitorMenuCommand::ToggleExcludeCapture => {
                                self.save_current_pos();
                                let cfg = {
                                    let mut st = self.state.borrow_mut();
                                    st.config.exclude_from_capture = !st.config.exclude_from_capture;
                                    st.config.clone()
                                };
                                (self.on_action)(MonitorHostAction::ConfigChanged(cfg));
                            }
                            MonitorMenuCommand::OpenDashboard => {
                                (self.on_action)(MonitorHostAction::OpenMonitorTab);
                            }
                            MonitorMenuCommand::Hide => {
                                self.save_current_pos();
                                let cfg = {
                                    let mut st = self.state.borrow_mut();
                                    st.config.enabled = false;
                                    st.config.clone()
                                };
                                (self.on_action)(MonitorHostAction::ConfigChanged(cfg));
                            }
                        }
                    }
                    return EventResponse::HANDLED;
                }
                _ => {}
            }
        }

        EventResponse::IGNORED
    }

    fn on_custom_message(&mut self, _hwnd: HWND, msg: u32, _wparam: usize, _lparam: isize) -> bool {
        if msg == WM_EXITSIZEMOVE {
            self.save_current_pos();
            return true;
        }
        false
    }

    fn on_close_requested(&mut self) -> bool {
        true
    }
}
