use std::rc::Rc;

use aitiy_config::QuickFillMode;
use aitiy_platform_win32::{
    activate_window_foreground, grant_foreground_to_window, TargetAppWindow,
};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForSystem, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_ACTIVATE, WM_CLOSE};
use zui_backend_win32::{D2DCanvas, Win32Window, WindowDelegate};
use zui_core::{
    Color, CornerRadius, CursorIcon, Event, EventCtx, EventResponse, MouseButton, MouseEventKind,
    Point, Rect, Size, WindowCommand,
};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextStyle, WindowConfig};

use crate::theme::{paint_tooltip, ThemeFonts, ThemeRadii, ThemeSpace, ThemeTokens, TypeScale};

const PANEL_WIDTH: f32 = 408.0;
const HEADER_HEIGHT: f32 = 44.0;
const PREVIEW_HEIGHT: f32 = 32.0;
const ROW_HEIGHT: f32 = 48.0;
const ROW_GAP: f32 = ThemeSpace::S1;
const FOOTER_HEIGHT: f32 = 28.0;
const MAX_VISIBLE_ROWS: usize = 7;

const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_UP: u32 = 0x26;
const VK_DOWN: u32 = 0x28;
const VK_KEY_1: u32 = 0x31;
const VK_KEY_9: u32 = 0x39;

const BADGE_NUMS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];
const FOOTER_STATIC_HINT: &str = "1-9 / ↑↓+Enter 填入 · Tab 切换模式 · Esc 取消";

/// Selection outcome produced by the Double-Copy Quick Fill floating picker.
pub enum QuickFillPickerResult {
    Dismissed,
    Selected {
        target: TargetAppWindow,
        mode: QuickFillMode,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HoverTarget {
    None,
    Close,
    Mode(QuickFillMode),
    Row(usize),
}

struct CachedAppRow {
    target: TargetAppWindow,
    title_line: String,
    proc_line: String,
}

struct PickerLayout {
    shell: Rect,
    title_rect: Rect,
    mode_track: Rect,
    mode_silent_btn: Rect,
    mode_paste_btn: Rect,
    close_btn: Rect,
    preview_rect: Rect,
    list_rect: Rect,
    footer_rect: Rect,
}

fn build_layout(size: Size) -> PickerLayout {
    let shell = Rect::new(1.0, 1.0, size.width - 2.0, size.height - 2.0);
    let pad = ThemeSpace::S3;
    let inner_x = shell.x + pad;
    let inner_w = shell.width - pad * 2.0;

    let close_size = 28.0;
    let close_btn = Rect::new(
        shell.right() - pad - close_size,
        shell.y + ThemeSpace::S2,
        close_size,
        close_size,
    );
    let title_rect = Rect::new(inner_x, shell.y + ThemeSpace::S2, 140.0, 28.0);
    let mode_w = 160.0;
    let mode_h = 28.0;
    let mode_track = Rect::new(
        close_btn.x - ThemeSpace::S2 - mode_w,
        shell.y + ThemeSpace::S2,
        mode_w,
        mode_h,
    );
    let half_w = (mode_w - ThemeSpace::S1) * 0.5;
    let mode_silent_btn = Rect::new(mode_track.x + 2.0, mode_track.y + 2.0, half_w, mode_h - 4.0);
    let mode_paste_btn = Rect::new(
        mode_silent_btn.right(),
        mode_track.y + 2.0,
        half_w,
        mode_h - 4.0,
    );

    let preview_rect = Rect::new(inner_x, shell.y + HEADER_HEIGHT, inner_w, PREVIEW_HEIGHT);
    let list_top = preview_rect.bottom() + ThemeSpace::S2;
    let footer_rect = Rect::new(
        inner_x,
        shell.bottom() - FOOTER_HEIGHT - ThemeSpace::S1,
        inner_w,
        FOOTER_HEIGHT,
    );
    let list_h = (footer_rect.y - list_top - ThemeSpace::S1).max(ROW_HEIGHT);
    let list_rect = Rect::new(inner_x, list_top, inner_w, list_h);

    PickerLayout {
        shell,
        title_rect,
        mode_track,
        mode_silent_btn,
        mode_paste_btn,
        close_btn,
        preview_rect,
        list_rect,
        footer_rect,
    }
}

fn format_single_line_preview(text: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(max_chars * 3);
    let mut prev_space = false;
    let mut count = 0usize;
    for ch in text.chars() {
        let normalized = if ch.is_whitespace() { ' ' } else { ch };
        if normalized == ' ' {
            if prev_space || out.is_empty() {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if count >= max_chars {
            out.push('…');
            break;
        }
        out.push(normalized);
        count += 1;
    }
    out
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        text.to_string()
    } else {
        let mut s: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

/// Returns `(work_area_phys, dpi_scale)` for the monitor containing `pt`.
fn monitor_work_area_and_dpi(pt: Point) -> (Rect, f32) {
    unsafe {
        let hmon = MonitorFromPoint(
            POINT {
                x: pt.x.round() as i32,
                y: pt.y.round() as i32,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            Rect::new(
                mi.rcWork.left as f32,
                mi.rcWork.top as f32,
                (mi.rcWork.right - mi.rcWork.left) as f32,
                (mi.rcWork.bottom - mi.rcWork.top) as f32,
            )
        } else {
            Rect::new(0.0, 0.0, 1920.0, 1040.0)
        };
        let mut dpi_x = 0u32;
        let mut dpi_y = 0u32;
        let dpi = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_x >= 96
        {
            dpi_x
        } else {
            GetDpiForSystem().max(96)
        };
        (work, dpi as f32 / 96.0)
    }
}

/// Floating application picker triggered by Double-Copy (`2x Ctrl+C`).
pub struct QuickFillPickerDelegate {
    dark_mode: bool,
    clip_preview: String,
    clip_count_label: String,
    rows: Vec<CachedAppRow>,
    mode: QuickFillMode,
    selected_idx: usize,
    hover: HoverTarget,
    last_mouse_pos: Option<Point>,
    last_cursor_pointer: bool,
    scroll_offset: usize,
    dismissed: bool,
    on_done: Option<Box<dyn FnOnce(QuickFillPickerResult)>>,
}

impl QuickFillPickerDelegate {
    /// Extracts a single-line preview and character count without cloning the full clipboard text.
    pub fn build_preview(clip_text: &str) -> (String, usize) {
        (
            format_single_line_preview(clip_text, 42),
            clip_text.chars().count(),
        )
    }

    pub fn spawn(
        dark_mode: bool,
        clip_preview: String,
        clip_char_count: usize,
        apps: Vec<TargetAppWindow>,
        default_mode: QuickFillMode,
        anchor: Point,
        on_done: Box<dyn FnOnce(QuickFillPickerResult)>,
    ) -> Result<Rc<Win32Window>, zui_render::SurfaceError> {
        let visible_rows = apps.len().clamp(1, MAX_VISIBLE_ROWS);
        let list_h = visible_rows as f32 * ROW_HEIGHT
            + visible_rows.saturating_sub(1) as f32 * ROW_GAP;
        let total_h = (HEADER_HEIGHT
            + PREVIEW_HEIGHT
            + ThemeSpace::S2
            + list_h
            + ThemeSpace::S1
            + FOOTER_HEIGHT
            + ThemeSpace::S2)
            .ceil();

        // Clamp inside the target monitor's real work area (excludes taskbar & multi-monitor dead zones)
        let (work, dpi_scale) = monitor_work_area_and_dpi(anchor);
        let phys_w = (PANEL_WIDTH * dpi_scale).ceil();
        let phys_h = (total_h * dpi_scale).ceil();
        let margin = (ThemeSpace::S3 * dpi_scale).ceil();

        let min_x = (work.x + margin).round() as i32;
        let min_y = (work.y + margin).round() as i32;
        let max_x = ((work.right() - phys_w - margin).round() as i32).max(min_x);
        let max_y = ((work.bottom() - phys_h - margin).round() as i32).max(min_y);
        let x = ((anchor.x - phys_w * 0.5).round() as i32).clamp(min_x, max_x);
        let y = ((anchor.y + (16.0 * dpi_scale)).round() as i32).clamp(min_y, max_y);

        let initial_selected = apps.iter().position(|a| !a.is_foreground).unwrap_or(0);
        let rows: Vec<CachedAppRow> = apps
            .into_iter()
            .map(|target| {
                let title_line = truncate_chars(&target.title, 28);
                let proc_line = target.display_app_label();
                CachedAppRow {
                    target,
                    title_line,
                    proc_line,
                }
            })
            .collect();

        let delegate = Self {
            dark_mode,
            clip_preview,
            clip_count_label: format!("{clip_char_count} 字"),
            rows,
            mode: default_mode,
            selected_idx: initial_selected,
            hover: HoverTarget::None,
            last_mouse_pos: None,
            last_cursor_pointer: false,
            scroll_offset: 0,
            dismissed: false,
            on_done: Some(on_done),
        };

        let win = Win32Window::create(
            WindowConfig {
                title: "Aitiy QuickFill".into(),
                class_name: "AitiyRS.QuickFillPicker".into(),
                x: Some(x),
                y: Some(y),
                width: PANEL_WIDTH as u32,
                height: total_h as u32,
                borderless: true,
                transparent: true,
                topmost: true,
                click_through: false,
                no_activate: false,
                tool_window: true,
                initially_visible: true,
                physical_bounds: false,
            },
            Box::new(delegate),
            false,
        )?;
        activate_window_foreground(win.hwnd());
        Ok(Rc::new(win))
    }

    fn max_scroll(&self) -> usize {
        self.rows.len().saturating_sub(MAX_VISIBLE_ROWS)
    }

    fn ensure_selected_visible(&mut self) {
        if self.selected_idx < self.scroll_offset {
            self.scroll_offset = self.selected_idx;
        } else if self.selected_idx >= self.scroll_offset + MAX_VISIBLE_ROWS {
            self.scroll_offset = self.selected_idx + 1 - MAX_VISIBLE_ROWS;
        }
    }

    fn row_rect(&self, list_rect: Rect, visible_slot: usize) -> Rect {
        let y = list_rect.y + visible_slot as f32 * (ROW_HEIGHT + ROW_GAP);
        Rect::new(list_rect.x, y, list_rect.width, ROW_HEIGHT)
    }

    fn hit_test_row(&self, list_rect: Rect, pt: Point) -> Option<usize> {
        if !list_rect.contains(pt) || self.rows.is_empty() {
            return None;
        }
        let rel_y = pt.y - list_rect.y;
        let stride = ROW_HEIGHT + ROW_GAP;
        let slot = (rel_y / stride).floor() as usize;
        let in_row_y = rel_y - slot as f32 * stride;
        if in_row_y > ROW_HEIGHT || slot >= MAX_VISIBLE_ROWS {
            return None;
        }
        let idx = self.scroll_offset + slot;
        (idx < self.rows.len()).then_some(idx)
    }

    fn emit_result(&mut self, result: QuickFillPickerResult) {
        self.dismissed = true;
        if let Some(cb) = self.on_done.take() {
            cb(result);
        }
    }

    fn finish(&mut self, result: QuickFillPickerResult, ctx: &mut EventCtx) {
        self.emit_result(result);
        ctx.push_command(WindowCommand::Close);
    }

    fn select_index(&mut self, idx: usize, ctx: &mut EventCtx) {
        if idx < self.rows.len() {
            let target = self.rows.swap_remove(idx).target;
            let mode = self.mode;
            // Grant foreground rights to the target app while our picker still holds foreground
            grant_foreground_to_window(target.hwnd, target.pid);
            self.finish(QuickFillPickerResult::Selected { target, mode }, ctx);
        }
    }
}

impl WindowDelegate for QuickFillPickerDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, _dpi_scale: f32) {
        canvas.clear(Color::TRANSPARENT);
        let t = ThemeTokens::for_mode(self.dark_mode);
        let lay = build_layout(size);

        // Card shell
        canvas.fill_rounded_rect(
            lay.shell,
            CornerRadius::uniform(ThemeRadii::SURFACE),
            t.surface,
        );
        canvas.stroke_rounded_rect(
            lay.shell,
            CornerRadius::uniform(ThemeRadii::SURFACE),
            t.border_strong,
            1.0,
        );

        // Title
        canvas.draw_text(
            "快速填入应用",
            lay.title_rect,
            &TextStyle {
                font_family: ThemeFonts::UI.into(),
                font_size: TypeScale::TITLE,
                weight: FontWeight::SemiBold,
                color: t.text_primary,
                align: TextAlign::Leading,
                ..Default::default()
            },
        );

        // Mode segmented pill track
        canvas.fill_rounded_rect(
            lay.mode_track,
            CornerRadius::uniform(ThemeRadii::CONTROL),
            t.surface_subtle,
        );
        canvas.stroke_rounded_rect(
            lay.mode_track,
            CornerRadius::uniform(ThemeRadii::CONTROL),
            t.border,
            1.0,
        );

        for (mode_opt, rect) in [
            (QuickFillMode::Silent, lay.mode_silent_btn),
            (QuickFillMode::ForegroundPaste, lay.mode_paste_btn),
        ] {
            let active = self.mode == mode_opt;
            let hovered = self.hover == HoverTarget::Mode(mode_opt);
            let fill = if active {
                t.accent_fill
            } else if hovered {
                t.surface_hover
            } else {
                Color::TRANSPARENT
            };
            if fill != Color::TRANSPARENT {
                canvas.fill_rounded_rect(
                    rect,
                    CornerRadius::uniform(ThemeRadii::CONTROL - 2.0),
                    fill,
                );
            }
            canvas.draw_text(
                mode_opt.display_label(),
                rect,
                &TextStyle {
                    font_family: ThemeFonts::UI.into(),
                    font_size: TypeScale::CAPTION,
                    weight: if active {
                        FontWeight::SemiBold
                    } else {
                        FontWeight::Regular
                    },
                    color: if active { Color::WHITE } else { t.text_muted },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        }

        // Close button (×) — always clickable even if foreground-lock prevented focus
        let close_hovered = self.hover == HoverTarget::Close;
        if close_hovered {
            canvas.fill_rounded_rect(
                lay.close_btn,
                CornerRadius::uniform(ThemeRadii::CONTROL),
                t.danger_fill,
            );
        }
        canvas.draw_text(
            "×",
            lay.close_btn,
            &TextStyle {
                font_family: ThemeFonts::UI.into(),
                font_size: TypeScale::TITLE,
                weight: FontWeight::SemiBold,
                color: if close_hovered {
                    Color::WHITE
                } else {
                    t.text_muted
                },
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        // Clipboard text preview bar
        canvas.fill_rounded_rect(
            lay.preview_rect,
            CornerRadius::uniform(ThemeRadii::CONTROL),
            t.surface_subtle,
        );
        canvas.stroke_rounded_rect(
            lay.preview_rect,
            CornerRadius::uniform(ThemeRadii::CONTROL),
            t.border,
            1.0,
        );
        let count_w = 56.0;
        let preview_text_rect = Rect::new(
            lay.preview_rect.x + ThemeSpace::S2,
            lay.preview_rect.y,
            lay.preview_rect.width - count_w - ThemeSpace::S4,
            lay.preview_rect.height,
        );
        let preview_count_rect = Rect::new(
            lay.preview_rect.right() - count_w - ThemeSpace::S2,
            lay.preview_rect.y,
            count_w,
            lay.preview_rect.height,
        );
        canvas.draw_text(
            &self.clip_preview,
            preview_text_rect,
            &TextStyle {
                font_family: ThemeFonts::UI.into(),
                font_size: TypeScale::LABEL,
                color: t.text_primary,
                align: TextAlign::Leading,
                ..Default::default()
            },
        );
        canvas.draw_text(
            &self.clip_count_label,
            preview_count_rect,
            &TextStyle {
                font_family: ThemeFonts::MONO.into(),
                font_size: TypeScale::CAPTION,
                color: t.text_muted,
                align: TextAlign::Trailing,
                ..Default::default()
            },
        );

        // App list (zero per-row String allocations during paint)
        if self.rows.is_empty() {
            canvas.draw_text(
                "未检测到可填入的桌面应用窗口",
                lay.list_rect,
                &TextStyle {
                    font_family: ThemeFonts::UI.into(),
                    font_size: TypeScale::BODY,
                    color: t.text_muted,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        } else {
            // Hoist TextStyle templates out of the row loop to avoid ~28 String allocations per repaint
            let mut badge_style = TextStyle {
                font_family: ThemeFonts::MONO.into(),
                font_size: TypeScale::CAPTION,
                weight: FontWeight::SemiBold,
                color: t.text_muted,
                align: TextAlign::Center,
                ..Default::default()
            };
            let mut title_style = TextStyle {
                font_family: ThemeFonts::UI.into(),
                font_size: TypeScale::BODY,
                weight: FontWeight::Regular,
                color: t.text_primary,
                align: TextAlign::Leading,
                ..Default::default()
            };
            let proc_style = TextStyle {
                font_family: ThemeFonts::MONO.into(),
                font_size: TypeScale::CAPTION,
                color: t.text_muted,
                align: TextAlign::Leading,
                ..Default::default()
            };
            let mut pill_style = TextStyle {
                font_family: ThemeFonts::UI.into(),
                font_size: TypeScale::CAPTION,
                weight: FontWeight::SemiBold,
                color: t.accent_text,
                align: TextAlign::Center,
                ..Default::default()
            };

            let end = (self.scroll_offset + MAX_VISIBLE_ROWS).min(self.rows.len());
            for (slot, idx) in (self.scroll_offset..end).enumerate() {
                let row = &self.rows[idx];
                let rr = self.row_rect(lay.list_rect, slot);
                let is_selected = idx == self.selected_idx;
                let is_hovered = self.hover == HoverTarget::Row(idx);

                let bg = if is_selected {
                    t.accent_tint
                } else if is_hovered {
                    t.surface_subtle
                } else {
                    Color::TRANSPARENT
                };
                if bg != Color::TRANSPARENT {
                    canvas.fill_rounded_rect(
                        rr,
                        CornerRadius::uniform(ThemeRadii::CONTROL),
                        bg,
                    );
                }
                if is_selected {
                    canvas.stroke_rounded_rect(
                        rr,
                        CornerRadius::uniform(ThemeRadii::CONTROL),
                        t.accent_border,
                        1.0,
                    );
                }

                // Shortcut number badge (1..9) using documented ThemeRadii::CONTROL
                let badge = Rect::new(rr.x + ThemeSpace::S2, rr.y + ThemeSpace::S3, 24.0, 24.0);
                canvas.fill_rounded_rect(
                    badge,
                    CornerRadius::uniform(ThemeRadii::CONTROL),
                    if is_selected {
                        t.accent_fill
                    } else {
                        t.surface_subtle
                    },
                );
                let num_text = BADGE_NUMS.get(idx).copied().unwrap_or("·");
                badge_style.color = if is_selected {
                    Color::WHITE
                } else {
                    t.text_muted
                };
                canvas.draw_text(num_text, badge, &badge_style);

                let tag_label = if row.target.is_minimized {
                    Some(("最小化", t.status_warn_text, t.status_warn_dot.with_alpha(0.16)))
                } else if row.target.is_foreground {
                    Some(("当前", t.accent_text, t.accent_tint))
                } else {
                    None
                };

                let right_reserved = if tag_label.is_some() { 60.0 } else { ThemeSpace::S2 };
                let text_x = badge.right() + ThemeSpace::S2;
                let text_w = (rr.right() - text_x - right_reserved).max(40.0);

                title_style.weight = if is_selected {
                    FontWeight::SemiBold
                } else {
                    FontWeight::Regular
                };
                canvas.draw_text(
                    &row.title_line,
                    Rect::new(text_x, rr.y + ThemeSpace::S1, text_w, 20.0),
                    &title_style,
                );
                canvas.draw_text(
                    &row.proc_line,
                    Rect::new(text_x, rr.y + ThemeSpace::S6, text_w, 16.0),
                    &proc_style,
                );

                if let Some((label, fg, bg_tint)) = tag_label {
                    let pill = Rect::new(rr.right() - 52.0, rr.y + 14.0, 44.0, 20.0);
                    canvas.fill_rounded_rect(
                        pill,
                        CornerRadius::uniform(pill.height * 0.5),
                        bg_tint,
                    );
                    pill_style.color = fg;
                    canvas.draw_text(label, pill, &pill_style);
                }
            }
        }

        // Footer hint
        let footer_style = TextStyle {
            font_family: ThemeFonts::UI.into(),
            font_size: TypeScale::CAPTION,
            color: t.text_muted,
            align: TextAlign::Center,
            ..Default::default()
        };
        if self.rows.len() > MAX_VISIBLE_ROWS {
            let paged = format!(
                "1-9 / ↑↓+Enter 填入 · Tab 切换模式 · 滚轮翻页 ({}/{})",
                self.selected_idx + 1,
                self.rows.len()
            );
            canvas.draw_text(&paged, lay.footer_rect, &footer_style);
        } else {
            canvas.draw_text(FOOTER_STATIC_HINT, lay.footer_rect, &footer_style);
        }

        // Hover tooltip for the icon-only close button (`DESIGN.md` — Icons)
        if self.hover == HoverTarget::Close {
            paint_tooltip(canvas, &t, lay.shell, lay.close_btn, "关闭 (Esc)");
        }
    }

    fn on_event(&mut self, event: &Event, size: Size, ctx: &mut EventCtx) -> EventResponse {
        let lay = build_layout(size);
        match event {
            Event::Key(k) if k.is_down => match k.vk_code {
                VK_ESCAPE => {
                    self.finish(QuickFillPickerResult::Dismissed, ctx);
                    EventResponse::HANDLED
                }
                VK_TAB => {
                    self.mode = self.mode.toggle();
                    EventResponse::HANDLED
                }
                VK_UP => {
                    if !self.rows.is_empty() {
                        self.selected_idx = if self.selected_idx == 0 {
                            self.rows.len() - 1
                        } else {
                            self.selected_idx - 1
                        };
                        self.ensure_selected_visible();
                    }
                    EventResponse::HANDLED
                }
                VK_DOWN => {
                    if !self.rows.is_empty() {
                        self.selected_idx = (self.selected_idx + 1) % self.rows.len();
                        self.ensure_selected_visible();
                    }
                    EventResponse::HANDLED
                }
                VK_RETURN | VK_SPACE => {
                    self.select_index(self.selected_idx, ctx);
                    EventResponse::HANDLED
                }
                vk @ VK_KEY_1..=VK_KEY_9 => {
                    let idx = (vk - VK_KEY_1) as usize;
                    if idx < self.rows.len() {
                        self.select_index(idx, ctx);
                        EventResponse::HANDLED
                    } else {
                        EventResponse::IGNORED
                    }
                }
                _ => EventResponse::IGNORED,
            },
            Event::Wheel(w) => {
                let max_s = self.max_scroll();
                if max_s == 0 {
                    return EventResponse::IGNORED;
                }
                let prev = self.scroll_offset;
                if w.delta_y > 0.0 {
                    self.scroll_offset = self.scroll_offset.saturating_sub(1);
                } else if w.delta_y < 0.0 {
                    self.scroll_offset = (self.scroll_offset + 1).min(max_s);
                }
                if self.scroll_offset != prev {
                    EventResponse::HANDLED
                } else {
                    EventResponse::IGNORED
                }
            }
            Event::Mouse(m) => match m.kind {
                MouseEventKind::Move => {
                    let moved = self
                        .last_mouse_pos
                        .map(|p| (p.x - m.position.x).abs() > 0.5 || (p.y - m.position.y).abs() > 0.5)
                        .unwrap_or(false);
                    self.last_mouse_pos = Some(m.position);

                    let next_hover = if lay.close_btn.contains(m.position) {
                        HoverTarget::Close
                    } else if lay.mode_silent_btn.contains(m.position) {
                        HoverTarget::Mode(QuickFillMode::Silent)
                    } else if lay.mode_paste_btn.contains(m.position) {
                        HoverTarget::Mode(QuickFillMode::ForegroundPaste)
                    } else if let Some(idx) = self.hit_test_row(lay.list_rect, m.position) {
                        HoverTarget::Row(idx)
                    } else {
                        HoverTarget::None
                    };

                    let pointer = next_hover != HoverTarget::None;
                    if pointer != self.last_cursor_pointer {
                        self.last_cursor_pointer = pointer;
                        ctx.push_command(WindowCommand::SetCursor(if pointer {
                            CursorIcon::Pointer
                        } else {
                            CursorIcon::Default
                        }));
                    }

                    let mut changed = next_hover != self.hover;
                    self.hover = next_hover;
                    // Only let hover override the initial keyboard selection after real pointer movement
                    if moved {
                        if let HoverTarget::Row(idx) = next_hover {
                            if self.selected_idx != idx {
                                self.selected_idx = idx;
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        EventResponse::HANDLED
                    } else {
                        EventResponse::IGNORED
                    }
                }
                MouseEventKind::Leave => {
                    if self.last_cursor_pointer {
                        self.last_cursor_pointer = false;
                        ctx.push_command(WindowCommand::SetCursor(CursorIcon::Default));
                    }
                    if self.hover != HoverTarget::None {
                        self.hover = HoverTarget::None;
                        EventResponse::HANDLED
                    } else {
                        EventResponse::IGNORED
                    }
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    if lay.close_btn.contains(m.position) {
                        self.finish(QuickFillPickerResult::Dismissed, ctx);
                        return EventResponse::HANDLED;
                    }
                    if lay.mode_silent_btn.contains(m.position) {
                        self.mode = QuickFillMode::Silent;
                        return EventResponse::HANDLED;
                    }
                    if lay.mode_paste_btn.contains(m.position) {
                        self.mode = QuickFillMode::ForegroundPaste;
                        return EventResponse::HANDLED;
                    }
                    if let Some(idx) = self.hit_test_row(lay.list_rect, m.position) {
                        self.select_index(idx, ctx);
                        return EventResponse::HANDLED;
                    }
                    EventResponse::IGNORED
                }
                MouseEventKind::Down(MouseButton::Right) => {
                    self.finish(QuickFillPickerResult::Dismissed, ctx);
                    EventResponse::HANDLED
                }
                _ => EventResponse::IGNORED,
            },
            _ => EventResponse::IGNORED,
        }
    }

    fn on_custom_message(&mut self, hwnd: HWND, msg: u32, wparam: usize, _lparam: isize) -> bool {
        if msg == WM_ACTIVATE && (wparam & 0xFFFF) == 0 && !self.dismissed {
            self.emit_result(QuickFillPickerResult::Dismissed);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        false
    }

    fn on_close_requested(&mut self) -> bool {
        self.emit_result(QuickFillPickerResult::Dismissed);
        false
    }
}
