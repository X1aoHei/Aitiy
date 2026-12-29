use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aitiy_config::RackConfig;
use aitiy_platform_win32::{
    copy_bgra_to_clipboard, get_clipboard_text, set_clipboard_text, show_rack_context_menu,
    HookSharedFlags, RackMenuCommand,
};
use aitiy_screenshot::{RackCardKind, RackItem, RackStore, ScreenshotImage};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_LBUTTON, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowLongW, KillTimer, SetForegroundWindow, SetTimer, SetWindowLongW,
    SetWindowPos, GWL_EXSTYLE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, WM_APP, WS_EX_NOACTIVATE,
};
use zui_backend_win32::{D2DCanvas, Win32Window, WindowDelegate};
use zui_core::{
    Color, CornerRadius, CursorIcon, Event, EventCtx, EventResponse, MouseButton, MouseEventKind,
    Point, Rect, Size, WindowCommand,
};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextStyle, WindowConfig};

const TIMER_RACK_ANIM: usize = 11;
const TIMER_RACK_CARET: usize = 12;
const WM_CAPTURECHANGED: u32 = 0x0215;
pub const WM_AITIY_RACK_SYNC: u32 = WM_APP + 220;

/// Actions emitted by the Rack window back to the main application controller.
pub enum RackHostAction {
    OpenHistoryGallery,
    PinFromDisk {
        full_path: Option<PathBuf>,
        thumb_path: Option<PathBuf>,
        screen_x: i32,
        screen_y: i32,
    },
    SaveImageCopy {
        full_path: Option<PathBuf>,
        thumb_path: Option<PathBuf>,
        dst: PathBuf,
    },
    Toast(String),
    ConfigChanged(RackConfig),
    RevealInExplorer(PathBuf),
    HideIfRetracted,
    SetTallCanvas(bool),
}

/// Resizes the Rack HWND height between compact clothesline band (so always-on mode never blocks
/// clicks on underlying apps) and tall canvas height (only while hover preview / editor / pull-down drag is active).
pub fn resize_rack_window_height(win: &Win32Window, ctrl: &RackController, tall: bool) {
    let hwnd = win.hwnd();
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let dpi_scale = if dpi == 0 {
        1.0
    } else {
        (dpi as f32 / 96.0).clamp(1.0, 3.0)
    };
    let win_w = ctrl.work_area.width.round().max(800.0) as i32;
    let logical_h = if tall {
        460.0
    } else {
        (192.0 * ctrl.scale()).max(168.0)
    };
    let win_h = (logical_h * dpi_scale)
        .round()
        .min(ctrl.work_area.height.max(168.0)) as i32;
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            win_w,
            win_h,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Shared mutable controller for the SnowAir-style top-of-screen Clothesline Rack.
pub struct RackController {
    pub store: RackStore,
    pub config: RackConfig,
    /// `true` when expanded/visible; `false` when retracted to screen top.
    pub expanded: bool,
    pub slide_t: f32,
    pub target_slide: f32,
    pub last_tick: Instant,
    pub scroll_x: f32,
    pub hover_leave_at: Option<Instant>,
    pub copied_toast_idx: Option<usize>,
    pub copied_toast_until: Option<Instant>,
    pub entrance_item_id: Option<u64>,
    pub entrance_started: Option<Instant>,
    pub work_area: Rect,
    /// Shared mirror of `RackWindowDelegate::tall_canvas` so config/size updates
    /// never shrink the HWND while an inline editor, hover preview, or drag is active.
    pub tall_canvas: bool,
}

impl RackController {
    pub fn new(store: RackStore, config: RackConfig, work_area: Rect) -> Self {
        let start_open = config.enabled && config.display_mode == 1;
        Self {
            store,
            config,
            expanded: start_open,
            slide_t: if start_open { 1.0 } else { 0.0 },
            target_slide: if start_open { 1.0 } else { 0.0 },
            last_tick: Instant::now(),
            scroll_x: 0.0,
            hover_leave_at: None,
            copied_toast_idx: None,
            copied_toast_until: None,
            entrance_item_id: None,
            entrance_started: None,
            work_area,
            tall_canvas: false,
        }
    }

    pub fn scale(&self) -> f32 {
        match self.config.size {
            0 => 0.80,
            2 => 1.18,
            _ => 1.00,
        }
    }

    pub fn expand_now(&mut self, win: &Win32Window) {
        if !self.config.enabled {
            return;
        }
        self.expanded = true;
        self.target_slide = 1.0;
        self.hover_leave_at = None;
        self.last_tick = Instant::now();
        win.show();
        win.set_timer(TIMER_RACK_ANIM, 16);
        win.invalidate();
    }

    pub fn retract_now(&mut self, win: &Win32Window) {
        self.target_slide = 0.0;
        self.hover_leave_at = None;
        self.last_tick = Instant::now();
        win.set_timer(TIMER_RACK_ANIM, 16);
        win.invalidate();
    }

    pub fn toggle(&mut self, win: &Win32Window) {
        if !self.config.enabled {
            self.config.enabled = true;
        }
        if self.expanded && self.target_slide > 0.5 {
            self.retract_now(win);
        } else {
            self.expand_now(win);
        }
    }

    pub fn notify_new_card(&mut self, item_id: u64, win: &Win32Window) {
        self.entrance_item_id = Some(item_id);
        self.entrance_started = Some(Instant::now());
        // Scroll to the rightmost newest card cleanly
        self.scroll_x = 1_000_000.0;
        if self.config.enabled {
            self.expand_now(win);
            if self.config.display_mode == 0 {
                // Auto-retract gracefully after 2.6s if cursor doesn't enter the rack
                self.hover_leave_at = Some(Instant::now() + Duration::from_millis(2000));
            }
        }
    }
}

#[derive(Clone, Copy)]
struct ThemePalette {
    rope: Color,
    rope_hi: Color,
    peg_fill: Color,
    peg_stroke: Color,
    peg_line: Color,
    env_back: Color,
    env_front: Color,
    env_stroke: Color,
    env_letter: Color,
    basket_main: Color,
    basket_dark: Color,
    basket_hi: Color,
    basket_hook: Color,
    card_frame: Color,
    card_border: Color,
    card_bg: Color,
    card_fg: Color,
}

fn theme_palette(theme_idx: u8) -> ThemePalette {
    match theme_idx {
        // 1 = 奶白 (Cream)
        1 => ThemePalette {
            rope: Color::from_hex(0xE8E1D5),
            rope_hi: Color::from_hex(0xFAF7F2),
            peg_fill: Color::from_hex(0xEFE9DF),
            peg_stroke: Color::from_hex(0xC9C0B2),
            peg_line: Color::from_hex(0xD8CFC0),
            env_back: Color::from_hex(0xF3EDE2),
            env_front: Color::from_hex(0xFBF8F3),
            env_stroke: Color::from_hex(0xDDD4C6),
            env_letter: Color::from_hex(0xFFFFFF),
            basket_main: Color::from_hex(0xEFE9DF),
            basket_dark: Color::from_hex(0xC8BEB0),
            basket_hi: Color::from_hex(0xFCF9F4),
            basket_hook: Color::from_hex(0xE5DDD0),
            card_frame: Color::from_hex(0xFCFBF8),
            card_border: Color::from_hex(0xDED6C8),
            card_bg: Color::from_hex(0xF8F5EE),
            card_fg: Color::from_hex(0x27272A),
        },
        // 2 = 木棉 (Kapok)
        2 => ThemePalette {
            rope: Color::from_hex(0xE0C5A2),
            rope_hi: Color::from_hex(0xF4E3C9),
            peg_fill: Color::from_hex(0xE0BC8E),
            peg_stroke: Color::from_hex(0xA47949),
            peg_line: Color::from_hex(0xB98D5A),
            env_back: Color::from_hex(0xDFC49F),
            env_front: Color::from_hex(0xECD4B4),
            env_stroke: Color::from_hex(0xC29F74),
            env_letter: Color::from_hex(0xF9F5EC),
            basket_main: Color::from_hex(0xDDA96F),
            basket_dark: Color::from_hex(0x9E6B35),
            basket_hi: Color::from_hex(0xF3CA96),
            basket_hook: Color::from_hex(0xCFA066),
            card_frame: Color::from_hex(0xFDF9F1),
            card_border: Color::from_hex(0xD9C0A0),
            card_bg: Color::from_hex(0xFAF3E6),
            card_fg: Color::from_hex(0x3B2B1A),
        },
        // 3 = 深沉 (Dark)
        3 => ThemePalette {
            rope: Color::from_hex(0x64748B),
            rope_hi: Color::from_hex(0x94A3B8),
            peg_fill: Color::from_hex(0x272D36),
            peg_stroke: Color::from_hex(0x4B5563),
            peg_line: Color::from_hex(0x111827),
            env_back: Color::from_hex(0x475569),
            env_front: Color::from_hex(0x64748B),
            env_stroke: Color::from_hex(0x334155),
            env_letter: Color::from_hex(0xF1ECE3),
            basket_main: Color::from_hex(0x374151),
            basket_dark: Color::from_hex(0x1F2937),
            basket_hi: Color::from_hex(0x6B7280),
            basket_hook: Color::from_hex(0x4B5563),
            card_frame: Color::from_hex(0x1E293B),
            card_border: Color::from_hex(0x475569),
            card_bg: Color::from_hex(0x0F172A),
            card_fg: Color::from_hex(0xF1F5F9),
        },
        // 0 = 银灰 (Silver - Default)
        _ => ThemePalette {
            rope: Color::from_hex(0xAEB8C4),
            rope_hi: Color::from_hex(0xE2E8F0),
            peg_fill: Color::from_hex(0xCFD6DF),
            peg_stroke: Color::from_hex(0x7C8898),
            peg_line: Color::from_hex(0x94A3B8),
            env_back: Color::from_hex(0xECE3D7),
            env_front: Color::from_hex(0xF7F1E8),
            env_stroke: Color::from_hex(0xD5C9B9),
            env_letter: Color::from_hex(0xFCF9F4),
            basket_main: Color::from_hex(0x94A3B8),
            basket_dark: Color::from_hex(0x475569),
            basket_hi: Color::from_hex(0xE2E8F0),
            basket_hook: Color::from_hex(0xCBD5E1),
            card_frame: Color::WHITE,
            card_border: Color::from_hex(0xCBD5E1),
            card_bg: Color::from_hex(0xF8FAFC),
            card_fg: Color::from_hex(0x1E293B),
        },
    }
}

const NOTE_PASTEL_BG: [u32; 4] = [0xFEF3C7, 0xFCE7F3, 0xE0F2FE, 0xDCFCE7];
const NOTE_PASTEL_BORDER: [u32; 4] = [0xF59E0B, 0xEC4899, 0x38BDF8, 0x22C55E];

enum EditorMode {
    NewNote { color_idx: u8, text: String },
    EditCaption { item_id: u64, anchor_x: f32, text: String },
}

#[derive(Clone, Copy)]
struct CardSlot {
    idx: usize,
    rect: Rect,
    rope_y: f32,
}

#[derive(Clone)]
struct RackLayout {
    slide_ease: f32,
    rope_y_left: f32,
    rope_sag: f32,
    envelope_rect: Option<Rect>,
    basket_rect: Option<Rect>,
    theme_btn_rect: Rect,
    collapse_rect: Rect,
    scroll_left_rect: Option<Rect>,
    scroll_right_rect: Option<Rect>,
    empty_new_note_rect: Option<Rect>,
    cards_clip: Rect,
    slots: Vec<CardSlot>,
    max_scroll: f32,
}

pub struct RackWindowDelegate {
    ctrl: Rc<RefCell<RackController>>,
    hwnd_raw: Rc<RefCell<isize>>,
    hook_flags: Arc<HookSharedFlags>,
    tall_canvas: bool,
    cursor_pos: Option<Point>,
    hovered_card: Option<usize>,
    hover_card_since: Option<Instant>,
    hover_preview_shown: bool,
    hovered_envelope: bool,
    hovered_basket: bool,
    hovered_collapse: bool,
    hovered_theme_btn: bool,

    // Drag state (horizontal reorder OR pull-down to pin!)
    press_card: Option<usize>,
    press_pos: Point,
    dragging_card: Option<usize>,
    drag_pos: Point,
    drag_insert_idx: Option<usize>,
    drag_pull_down: bool,

    // Double-click detection
    last_click_card: Option<usize>,
    last_click_time: Option<Instant>,

    // Inline Note / Caption editor
    editor: Option<EditorMode>,
    caret_epoch: Instant,
    in_context_menu: bool,

    on_action: Box<dyn FnMut(RackHostAction)>,
}

impl RackWindowDelegate {
    pub fn spawn(
        ctrl: Rc<RefCell<RackController>>,
        hook_flags: Arc<HookSharedFlags>,
        on_action: Box<dyn FnMut(RackHostAction)>,
    ) -> Result<Rc<Win32Window>, zui_render::SurfaceError> {
        let (work_area, initially_visible, rack_scale) = {
            let c = ctrl.borrow();
            (c.work_area, c.expanded, c.scale())
        };
        let win_w = work_area.width.round().max(800.0) as u32;
        let sys_dpi = unsafe { GetDpiForSystem() };
        let dpi_scale = if sys_dpi == 0 {
            1.0
        } else {
            (sys_dpi as f32 / 96.0).clamp(1.0, 3.0)
        };
        // Start with compact clothesline height so always-on mode never blocks clicks below the cards;
        // dynamically expands to 460*dpi ONLY while hover preview, drag-to-pin, or inline editor is open!
        let win_h = ((192.0 * rack_scale).max(168.0) * dpi_scale)
            .round()
            .min(work_area.height.max(168.0)) as u32;
        let hwnd_raw = Rc::new(RefCell::new(0isize));
        let delegate = Self {
            ctrl: Rc::clone(&ctrl),
            hwnd_raw: Rc::clone(&hwnd_raw),
            hook_flags,
            tall_canvas: false,
            cursor_pos: None,
            hovered_card: None,
            hover_card_since: None,
            hover_preview_shown: false,
            hovered_envelope: false,
            hovered_basket: false,
            hovered_collapse: false,
            hovered_theme_btn: false,
            press_card: None,
            press_pos: Point::ZERO,
            dragging_card: None,
            drag_pos: Point::ZERO,
            drag_insert_idx: None,
            drag_pull_down: false,
            last_click_card: None,
            last_click_time: None,
            editor: None,
            caret_epoch: Instant::now(),
            in_context_menu: false,
            on_action,
        };
        let win = Win32Window::create(
            WindowConfig {
                title: "Aitiy 悬浮晾衣架".into(),
                class_name: "AitiyRS.Rack".into(),
                x: Some(work_area.x.round() as i32),
                y: Some(work_area.y.round() as i32),
                width: win_w,
                height: win_h,
                borderless: true,
                transparent: true,
                topmost: true,
                click_through: false,
                no_activate: true,
                tool_window: true,
                initially_visible,
                physical_bounds: true,
            },
            Box::new(delegate),
            false,
        )?;
        *hwnd_raw.borrow_mut() = win.hwnd().0 as isize;
        win.set_exclude_from_capture(true);
        if initially_visible {
            win.set_timer(TIMER_RACK_ANIM, 16);
        }
        Ok(Rc::new(win))
    }

    fn rope_y_at(&self, x: f32, width: f32, base_y: f32, sag: f32) -> f32 {
        let half = (width * 0.5).max(1.0);
        let nx = ((x - half) / half).clamp(-1.0, 1.0);
        base_y + sag * (1.0 - nx * nx)
    }

    fn card_dims(&self, item: &RackItem, s: f32) -> (f32, f32) {
        // Exact SnowAir FUN_18005cec0 card dimension formula!
        match item.kind {
            RackCardKind::Image => {
                let aspect = if item.aspect > 0.01 { item.aspect } else { 1.4 };
                let mut inner_w = 136.0 * s;
                let max_h = 104.0 * s;
                if inner_w / aspect > max_h {
                    inner_w = max_h * aspect;
                }
                let inner_h = (inner_w / aspect).clamp(52.0 * s, max_h);
                (inner_w + 8.0 * s, inner_h + 8.0 * s)
            }
            RackCardKind::Note => (150.0 * s * 1.08, 102.0 * s),
            RackCardKind::Text => (150.0 * s, 102.0 * s),
        }
    }

    fn compute_layout(&self, size: Size) -> RackLayout {
        let c = self.ctrl.borrow();
        let s = c.scale();
        let slide_ease = ease_out_cubic(c.slide_t);
        let slide_offset = -(1.0 - slide_ease) * (175.0 * s);

        let rope_y_left = 18.0 * s + slide_offset;
        let rope_sag = 14.0 * s;

        let side_margin = 34.0 * s;
        let fixture_w = 96.0 * s;
        let fixture_h = 98.0 * s;

        let envelope_rect = if !c.config.hide_envelope {
            let ex = side_margin;
            let ry = self.rope_y_at(ex + fixture_w * 0.5, size.width, rope_y_left, rope_sag);
            Some(Rect::new(ex, ry + 14.0 * s, fixture_w, fixture_h))
        } else {
            None
        };

        let basket_rect = if !c.config.hide_basket {
            let bx = size.width - side_margin - fixture_w - 28.0 * s;
            let ry = self.rope_y_at(bx + fixture_w * 0.5, size.width, rope_y_left, rope_sag);
            Some(Rect::new(bx, ry + 14.0 * s, fixture_w + 10.0 * s, fixture_h))
        } else {
            None
        };

        let ctrl_y = (8.0 + slide_offset).max(-44.0);
        let collapse_rect = Rect::new(size.width - 34.0, ctrl_y, 26.0, 24.0);
        let theme_btn_rect = Rect::new(collapse_rect.x - 28.0, ctrl_y, 26.0, 24.0);

        let cards_left = if let Some(er) = envelope_rect {
            er.right() + 26.0 * s
        } else {
            side_margin
        };
        let cards_right = if let Some(br) = basket_rect {
            br.x - 26.0 * s
        } else {
            size.width - side_margin - 48.0
        };
        let cards_w = (cards_right - cards_left).max(160.0);
        let cards_clip = Rect::new(cards_left - 8.0, 0.0, cards_w + 16.0, size.height);

        let gap = 24.0 * s; // Exact SnowAir FUN_18006f930 spacing!
        let mut total_w = 0.0f32;
        let dims: Vec<(f32, f32)> = c
            .store
            .items()
            .iter()
            .map(|it| self.card_dims(it, s))
            .collect();
        for (i, (w, _)) in dims.iter().enumerate() {
            total_w += *w;
            if i + 1 < dims.len() {
                total_w += gap;
            }
        }

        let max_scroll = (total_w - cards_w).max(0.0);
        let scroll = c.scroll_x.clamp(0.0, max_scroll);
        let scroll_btn_y = rope_y_left + rope_sag + 56.0 * s;
        let scroll_left_rect = if max_scroll > 1.0 && scroll > 1.0 {
            Some(Rect::new(cards_left - 14.0, scroll_btn_y, 26.0, 26.0))
        } else {
            None
        };
        let scroll_right_rect = if max_scroll > 1.0 && scroll + 1.0 < max_scroll {
            Some(Rect::new(cards_right - 12.0, scroll_btn_y, 26.0, 26.0))
        } else {
            None
        };
        let empty_new_note_rect = if c.store.items().is_empty() {
            let empty_y = rope_y_left + rope_sag + 28.0 * s;
            let pill_x = (size.width - 420.0) * 0.5;
            Some(Rect::new(pill_x + 318.0, empty_y + 5.0, 92.0, 24.0))
        } else {
            None
        };
        // Center cards nicely along the clothesline when fewer cards than viewport width
        let base_start_x = if total_w < cards_w {
            cards_left + (cards_w - total_w) * 0.5
        } else {
            cards_left - scroll
        };

        let mut slots = Vec::with_capacity(dims.len());
        let mut cx = base_start_x;
        for (idx, ((w, h), item)) in dims.iter().zip(c.store.items().iter()).enumerate() {
            // Visual push-aside ("拖拽让位：两侧让开") when dragging a card horizontally!
            let mut shift_x = 0.0f32;
            if let (Some(drag_idx), Some(ins_idx)) = (self.dragging_card, self.drag_insert_idx) {
                if !self.drag_pull_down && idx != drag_idx {
                    if idx < ins_idx {
                        shift_x = -10.0 * s;
                    } else {
                        shift_x = 14.0 * s;
                    }
                }
            }
            let x = cx + shift_x;
            let mid_x = x + *w * 0.5;
            let ry = self.rope_y_at(mid_x, size.width, rope_y_left, rope_sag);
            let mut y = ry + 15.0 * s;

            // Entrance drop-in animation for newly hung card
            if c.entrance_item_id == Some(item.id) {
                if let Some(st) = c.entrance_started {
                    let t = (st.elapsed().as_secs_f32() / 0.36).clamp(0.0, 1.0);
                    let drop_y = (1.0 - ease_out_back(t)) * 46.0 * s;
                    y -= drop_y;
                }
            }

            slots.push(CardSlot {
                idx,
                rect: Rect::new(x, y, *w, *h),
                rope_y: ry,
            });
            cx += *w + gap;
        }

        RackLayout {
            slide_ease,
            rope_y_left,
            rope_sag,
            envelope_rect,
            basket_rect,
            theme_btn_rect,
            collapse_rect,
            scroll_left_rect,
            scroll_right_rect,
            empty_new_note_rect,
            cards_clip,
            slots,
            max_scroll,
        }
    }

    fn card_quick_buttons(&self, r: Rect, s: f32) -> (Rect, Rect) {
        let btn = (20.0 * s).clamp(18.0, 22.0);
        let pad = 5.0;
        let btn_remove = Rect::new(r.right() - pad - btn, r.y + pad, btn, btn);
        let btn_action = Rect::new(r.right() - pad - btn, r.bottom() - pad - btn, btn, btn);
        (btn_remove, btn_action)
    }

    fn paint_top_scrim(&self, canvas: &mut D2DCanvas<'_>, width: f32, theme_idx: u8, slide_ease: f32, s: f32) {
        if slide_ease <= 0.02 {
            return;
        }
        let bands = 14usize;
        let total_h = 152.0 * s * slide_ease;
        let band_h = total_h / bands as f32;
        let (base_col, max_a) = match theme_idx {
            3 => (Color::from_hex(0x020617), 0.36),
            2 => (Color::from_hex(0x291E14), 0.20),
            1 => (Color::from_hex(0x1E293B), 0.16),
            _ => (Color::from_hex(0x0F172A), 0.22),
        };
        for i in 0..bands {
            let t = i as f32 / bands as f32;
            let a = max_a * (1.0 - t).powi(2) * slide_ease;
            if a <= 0.004 {
                continue;
            }
            canvas.fill_rect(
                Rect::new(0.0, i as f32 * band_h, width, band_h + 0.8),
                base_col.with_alpha(a),
            );
        }
    }

    fn paint_rope(&self, canvas: &mut D2DCanvas<'_>, width: f32, base_y: f32, sag: f32, pal: ThemePalette, s: f32) {
        let segs = 48usize;
        let thick = (3.0 * s).clamp(2.2, 4.2);
        for i in 0..segs {
            let t0 = i as f32 / segs as f32;
            let t1 = (i + 1) as f32 / segs as f32;
            let x0 = t0 * width;
            let x1 = t1 * width;
            let y0 = self.rope_y_at(x0, width, base_y, sag);
            let y1 = self.rope_y_at(x1, width, base_y, sag);
            // Smooth fade-out at extreme left/right 8% edges matching rc_1020..1023!
            let tm = (t0 + t1) * 0.5;
            let edge_alpha = ((tm / 0.08).min((1.0 - tm) / 0.08)).clamp(0.0, 1.0);
            if edge_alpha <= 0.02 {
                continue;
            }
            canvas.draw_line(
                Point::new(x0, y0 + 1.4),
                Point::new(x1, y1 + 1.4),
                Color::rgba(0.0, 0.0, 0.0, 0.16 * edge_alpha),
                thick + 1.0,
            );
            canvas.draw_line(
                Point::new(x0, y0),
                Point::new(x1, y1),
                pal.rope.with_alpha(0.95 * edge_alpha),
                thick,
            );
            canvas.draw_line(
                Point::new(x0, y0 - 0.8),
                Point::new(x1, y1 - 0.8),
                pal.rope_hi.with_alpha(0.75 * edge_alpha),
                1.0,
            );
        }
    }

    fn paint_clothespin(&self, canvas: &mut D2DCanvas<'_>, cx: f32, rope_y: f32, pal: ThemePalette, s: f32) {
        let pw = 13.0 * s;
        let ph = 29.0 * s;
        let r = Rect::new(cx - pw * 0.5, rope_y - 9.0 * s, pw, ph);
        // Drop shadow
        canvas.fill_rounded_rect(
            Rect::new(r.x + 1.2, r.y + 2.0, r.width, r.height),
            CornerRadius::uniform(3.5 * s),
            Color::rgba(0.0, 0.0, 0.0, 0.24),
        );
        // Peg body
        canvas.fill_rounded_rect(r, CornerRadius::uniform(3.5 * s), pal.peg_fill);
        canvas.stroke_rounded_rect(r, CornerRadius::uniform(3.5 * s), pal.peg_stroke, 1.1);
        // Center metallic/wooden spring grip groove
        let gy = rope_y + 2.0 * s;
        canvas.draw_line(
            Point::new(r.x + 2.0, gy),
            Point::new(r.right() - 2.0, gy),
            pal.peg_line,
            1.6,
        );
        // Subtle vertical wood/metal highlight
        canvas.draw_line(
            Point::new(r.x + 3.0 * s, r.y + 3.0 * s),
            Point::new(r.x + 3.0 * s, r.bottom() - 3.0 * s),
            Color::WHITE.with_alpha(0.32),
            1.0,
        );
    }

    fn paint_envelope(&self, canvas: &mut D2DCanvas<'_>, r: Rect, rope_y: f32, pal: ThemePalette, s: f32) {
        let lift = if self.hovered_envelope { -3.5 * s } else { 0.0 };
        let er = Rect::new(r.x, r.y + lift, r.width, r.height);
        let cx = er.x + er.width * 0.5;
        let flap_top = er.y + 10.0 * s;
        let body_top = er.y + 32.0 * s;
        let body_h = er.height - 32.0 * s;

        // Soft shadow
        canvas.fill_rounded_rect(
            Rect::new(er.x + 2.0, body_top + 4.0, er.width, body_h),
            CornerRadius::uniform(8.0 * s),
            Color::rgba(0.0, 0.0, 0.0, 0.18),
        );

        // Open triangular back flap (simulated cleanly with rounded top + side lines)
        let back_rect = Rect::new(er.x + 2.0, body_top - 10.0 * s, er.width - 4.0, body_h + 8.0 * s);
        canvas.fill_rounded_rect(back_rect, CornerRadius::uniform(8.0 * s), pal.env_back);
        canvas.draw_line(
            Point::new(er.x + 3.0, body_top),
            Point::new(cx, flap_top),
            pal.env_stroke,
            1.2,
        );
        canvas.draw_line(
            Point::new(er.right() - 3.0, body_top),
            Point::new(cx, flap_top),
            pal.env_stroke,
            1.2,
        );

        // Peeking sticky letter sheet inside the envelope (matching rc_1020..1023!)
        let letter = Rect::new(
            er.x + 12.0 * s,
            er.y + 20.0 * s,
            er.width - 24.0 * s,
            body_h * 0.72,
        );
        canvas.fill_rounded_rect(letter, CornerRadius::uniform(5.0 * s), pal.env_letter);
        canvas.stroke_rounded_rect(
            letter,
            CornerRadius::uniform(5.0 * s),
            pal.env_stroke.with_alpha(0.65),
            0.9,
        );
        // Decorative note lines on the peeking letter
        let line_col = Color::from_hex(0x94A3B8).with_alpha(0.65);
        canvas.draw_line(
            Point::new(letter.x + 9.0 * s, letter.y + 11.0 * s),
            Point::new(letter.right() - 12.0 * s, letter.y + 11.0 * s),
            line_col,
            2.2 * s,
        );
        canvas.draw_line(
            Point::new(letter.x + 9.0 * s, letter.y + 19.0 * s),
            Point::new(letter.right() - 24.0 * s, letter.y + 19.0 * s),
            line_col.with_alpha(0.45),
            2.0 * s,
        );

        // Front envelope pocket + crisp V-fold crease lines
        let front = Rect::new(er.x, body_top + 10.0 * s, er.width, body_h - 10.0 * s);
        canvas.fill_rounded_rect(front, CornerRadius::uniform(8.0 * s), pal.env_front);
        canvas.stroke_rounded_rect(
            front,
            CornerRadius::uniform(8.0 * s),
            if self.hovered_envelope {
                Color::from_hex(0x38BDF8)
            } else {
                pal.env_stroke
            },
            if self.hovered_envelope { 1.6 } else { 1.1 },
        );
        let mid_v = Point::new(cx, body_top + 28.0 * s);
        canvas.draw_line(Point::new(er.x + 4.0, body_top + 11.0 * s), mid_v, pal.env_stroke, 1.0);
        canvas.draw_line(Point::new(er.right() - 4.0, body_top + 11.0 * s), mid_v, pal.env_stroke, 1.0);

        // Clothespin holding the top of the envelope onto the rope!
        self.paint_clothespin(canvas, cx, rope_y + lift * 0.3, pal, s);

        if self.hovered_envelope {
            self.paint_mini_pill(canvas, cx, er.bottom() + 8.0, "新建便签上绳", s);
        }
    }

    fn paint_basket(&self, canvas: &mut D2DCanvas<'_>, r: Rect, rope_y: f32, pal: ThemePalette, theme_idx: u8, total_count: usize, s: f32) {
        let lift = if self.hovered_basket { -3.5 * s } else { 0.0 };
        let br = Rect::new(r.x, r.y + lift, r.width, r.height);
        let cx = br.x + br.width * 0.5;
        let tub_top = br.y + 26.0 * s;
        let tub_h = br.height - 26.0 * s;

        // Curved hanging hook riding over the clothesline rope!
        let hook_rect = Rect::new(cx - 5.0 * s, rope_y - 8.0 * s + lift * 0.3, 10.0 * s, tub_top - rope_y + 12.0 * s);
        canvas.fill_rounded_rect(hook_rect, CornerRadius::uniform(5.0 * s), pal.basket_hook);
        canvas.stroke_rounded_rect(hook_rect, CornerRadius::uniform(5.0 * s), pal.basket_dark, 1.1);

        // Mini stacked colorful screenshot cards peeking inside the basket (matching rc_1020..1023!)
        let mini1 = Rect::new(br.x + 12.0 * s, br.y + 14.0 * s, br.width * 0.44, 34.0 * s);
        canvas.fill_rounded_rect(mini1, CornerRadius::uniform(4.0 * s), Color::WHITE);
        canvas.fill_rounded_rect(
            Rect::new(mini1.x + 2.5, mini1.y + 2.5, mini1.width - 5.0, mini1.height - 5.0),
            CornerRadius::uniform(2.5 * s),
            Color::from_hex(0x38BDF8),
        );
        let mini2 = Rect::new(br.x + br.width * 0.36, br.y + 18.0 * s, br.width * 0.50, 34.0 * s);
        canvas.fill_rounded_rect(mini2, CornerRadius::uniform(4.0 * s), Color::WHITE);
        canvas.fill_rounded_rect(
            Rect::new(mini2.x + 2.5, mini2.y + 2.5, mini2.width - 5.0, mini2.height - 5.0),
            CornerRadius::uniform(2.5 * s),
            Color::from_hex(0xF59E0B),
        );

        // Basket body shadow + themed material
        let tub = Rect::new(br.x + 4.0 * s, tub_top + 6.0 * s, br.width - 8.0 * s, tub_h - 6.0 * s);
        canvas.fill_rounded_rect(
            Rect::new(tub.x + 2.0, tub.y + 4.0, tub.width, tub.height),
            CornerRadius::uniform(12.0 * s),
            Color::rgba(0.0, 0.0, 0.0, 0.22),
        );
        canvas.fill_rounded_rect(tub, CornerRadius::uniform(12.0 * s), pal.basket_main);

        // Theme-specific basket texture matching rc_1020..1023!
        match theme_idx {
            0 => {
                // Silver metallic wire-mesh grid
                let cols = 6;
                for i in 1..cols {
                    let gx = tub.x + tub.width * (i as f32 / cols as f32);
                    canvas.draw_line(
                        Point::new(gx, tub.y + 4.0),
                        Point::new(gx, tub.bottom() - 4.0),
                        pal.basket_dark.with_alpha(0.65),
                        1.4,
                    );
                }
                for i in 1..3 {
                    let gy = tub.y + tub.height * (i as f32 / 3.0);
                    canvas.draw_line(
                        Point::new(tub.x + 4.0, gy),
                        Point::new(tub.right() - 4.0, gy),
                        pal.basket_hi.with_alpha(0.8),
                        1.4,
                    );
                }
            }
            1 => {
                // Cream minimalist basket with vertical pill cutouts
                for i in 0..6 {
                    let sx = tub.x + 12.0 * s + (i as f32) * ((tub.width - 24.0 * s) / 5.5);
                    canvas.fill_rounded_rect(
                        Rect::new(sx, tub.y + tub.height * 0.44, 4.0 * s, tub.height * 0.38),
                        CornerRadius::uniform(2.0 * s),
                        pal.basket_dark.with_alpha(0.75),
                    );
                }
            }
            2 => {
                // Kapok warm woven rattan criss-cross
                for i in 1..4 {
                    let gy = tub.y + tub.height * (i as f32 / 4.0);
                    canvas.draw_line(
                        Point::new(tub.x + 4.0, gy),
                        Point::new(tub.right() - 4.0, gy),
                        pal.basket_dark.with_alpha(0.55),
                        1.8,
                    );
                }
                for i in 1..7 {
                    let gx = tub.x + tub.width * (i as f32 / 7.0);
                    canvas.draw_line(
                        Point::new(gx, tub.y + 5.0),
                        Point::new(gx, tub.bottom() - 5.0),
                        pal.basket_hi.with_alpha(0.55),
                        1.5,
                    );
                }
            }
            _ => {
                // Dark charcoal ribbed slots
                for i in 0..6 {
                    let sx = tub.x + 11.0 * s + (i as f32) * ((tub.width - 22.0 * s) / 5.5);
                    canvas.fill_rounded_rect(
                        Rect::new(sx, tub.y + tub.height * 0.34, 4.0 * s, tub.height * 0.44),
                        CornerRadius::uniform(2.0 * s),
                        pal.basket_dark,
                    );
                }
            }
        }

        // Top rim highlight bar
        let rim = Rect::new(br.x, tub_top + 2.0 * s, br.width, 9.0 * s);
        canvas.fill_rounded_rect(rim, CornerRadius::uniform(4.5 * s), pal.basket_hi);
        canvas.stroke_rounded_rect(
            rim,
            CornerRadius::uniform(4.5 * s),
            if self.hovered_basket {
                Color::from_hex(0x38BDF8)
            } else {
                pal.basket_dark
            },
            if self.hovered_basket { 1.6 } else { 1.1 },
        );

        // Live item count badge on top-right corner of basket
        if total_count > 0 {
            let label = if total_count > 99 {
                "99+".to_string()
            } else {
                total_count.to_string()
            };
            let badge = Rect::new(br.right() - 22.0 * s, tub_top - 4.0 * s, 22.0 * s, 16.0 * s);
            canvas.fill_rounded_rect(badge, CornerRadius::uniform(8.0 * s), Color::from_hex(0x2563EB));
            canvas.draw_text(
                &label,
                badge,
                &TextStyle {
                    font_family: "Segoe UI".into(),
                    font_size: 10.0 * s,
                    weight: FontWeight::Bold,
                    color: Color::WHITE,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        }

        if self.hovered_basket {
            self.paint_mini_pill(canvas, cx, br.bottom() + 8.0, "打开收纳篮 (历史/剪贴板)", s);
        }
    }

    fn paint_card(
        &self,
        canvas: &mut D2DCanvas<'_>,
        item: &RackItem,
        thumb: Option<&ScreenshotImage>,
        r: Rect,
        rope_y: f32,
        pal: ThemePalette,
        is_hovered: bool,
        draw_peg: bool,
        s: f32,
    ) {
        let cx = r.x + r.width * 0.5;
        let radius = 7.0 * s;

        // Soft ambient + elevation drop shadow
        canvas.fill_rounded_rect(
            Rect::new(r.x + 1.5, r.y + if is_hovered { 6.0 } else { 3.5 }, r.width, r.height),
            CornerRadius::uniform(radius),
            Color::rgba(0.0, 0.0, 0.0, if is_hovered { 0.30 } else { 0.20 }),
        );

        match item.kind {
            RackCardKind::Image => {
                canvas.fill_rounded_rect(r, CornerRadius::uniform(radius), pal.card_frame);
                let pad = 4.0 * s;
                let inner = Rect::new(
                    r.x + pad,
                    r.y + pad,
                    (r.width - pad * 2.0).max(4.0),
                    (r.height - pad * 2.0).max(4.0),
                );
                if let Some(img) = thumb {
                    canvas.draw_image_bgra(&img.bgra, img.width, img.height, inner, 1.0);
                } else {
                    canvas.fill_rounded_rect(inner, CornerRadius::uniform(4.0 * s), pal.card_bg);
                }
                if !item.caption.trim().is_empty() {
                    let cap_h = 20.0 * s;
                    let cap = Rect::new(inner.x, inner.bottom() - cap_h, inner.width, cap_h);
                    canvas.fill_rect(cap, Color::rgba(0.05, 0.08, 0.14, 0.78));
                    canvas.draw_text(
                        &item.caption,
                        Rect::new(cap.x + 5.0, cap.y + 2.0, cap.width - 10.0, cap.height - 4.0),
                        &TextStyle {
                            font_family: "Microsoft YaHei UI".into(),
                            font_size: 10.5 * s,
                            color: Color::WHITE,
                            ..Default::default()
                        },
                    );
                }
                canvas.stroke_rounded_rect(
                    r,
                    CornerRadius::uniform(radius),
                    if is_hovered {
                        Color::from_hex(0x38BDF8)
                    } else {
                        pal.card_border
                    },
                    if is_hovered { 1.8 } else { 1.0 },
                );
            }
            RackCardKind::Note => {
                let ci = (item.note_color as usize) % NOTE_PASTEL_BG.len();
                let bg = Color::from_hex(NOTE_PASTEL_BG[ci]);
                let accent = Color::from_hex(NOTE_PASTEL_BORDER[ci]);
                canvas.fill_rounded_rect(r, CornerRadius::uniform(radius), bg);
                // Top colored sticky-note header strip
                canvas.fill_rounded_rect(
                    Rect::new(r.x, r.y, r.width, 6.0 * s),
                    CornerRadius::uniform(3.0 * s),
                    accent.with_alpha(0.75),
                );
                canvas.draw_text(
                    &item.text,
                    Rect::new(
                        r.x + 10.0 * s,
                        r.y + 14.0 * s,
                        r.width - 20.0 * s,
                        r.height - 22.0 * s,
                    ),
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 12.0 * s,
                        weight: FontWeight::Medium,
                        color: Color::from_hex(0x1E293B),
                        top_aligned: true,
                        ..Default::default()
                    },
                );
                canvas.stroke_rounded_rect(
                    r,
                    CornerRadius::uniform(radius),
                    if is_hovered {
                        Color::from_hex(0x38BDF8)
                    } else {
                        accent.with_alpha(0.65)
                    },
                    if is_hovered { 1.8 } else { 1.1 },
                );
            }
            RackCardKind::Text => {
                canvas.fill_rounded_rect(r, CornerRadius::uniform(radius), pal.card_bg);
                if let Some(hex) = item.hex_color {
                    let sw = Rect::new(r.x + 10.0 * s, r.y + 14.0 * s, r.width - 20.0 * s, 44.0 * s);
                    canvas.fill_rounded_rect(sw, CornerRadius::uniform(6.0 * s), Color::from_hex(hex));
                    canvas.draw_text(
                        item.text.trim(),
                        Rect::new(r.x + 10.0 * s, sw.bottom() + 8.0 * s, r.width - 20.0 * s, 22.0 * s),
                        &TextStyle {
                            font_family: "Consolas".into(),
                            font_size: 12.0 * s,
                            weight: FontWeight::Bold,
                            color: pal.card_fg,
                            align: TextAlign::Center,
                            ..Default::default()
                        },
                    );
                } else {
                    canvas.draw_text(
                        &item.text,
                        Rect::new(
                            r.x + 10.0 * s,
                            r.y + 14.0 * s,
                            r.width - 20.0 * s,
                            r.height - 22.0 * s,
                        ),
                        &TextStyle {
                            font_family: "Microsoft YaHei UI".into(),
                            font_size: 11.5 * s,
                            color: pal.card_fg,
                            top_aligned: true,
                            ..Default::default()
                        },
                    );
                }
                canvas.stroke_rounded_rect(
                    r,
                    CornerRadius::uniform(radius),
                    if is_hovered {
                        Color::from_hex(0x38BDF8)
                    } else {
                        pal.card_border
                    },
                    if is_hovered { 1.8 } else { 1.0 },
                );
            }
        }

        if draw_peg {
            self.paint_clothespin(canvas, cx, rope_y, pal, s);
        }

        // Sleek floating hover quick-action badges (top-right ✕ remove, bottom-right Pin/Edit)
        if is_hovered && draw_peg && self.dragging_card.is_none() && self.editor.is_none() {
            let (btn_rm, btn_act) = self.card_quick_buttons(r, s);
            let rm_hov = self.cursor_pos.is_some_and(|p| btn_rm.contains(p));
            let act_hov = self.cursor_pos.is_some_and(|p| btn_act.contains(p));

            // Remove badge (×)
            let rm_c = Point::new(btn_rm.x + btn_rm.width * 0.5, btn_rm.y + btn_rm.height * 0.5);
            canvas.fill_circle(
                rm_c,
                btn_rm.width * 0.5,
                if rm_hov {
                    Color::from_hex(0xEF4444).with_alpha(0.96)
                } else {
                    Color::from_hex(0x0F172A).with_alpha(0.76)
                },
            );
            canvas.stroke_circle(rm_c, btn_rm.width * 0.5, Color::WHITE.with_alpha(0.28), 0.9);
            let d = btn_rm.width * 0.21;
            canvas.draw_line(
                Point::new(rm_c.x - d, rm_c.y - d),
                Point::new(rm_c.x + d, rm_c.y + d),
                Color::WHITE,
                1.5,
            );
            canvas.draw_line(
                Point::new(rm_c.x + d, rm_c.y - d),
                Point::new(rm_c.x - d, rm_c.y + d),
                Color::WHITE,
                1.5,
            );

            // Pin (image) / Edit (note or text) badge
            let act_c = Point::new(btn_act.x + btn_act.width * 0.5, btn_act.y + btn_act.height * 0.5);
            canvas.fill_circle(
                act_c,
                btn_act.width * 0.5,
                if act_hov {
                    Color::from_hex(0x0284C7).with_alpha(0.96)
                } else {
                    Color::from_hex(0x0F172A).with_alpha(0.76)
                },
            );
            canvas.stroke_circle(act_c, btn_act.width * 0.5, Color::WHITE.with_alpha(0.28), 0.9);
            let glyph = if item.kind == RackCardKind::Image { "钉" } else { "改" };
            canvas.draw_text(
                glyph,
                btn_act,
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: (9.2 * s).clamp(8.5, 10.5),
                    weight: FontWeight::Bold,
                    color: Color::WHITE,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        }
    }

    fn paint_mini_pill(&self, canvas: &mut D2DCanvas<'_>, cx: f32, top_y: f32, text: &str, s: f32) {
        let style = TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.0 * s.clamp(0.85, 1.1),
            weight: FontWeight::Medium,
            color: Color::WHITE,
            align: TextAlign::Center,
            ..Default::default()
        };
        let m = canvas.measure_text(text, 240.0, &style);
        let pw = (m.width + 18.0).max(70.0 * s);
        let ph = 22.0 * s.clamp(0.9, 1.1);
        let rect = Rect::new(cx - pw * 0.5, top_y, pw, ph);
        canvas.fill_rounded_rect(
            rect,
            CornerRadius::uniform(ph * 0.5),
            Color::rgba(0.10, 0.12, 0.15, 0.84),
        );
        canvas.stroke_rounded_rect(
            rect,
            CornerRadius::uniform(ph * 0.5),
            Color::rgba(1.0, 1.0, 1.0, 0.18),
            0.8,
        );
        canvas.draw_text(text, rect, &style);
    }

    fn paint_hover_preview(
        &self,
        canvas: &mut D2DCanvas<'_>,
        slot: CardSlot,
        item: &RackItem,
        thumb: Option<&ScreenshotImage>,
        size: Size,
    ) {
        let pop_w = 292.0f32;
        let pop_h = if item.kind == RackCardKind::Image { 208.0 } else { 140.0 };
        if size.height < pop_h + 48.0 {
            return;
        }
        let px = (slot.rect.x + (slot.rect.width - pop_w) * 0.5)
            .clamp(12.0, (size.width - pop_w - 12.0).max(12.0));
        let py = (slot.rect.bottom() + 14.0).min((size.height - pop_h - 8.0).max(8.0));
        let pop = Rect::new(px, py, pop_w, pop_h);

        // Soft layered ambient shadow
        canvas.fill_rounded_rect(
            Rect::new(pop.x + 1.0, pop.y + 8.0, pop.width, pop.height),
            CornerRadius::uniform(13.0),
            Color::rgba(0.0, 0.0, 0.0, 0.34),
        );
        canvas.fill_rounded_rect(
            pop,
            CornerRadius::uniform(12.0),
            Color::from_hex(0x0F172A).with_alpha(0.96),
        );
        canvas.stroke_rounded_rect(
            pop,
            CornerRadius::uniform(12.0),
            Color::from_hex(0x38BDF8).with_alpha(0.55),
            1.1,
        );

        // Top accent badge strip
        let (kind_tag, badge_col) = match item.kind {
            RackCardKind::Image => (
                format!("截图 · {}×{}", item.width, item.height),
                Color::from_hex(0x0284C7),
            ),
            RackCardKind::Note => ("便利贴".into(), Color::from_hex(0xD97706)),
            RackCardKind::Text if item.hex_color.is_some() => ("色值卡片".into(), Color::from_hex(0x7C3AED)),
            RackCardKind::Text => ("文本卡片".into(), Color::from_hex(0x059669)),
        };
        let tag_r = Rect::new(pop.x + 10.0, pop.y + 8.0, 124.0, 19.0);
        canvas.fill_rounded_rect(tag_r, CornerRadius::uniform(5.0), badge_col.with_alpha(0.24));
        canvas.draw_text(
            &kind_tag,
            tag_r,
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 10.2,
                weight: FontWeight::SemiBold,
                color: Color::from_hex(0xE0F2FE),
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        canvas.draw_text(
            "单击复制 · 右键菜单",
            Rect::new(tag_r.right() + 6.0, pop.y + 8.0, pop.right() - tag_r.right() - 16.0, 19.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 10.0,
                color: Color::from_hex(0x94A3B8),
                align: TextAlign::Trailing,
                ..Default::default()
            },
        );

        if item.kind == RackCardKind::Image {
            let img_box = Rect::new(pop.x + 10.0, pop.y + 33.0, pop.width - 20.0, 136.0);
            canvas.fill_rounded_rect(img_box, CornerRadius::uniform(8.0), Color::from_hex(0x020617));
            if let Some(img) = thumb {
                let sc = (img_box.width / img.width.max(1) as f32)
                    .min(img_box.height / img.height.max(1) as f32);
                let dw = img.width as f32 * sc;
                let dh = img.height as f32 * sc;
                canvas.draw_image_bgra(
                    &img.bgra,
                    img.width,
                    img.height,
                    Rect::new(
                        img_box.x + (img_box.width - dw) * 0.5,
                        img_box.y + (img_box.height - dh) * 0.5,
                        dw,
                        dh,
                    ),
                    1.0,
                );
            }
            let footer_txt = if item.caption.trim().is_empty() {
                "双击或向下拖出置顶贴图 · 横向拖住排序".to_string()
            } else {
                format!("用途：{}", item.caption.trim())
            };
            canvas.draw_text(
                &footer_txt,
                Rect::new(pop.x + 12.0, img_box.bottom() + 9.0, pop.width - 24.0, 20.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.2,
                    weight: if item.caption.trim().is_empty() {
                        FontWeight::Regular
                    } else {
                        FontWeight::SemiBold
                    },
                    color: if item.caption.trim().is_empty() {
                        Color::from_hex(0xCBD5E1)
                    } else {
                        Color::WHITE
                    },
                    ..Default::default()
                },
            );
        } else {
            let body = Rect::new(pop.x + 12.0, pop.y + 34.0, pop.width - 24.0, 76.0);
            canvas.draw_text(
                &item.text,
                body,
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 12.0,
                    color: Color::WHITE,
                    top_aligned: true,
                    ..Default::default()
                },
            );
            canvas.draw_text(
                "双击或点「改」编辑 · 横向拖住排序",
                Rect::new(pop.x + 12.0, pop.bottom() - 23.0, pop.width - 24.0, 17.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 10.2,
                    color: Color::from_hex(0x94A3B8),
                    ..Default::default()
                },
            );
        }
    }

    fn editor_box_rect(&self, size: Size) -> Option<Rect> {
        let ed = self.editor.as_ref()?;
        let w = 344.0f32.min((size.width - 32.0).max(240.0));
        let h = 152.0;
        let x = match ed {
            EditorMode::NewNote { .. } => 28.0f32.min((size.width - w - 16.0).max(8.0)),
            EditorMode::EditCaption { anchor_x, .. } => {
                (*anchor_x - w * 0.5).clamp(16.0, (size.width - w - 16.0).max(16.0))
            }
        };
        let y = 148.0f32.min((size.height - h - 8.0).max(8.0));
        Some(Rect::new(x, y, w, h))
    }

    fn editor_subrects(&self, box_r: Rect) -> (Rect, Rect, Rect) {
        let input_r = Rect::new(box_r.x + 14.0, box_r.y + 40.0, box_r.width - 28.0, 62.0);
        let btn_save = Rect::new(box_r.right() - 14.0 - 72.0, box_r.bottom() - 36.0, 72.0, 26.0);
        let btn_cancel = Rect::new(btn_save.x - 8.0 - 54.0, box_r.bottom() - 36.0, 54.0, 26.0);
        (input_r, btn_cancel, btn_save)
    }

    fn clear_hover_state(&mut self) {
        self.hovered_card = None;
        self.hover_card_since = None;
        self.hover_preview_shown = false;
    }

    fn update_canvas_height(&mut self) {
        let want_tall = self.editor.is_some()
            || self.hover_preview_shown
            || self.dragging_card.is_some();
        if want_tall != self.tall_canvas {
            self.tall_canvas = want_tall;
            self.ctrl.borrow_mut().tall_canvas = want_tall;
            (self.on_action)(RackHostAction::SetTallCanvas(want_tall));
        }
    }

    fn cancel_drag(&mut self) {
        let had_capture = self.press_card.is_some() || self.dragging_card.is_some();
        self.press_card = None;
        self.dragging_card = None;
        self.drag_insert_idx = None;
        self.drag_pull_down = false;
        if had_capture {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        self.update_canvas_height();
    }

    fn clear_card_transient_indices(&mut self) {
        self.hovered_card = None;
        self.hover_card_since = None;
        self.hover_preview_shown = false;
        self.last_click_card = None;
        self.last_click_time = None;
        let mut c = self.ctrl.borrow_mut();
        c.copied_toast_idx = None;
        c.copied_toast_until = None;
        drop(c);
        self.update_canvas_height();
    }

    fn start_anim_timer(&self) {
        let raw = *self.hwnd_raw.borrow();
        if raw != 0 {
            unsafe {
                let _ = SetTimer(
                    Some(HWND(raw as *mut std::ffi::c_void)),
                    TIMER_RACK_ANIM,
                    16,
                    None,
                );
            }
        }
    }

    fn reset_transient_state_on_hide(&mut self) {
        self.editor = None;
        self.blur_after_typing();
        self.cancel_drag();
        self.cursor_pos = None;
        self.hovered_card = None;
        self.hover_card_since = None;
        self.hover_preview_shown = false;
        self.hovered_envelope = false;
        self.hovered_basket = false;
        self.hovered_collapse = false;
        self.hovered_theme_btn = false;
        self.update_canvas_height();
        let raw = *self.hwnd_raw.borrow();
        if raw != 0 {
            let hwnd = HWND(raw as *mut std::ffi::c_void);
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_RACK_ANIM);
                let _ = KillTimer(Some(hwnd), TIMER_RACK_CARET);
            }
        }
    }

    fn commit_editor(&mut self) {
        let Some(ed) = self.editor.take() else {
            return;
        };
        self.blur_after_typing();
        match ed {
            EditorMode::NewNote { color_idx, text } => {
                if !text.trim().is_empty() {
                    let mut c = self.ctrl.borrow_mut();
                    if let Some(idx) = c.store.add_note(text, color_idx) {
                        let id = c.store.items()[idx].id;
                        c.entrance_item_id = Some(id);
                        c.entrance_started = Some(Instant::now());
                        c.scroll_x = 1_000_000.0;
                    }
                    drop(c);
                    self.start_anim_timer();
                    (self.on_action)(RackHostAction::Toast("便签已上绳".into()));
                }
            }
            EditorMode::EditCaption { item_id, text, .. } => {
                self.ctrl.borrow_mut().store.set_caption(item_id, text);
            }
        }
        self.clear_hover_state();
        self.update_canvas_height();
    }

    fn copy_card_at(&mut self, idx: usize) {
        let mut trigger_toast = false;
        let bg_copy: Option<(Option<PathBuf>, Option<PathBuf>)> = {
            let c = self.ctrl.borrow();
            let Some(item) = c.store.items().get(idx) else {
                return;
            };
            match item.kind {
                RackCardKind::Image => {
                    let full_path = c.store.full_path(item);
                    let thumb_path = item
                        .thumb_file
                        .as_ref()
                        .map(|tf| c.store.base_dir().join("thumbs").join(tf));
                    if full_path.is_some() || thumb_path.is_some() {
                        trigger_toast = true;
                        Some((full_path, thumb_path))
                    } else {
                        None
                    }
                }
                RackCardKind::Note | RackCardKind::Text => {
                    trigger_toast = set_clipboard_text(&item.text).is_ok();
                    None
                }
            }
        };
        if let Some((full_path, thumb_path)) = bg_copy {
            std::thread::spawn(move || {
                let img = full_path
                    .and_then(|p| ScreenshotImage::load_png(&p).ok())
                    .or_else(|| thumb_path.and_then(|p| ScreenshotImage::load_png(&p).ok()));
                if let Some(img) = img {
                    let _ = copy_bgra_to_clipboard(img.width, img.height, &img.bgra);
                }
            });
        }
        if trigger_toast {
            let mut c = self.ctrl.borrow_mut();
            c.copied_toast_idx = Some(idx);
            c.copied_toast_until = Some(Instant::now() + Duration::from_millis(1200));
            drop(c);
            let raw = *self.hwnd_raw.borrow();
            if raw != 0 {
                unsafe {
                    let _ = SetTimer(
                        Some(HWND(raw as *mut std::ffi::c_void)),
                        TIMER_RACK_ANIM,
                        16,
                        None,
                    );
                }
            }
        }
    }

    fn pin_card_at(&mut self, idx: usize, screen_x: i32, screen_y: i32) {
        let paths = {
            let c = self.ctrl.borrow();
            let Some(item) = c.store.items().get(idx) else {
                return;
            };
            if item.kind != RackCardKind::Image {
                return;
            }
            let full_path = c.store.full_path(item);
            let thumb_path = item
                .thumb_file
                .as_ref()
                .map(|tf| c.store.base_dir().join("thumbs").join(tf));
            (full_path, thumb_path)
        };
        (self.on_action)(RackHostAction::PinFromDisk {
            full_path: paths.0,
            thumb_path: paths.1,
            screen_x,
            screen_y,
        });
    }

    fn save_card_at(&mut self, idx: usize) {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let dir = std::env::var_os("USERPROFILE")
            .map(|p| PathBuf::from(p).join("Pictures").join("Aitiy-RS"))
            .unwrap_or_else(|| PathBuf::from("."));

        enum SavePlan {
            Image {
                full_path: Option<PathBuf>,
                thumb_path: Option<PathBuf>,
                dst: PathBuf,
            },
            Text {
                text: String,
                dst: PathBuf,
            },
        }
        let plan = {
            let c = self.ctrl.borrow();
            let Some(item) = c.store.items().get(idx) else {
                return;
            };
            match item.kind {
                RackCardKind::Image => SavePlan::Image {
                    full_path: c.store.full_path(item),
                    thumb_path: item
                        .thumb_file
                        .as_ref()
                        .map(|tf| c.store.base_dir().join("thumbs").join(tf)),
                    dst: dir.join(format!("Aitiy_Rack_{ts}.png")),
                },
                RackCardKind::Note | RackCardKind::Text => SavePlan::Text {
                    text: item.text.clone(),
                    dst: dir.join(format!("Aitiy_Note_{ts}.txt")),
                },
            }
        };
        match plan {
            SavePlan::Image {
                full_path,
                thumb_path,
                dst,
            } => {
                (self.on_action)(RackHostAction::SaveImageCopy {
                    full_path,
                    thumb_path,
                    dst,
                });
            }
            SavePlan::Text { text, dst } => {
                let _ = std::fs::create_dir_all(&dir);
                let msg = match std::fs::write(&dst, &text) {
                    Ok(()) => format!(
                        "已保存: {}",
                        dst.file_name().unwrap_or_default().to_string_lossy()
                    ),
                    Err(e) => format!("保存失败: {e}"),
                };
                (self.on_action)(RackHostAction::Toast(msg));
            }
        }
    }

    fn focus_for_typing(&mut self) {
        self.clear_hover_state();
        self.ctrl.borrow_mut().hover_leave_at = None;
        self.caret_epoch = Instant::now();
        self.update_canvas_height();
        let raw = *self.hwnd_raw.borrow();
        if raw != 0 {
            let hwnd = HWND(raw as *mut std::ffi::c_void);
            unsafe {
                // Temporarily allow activation so Windows routes keyboard & Chinese IME into the editor!
                let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
                if (ex & (WS_EX_NOACTIVATE.0 as i32)) != 0 {
                    let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, ex & !(WS_EX_NOACTIVATE.0 as i32));
                }
                let _ = SetForegroundWindow(hwnd);
                let _ = SetFocus(Some(hwnd));
                let _ = SetTimer(Some(hwnd), TIMER_RACK_CARET, 530, None);
            }
        }
    }

    fn blur_after_typing(&self) {
        let raw = *self.hwnd_raw.borrow();
        if raw != 0 {
            let hwnd = HWND(raw as *mut std::ffi::c_void);
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_RACK_CARET);
                let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
                if (ex & (WS_EX_NOACTIVATE.0 as i32)) == 0 {
                    let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, ex | (WS_EX_NOACTIVATE.0 as i32));
                }
            }
        }
    }
}

impl WindowDelegate for RackWindowDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, _dpi_scale: f32) {
        canvas.clear(Color::TRANSPARENT);
        let layout = self.compute_layout(size);
        let (s, theme_idx, total_count, copied_idx, copied_active) = {
            let mut c = self.ctrl.borrow_mut();
            c.scroll_x = c.scroll_x.clamp(0.0, layout.max_scroll);
            let active_toast = c
                .copied_toast_until
                .is_some_and(|u| Instant::now() < u);
            (
                c.scale(),
                c.config.theme,
                c.store.items().len(),
                c.copied_toast_idx,
                active_toast,
            )
        };
        let pal = theme_palette(theme_idx);

        // 0. Subtle atmospheric top scrim for crisp visual separation on any wallpaper/window
        self.paint_top_scrim(canvas, size.width, theme_idx, layout.slide_ease, s);

        // 1. Gently sagging clothesline rope across screen top
        self.paint_rope(canvas, size.width, layout.rope_y_left, layout.rope_sag, pal, s);

        // 2. Left Envelope fixture (快速新建便签)
        if let Some(er) = layout.envelope_rect {
            let ry = self.rope_y_at(er.x + er.width * 0.5, size.width, layout.rope_y_left, layout.rope_sag);
            self.paint_envelope(canvas, er, ry, pal, s);
        }

        // 3. Right Basket fixture (收纳篮：历史与剪贴板)
        if let Some(br) = layout.basket_rect {
            let ry = self.rope_y_at(br.x + br.width * 0.5, size.width, layout.rope_y_left, layout.rope_sag);
            self.paint_basket(canvas, br, ry, pal, theme_idx, total_count, s);
        }

        // 4. Cards hanging along the clothesline
        canvas.push_clip_rect(layout.cards_clip);
        {
            let c = self.ctrl.borrow();
            if c.store.items().is_empty() {
                let empty_y = layout.rope_y_left + layout.rope_sag + 28.0 * s;
                let pill = Rect::new((size.width - 420.0) * 0.5, empty_y, 420.0, 34.0);
                canvas.fill_rounded_rect(
                    Rect::new(pill.x + 1.0, pill.y + 4.0, pill.width, pill.height),
                    CornerRadius::uniform(17.0),
                    Color::rgba(0.0, 0.0, 0.0, 0.25),
                );
                canvas.fill_rounded_rect(
                    pill,
                    CornerRadius::uniform(17.0),
                    Color::from_hex(0x0F172A).with_alpha(0.84),
                );
                canvas.stroke_rounded_rect(
                    pill,
                    CornerRadius::uniform(17.0),
                    Color::WHITE.with_alpha(0.16),
                    1.0,
                );
                canvas.draw_text(
                    "悬浮晾衣架 · 截图后自动上绳 · 也可写便签",
                    Rect::new(pill.x + 16.0, pill.y, 296.0, pill.height),
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 11.5,
                        color: Color::from_hex(0xE2E8F0),
                        ..Default::default()
                    },
                );
                if let Some(btn_note) = layout.empty_new_note_rect {
                    let hov = self.cursor_pos.is_some_and(|p| btn_note.contains(p));
                    canvas.fill_rounded_rect(
                        btn_note,
                        CornerRadius::uniform(12.0),
                        if hov {
                            Color::from_hex(0x0369A1)
                        } else {
                            Color::from_hex(0x0284C7)
                        },
                    );
                    canvas.draw_text(
                        "+ 写一张便签",
                        btn_note,
                        &TextStyle {
                            font_family: "Microsoft YaHei UI".into(),
                            font_size: 10.6,
                            weight: FontWeight::SemiBold,
                            color: Color::WHITE,
                            align: TextAlign::Center,
                            ..Default::default()
                        },
                    );
                }
            } else {
                // Glowing cyan drop-slot insertion marker during horizontal drag reorder!
                if let (Some(_drag_idx), Some(ins_idx)) = (self.dragging_card, self.drag_insert_idx) {
                    if !self.drag_pull_down && !layout.slots.is_empty() {
                        let ix = if ins_idx == 0 {
                            layout.slots[0].rect.x - 10.0 * s
                        } else if ins_idx >= layout.slots.len() {
                            layout
                                .slots
                                .last()
                                .map(|sl| sl.rect.right() + 10.0 * s)
                                .unwrap_or(10.0 * s)
                        } else {
                            let prev = &layout.slots[ins_idx - 1];
                            let next = &layout.slots[ins_idx];
                            (prev.rect.right() + next.rect.x) * 0.5
                        };
                        let ry = self.rope_y_at(ix, size.width, layout.rope_y_left, layout.rope_sag);
                        canvas.draw_line(
                            Point::new(ix, ry + 6.0 * s),
                            Point::new(ix, ry + 114.0 * s),
                            Color::from_hex(0x38BDF8).with_alpha(0.32),
                            7.0,
                        );
                        canvas.draw_line(
                            Point::new(ix, ry + 6.0 * s),
                            Point::new(ix, ry + 114.0 * s),
                            Color::from_hex(0x38BDF8),
                            2.4,
                        );
                        canvas.fill_circle(Point::new(ix, ry + 6.0 * s), 4.5, Color::from_hex(0x38BDF8));
                        canvas.fill_circle(Point::new(ix, ry + 6.0 * s), 2.0, Color::WHITE);
                    }
                }
                // Lazily decode thumbnails only for cards currently visible in the viewport.
                let visible_ids: Vec<u64> = layout
                    .slots
                    .iter()
                    .filter(|slot| {
                        self.dragging_card == Some(slot.idx)
                            || (slot.rect.right() >= layout.cards_clip.x - 20.0
                                && slot.rect.x <= layout.cards_clip.right() + 20.0)
                    })
                    .filter_map(|slot| c.store.items().get(slot.idx).map(|it| it.id))
                    .collect();
                drop(c);
                {
                    let mut cm = self.ctrl.borrow_mut();
                    for id in visible_ids {
                        let _ = cm.store.ensure_thumb(id);
                    }
                }
                let c = self.ctrl.borrow();
                for slot in &layout.slots {
                    if self.dragging_card == Some(slot.idx) {
                        continue; // Drawn floating on top after clip
                    }
                    if slot.rect.right() < layout.cards_clip.x - 20.0
                        || slot.rect.x > layout.cards_clip.right() + 20.0
                    {
                        continue;
                    }
                    if let Some(item) = c.store.items().get(slot.idx) {
                        let thumb = c.store.thumb(item.id);
                        let is_hov = self.hovered_card == Some(slot.idx);
                        let mut paint_rect = slot.rect;
                        if is_hov && self.dragging_card.is_none() {
                            paint_rect.y -= 4.0 * s;
                        }
                        self.paint_card(
                            canvas,
                            item,
                            thumb,
                            paint_rect,
                            slot.rope_y,
                            pal,
                            is_hov,
                            true,
                            s,
                        );
                    }
                }
            }
        }
        canvas.pop_clip();

        // 4b. Floating left/right pagination chevrons when cards overflow horizontally
        for (rect_opt, glyph) in [
            (layout.scroll_left_rect, "‹"),
            (layout.scroll_right_rect, "›"),
        ] {
            if let Some(sr) = rect_opt {
                let hov = self.cursor_pos.is_some_and(|p| sr.contains(p));
                let ctr = Point::new(sr.x + sr.width * 0.5, sr.y + sr.height * 0.5);
                canvas.fill_circle(
                    ctr,
                    sr.width * 0.5,
                    if hov {
                        Color::from_hex(0x0284C7).with_alpha(0.95)
                    } else {
                        Color::from_hex(0x0F172A).with_alpha(0.76)
                    },
                );
                canvas.stroke_circle(ctr, sr.width * 0.5, Color::WHITE.with_alpha(0.28), 1.0);
                canvas.draw_text(
                    glyph,
                    Rect::new(sr.x, sr.y - 2.0, sr.width, sr.height),
                    &TextStyle {
                        font_family: "Segoe UI".into(),
                        font_size: 16.0,
                        weight: FontWeight::Bold,
                        color: Color::WHITE,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            }
        }

        // 5. Floating dragged card (either horizontal reorder OR pull-down-to-pin!)
        if let Some(drag_idx) = self.dragging_card {
            let c = self.ctrl.borrow();
            if let Some(item) = c.store.items().get(drag_idx) {
                let (w, h) = self.card_dims(item, s);
                let dr = Rect::new(self.drag_pos.x - w * 0.5, self.drag_pos.y - h * 0.4, w, h);
                let thumb = c.store.thumb(item.id);
                self.paint_card(canvas, item, thumb, dr, dr.y - 10.0, pal, true, false, s);
                if self.drag_pull_down && item.kind == RackCardKind::Image {
                    self.paint_mini_pill(canvas, dr.x + dr.width * 0.5, dr.bottom() + 8.0, "松手置顶贴图到桌面", s);
                } else {
                    self.paint_mini_pill(canvas, dr.x + dr.width * 0.5, dr.bottom() + 8.0, "松手落位排序", s);
                }
            }
        }

        // 6. Exact SnowAir "复制成功" floating pill right beneath clicked card (FUN_180060980!)
        if copied_active {
            if let Some(ci) = copied_idx {
                if let Some(slot) = layout.slots.get(ci) {
                    self.paint_mini_pill(
                        canvas,
                        slot.rect.x + slot.rect.width * 0.5,
                        slot.rect.bottom() + 10.0 * s,
                        "复制成功",
                        s,
                    );
                }
            }
        }

        // 7. Hover enlarged preview popover (appears after 260ms gentle dwell so sweeping doesn't flicker)
        let hover_dwelled = self
            .hover_card_since
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(260));
        if hover_dwelled && self.dragging_card.is_none() && self.editor.is_none() && !self.in_context_menu {
            if let Some(hi) = self.hovered_card {
                let is_toast_here = copied_active && copied_idx == Some(hi);
                if !is_toast_here {
                    if let Some(&slot) = layout.slots.get(hi) {
                        let c = self.ctrl.borrow();
                        if let Some(item) = c.store.items().get(hi) {
                            let thumb = c.store.thumb(item.id);
                            self.paint_hover_preview(canvas, slot, item, thumb, size);
                        }
                    }
                }
            }
        }

        // 8. Upgraded modern Inline Note / Caption Editor popover
        if let Some(box_r) = self.editor_box_rect(size) {
            if let Some(ref ed) = self.editor {
                let (title, submit_lbl, body_txt, color_opt, accent_hex) = match ed {
                    EditorMode::NewNote { color_idx, text } => (
                        "新建便签上绳",
                        "上绳",
                        text.as_str(),
                        Some(*color_idx),
                        NOTE_PASTEL_BORDER[(*color_idx as usize) % NOTE_PASTEL_BORDER.len()],
                    ),
                    EditorMode::EditCaption { text, .. } => (
                        "给这张卡片写一句用途",
                        "保存",
                        text.as_str(),
                        None,
                        0x38BDF8,
                    ),
                };
                let accent = Color::from_hex(accent_hex);

                // Layered floating drop shadow
                canvas.fill_rounded_rect(
                    Rect::new(box_r.x + 1.0, box_r.y + 8.0, box_r.width, box_r.height),
                    CornerRadius::uniform(13.0),
                    Color::rgba(0.0, 0.0, 0.0, 0.38),
                );
                canvas.fill_rounded_rect(
                    box_r,
                    CornerRadius::uniform(12.0),
                    Color::from_hex(0x0F172A).with_alpha(0.97),
                );
                // Top colored accent strip matching chosen sticky-note color
                canvas.fill_rounded_rect(
                    Rect::new(box_r.x + 1.0, box_r.y + 1.0, box_r.width - 2.0, 4.0),
                    CornerRadius::uniform(2.0),
                    accent,
                );
                canvas.stroke_rounded_rect(
                    box_r,
                    CornerRadius::uniform(12.0),
                    accent.with_alpha(0.7),
                    1.2,
                );

                // Header title + 4 pastel color swatches
                canvas.draw_text(
                    title,
                    Rect::new(box_r.x + 14.0, box_r.y + 11.0, 190.0, 22.0),
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 12.5,
                        weight: FontWeight::Bold,
                        color: Color::WHITE,
                        ..Default::default()
                    },
                );
                if let Some(sel_ci) = color_opt {
                    for (i, hex) in NOTE_PASTEL_BG.iter().enumerate() {
                        let cx = box_r.right() - 88.0 + i as f32 * 22.0;
                        let cy = box_r.y + 22.0;
                        canvas.fill_circle(Point::new(cx, cy), 7.2, Color::from_hex(*hex));
                        if sel_ci == i as u8 {
                            canvas.stroke_circle(Point::new(cx, cy), 9.4, Color::WHITE, 1.5);
                            canvas.fill_circle(Point::new(cx, cy), 2.3, Color::from_hex(0x0F172A));
                        }
                    }
                }

                let (input_r, btn_cancel, btn_save) = self.editor_subrects(box_r);
                canvas.fill_rounded_rect(
                    input_r,
                    CornerRadius::uniform(8.0),
                    Color::from_hex(0x1E293B),
                );
                canvas.stroke_rounded_rect(
                    input_r,
                    CornerRadius::uniform(8.0),
                    accent.with_alpha(0.85),
                    1.2,
                );
                let text_inner = Rect::new(
                    input_r.x + 10.0,
                    input_r.y + 7.0,
                    input_r.width - 20.0,
                    input_r.height - 14.0,
                );
                let body_style = TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 12.5,
                    color: Color::WHITE,
                    top_aligned: true,
                    ..Default::default()
                };
                if body_txt.is_empty() {
                    canvas.draw_text(
                        "输入便签或备注内容（支持 Ctrl+V 粘贴）…",
                        Rect::new(
                            text_inner.x + 4.0,
                            text_inner.y,
                            text_inner.width - 4.0,
                            text_inner.height,
                        ),
                        &TextStyle {
                            color: Color::from_hex(0x94A3B8),
                            ..body_style.clone()
                        },
                    );
                } else {
                    canvas.draw_text(body_txt, text_inner, &body_style);
                }

                // Native crisp blinking editing caret
                let caret_visible = (self.caret_epoch.elapsed().as_millis() / 530) % 2 == 0;
                if caret_visible {
                    let line_h = 17.5;
                    let (caret_x, caret_y) = if body_txt.is_empty() {
                        (text_inner.x, text_inner.y + 1.0)
                    } else {
                        let lines: Vec<&str> = body_txt.split('\n').collect();
                        let last_line = lines.last().copied().unwrap_or("");
                        let full_m = canvas.measure_text(body_txt, text_inner.width, &body_style);
                        let last_m = canvas.measure_text(last_line, 4096.0, &body_style);
                        let row_idx = ((full_m.height / line_h).floor().max(1.0) - 1.0)
                            .max((lines.len().saturating_sub(1)) as f32);
                        let cx = if last_m.width <= text_inner.width - 2.0 {
                            text_inner.x + last_m.width + 1.0
                        } else {
                            let rem = last_m.width % (text_inner.width - 4.0).max(20.0);
                            text_inner.x + rem + 1.0
                        };
                        let cy = (text_inner.y + row_idx * line_h).min(input_r.bottom() - 20.0);
                        (cx.min(text_inner.right() - 1.0), cy)
                    };
                    canvas.draw_line(
                        Point::new(caret_x, caret_y),
                        Point::new(caret_x, caret_y + 16.0),
                        accent,
                        1.8,
                    );
                }

                // Footer: shortcut hint + character count + real clickable 取消 & 上绳/保存 buttons
                let char_cnt = body_txt.chars().count();
                let hint = if char_cnt == 0 {
                    "Enter 确认 · Shift+Enter 换行".to_string()
                } else {
                    format!("{char_cnt} 字 · Enter 确认")
                };
                canvas.draw_text(
                    &hint,
                    Rect::new(box_r.x + 14.0, btn_cancel.y, btn_cancel.x - box_r.x - 18.0, btn_cancel.height),
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 10.4,
                        color: Color::from_hex(0x94A3B8),
                        ..Default::default()
                    },
                );

                let cancel_hov = self.cursor_pos.is_some_and(|p| btn_cancel.contains(p));
                canvas.fill_rounded_rect(
                    btn_cancel,
                    CornerRadius::uniform(7.0),
                    if cancel_hov {
                        Color::from_hex(0x334155)
                    } else {
                        Color::from_hex(0x1E293B)
                    },
                );
                canvas.stroke_rounded_rect(
                    btn_cancel,
                    CornerRadius::uniform(7.0),
                    Color::from_hex(0x475569),
                    1.0,
                );
                canvas.draw_text(
                    "取消",
                    btn_cancel,
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 11.2,
                        color: Color::from_hex(0xCBD5E1),
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );

                let save_hov = self.cursor_pos.is_some_and(|p| btn_save.contains(p));
                canvas.fill_rounded_rect(
                    btn_save,
                    CornerRadius::uniform(7.0),
                    if save_hov {
                        Color::from_hex(0x0369A1)
                    } else {
                        Color::from_hex(0x0284C7)
                    },
                );
                canvas.draw_text(
                    submit_lbl,
                    btn_save,
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 11.4,
                        weight: FontWeight::SemiBold,
                        color: Color::WHITE,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            }
        }

        // 9. Sleek top-right floating mini control capsule: [Quick Theme Switcher] | [▲ Collapse]
        let pill_bg = Rect::new(
            layout.theme_btn_rect.x - 2.0,
            layout.theme_btn_rect.y - 1.0,
            layout.collapse_rect.right() - layout.theme_btn_rect.x + 4.0,
            layout.collapse_rect.height + 2.0,
        );
        canvas.fill_rounded_rect(
            pill_bg,
            CornerRadius::uniform(8.0),
            Color::from_hex(0x0F172A).with_alpha(0.72),
        );
        canvas.stroke_rounded_rect(
            pill_bg,
            CornerRadius::uniform(8.0),
            Color::WHITE.with_alpha(0.18),
            0.9,
        );

        let tr = layout.theme_btn_rect;
        if self.hovered_theme_btn {
            canvas.fill_rounded_rect(
                tr,
                CornerRadius::uniform(6.0),
                Color::WHITE.with_alpha(0.16),
            );
        }
        let t_dot = match theme_idx {
            1 => Color::from_hex(0xFAF7F2),
            2 => Color::from_hex(0xDDA96F),
            3 => Color::from_hex(0x64748B),
            _ => Color::from_hex(0xCBD5E1),
        };
        let t_ctr = Point::new(tr.x + tr.width * 0.5, tr.y + tr.height * 0.5);
        canvas.fill_circle(t_ctr, 6.0, t_dot);
        canvas.stroke_circle(t_ctr, 6.0, Color::WHITE.with_alpha(0.85), 1.1);

        let cr = layout.collapse_rect;
        if self.hovered_collapse {
            canvas.fill_rounded_rect(
                cr,
                CornerRadius::uniform(6.0),
                Color::from_hex(0x38BDF8).with_alpha(0.85),
            );
        }
        canvas.draw_text(
            "▲",
            cr,
            &TextStyle {
                font_family: "Segoe UI".into(),
                font_size: 9.5,
                weight: FontWeight::Bold,
                color: Color::WHITE,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        if self.hovered_theme_btn {
            let name = match theme_idx {
                1 => "主题：奶白 (点击切换)",
                2 => "主题：木棉 (点击切换)",
                3 => "主题：深沉 (点击切换)",
                _ => "主题：银灰 (点击切换)",
            };
            self.paint_mini_pill(canvas, tr.x - 24.0, tr.bottom() + 6.0, name, s);
        }
    }

    fn on_event(&mut self, event: &Event, size: Size, _ctx: &mut EventCtx) -> EventResponse {
        let layout = self.compute_layout(size);
        let mut repaint = false;

        // Inline Note / Caption keyboard input (English + Chinese IME)
        if let Event::Char(ch) = event {
            if let Some(ref mut ed) = self.editor {
                if !ch.ch.is_control() {
                    match ed {
                        EditorMode::NewNote { text, .. } | EditorMode::EditCaption { text, .. } => {
                            text.push(ch.ch);
                        }
                    }
                    self.caret_epoch = Instant::now();
                    return EventResponse::HANDLED;
                }
            }
        }
        if let Event::Key(k) = event {
            if k.is_down {
                if self.editor.is_some() {
                    self.caret_epoch = Instant::now();
                    let ctrl = unsafe {
                        (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0
                    };
                    if ctrl && k.vk_code == b'V' as u32 {
                        if let Ok(Some(clip)) = get_clipboard_text() {
                            if let Some(
                                EditorMode::NewNote { text, .. }
                                | EditorMode::EditCaption { text, .. },
                            ) = self.editor.as_mut()
                            {
                                text.push_str(&clip.replace("\r\n", "\n"));
                            }
                        }
                        return EventResponse::HANDLED;
                    }
                    if ctrl && k.vk_code == 0x08 {
                        if let Some(
                            EditorMode::NewNote { text, .. }
                            | EditorMode::EditCaption { text, .. },
                        ) = self.editor.as_mut()
                        {
                            text.clear();
                        }
                        return EventResponse::HANDLED;
                    }
                    match k.vk_code {
                        0x1B => {
                            self.editor = None;
                            self.blur_after_typing();
                            self.clear_hover_state();
                            self.update_canvas_height();
                            return EventResponse::HANDLED;
                        }
                        0x0D => {
                            let shift = unsafe {
                                (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0
                            };
                            if shift {
                                if let Some(
                                    EditorMode::NewNote { text, .. }
                                    | EditorMode::EditCaption { text, .. },
                                ) = self.editor.as_mut()
                                {
                                    text.push('\n');
                                }
                            } else {
                                self.commit_editor();
                            }
                            return EventResponse::HANDLED;
                        }
                        0x08 => {
                            if let Some(
                                EditorMode::NewNote { text, .. }
                                | EditorMode::EditCaption { text, .. },
                            ) = self.editor.as_mut()
                            {
                                text.pop();
                            }
                            return EventResponse::HANDLED;
                        }
                        _ => return EventResponse::HANDLED,
                    }
                }
                if k.vk_code == 0x1B {
                    let mut c = self.ctrl.borrow_mut();
                    c.target_slide = 0.0;
                    c.last_tick = Instant::now();
                    let raw = *self.hwnd_raw.borrow();
                    if raw != 0 {
                        unsafe {
                            let _ = SetTimer(
                                Some(HWND(raw as *mut std::ffi::c_void)),
                                TIMER_RACK_ANIM,
                                16,
                                None,
                            );
                        }
                    }
                    return EventResponse::HANDLED;
                }
            }
        }

        // Mouse wheel scrolls cards horizontally along the clothesline
        if let Event::Wheel(w) = event {
            if layout.max_scroll > 0.0 {
                let mut c = self.ctrl.borrow_mut();
                c.scroll_x = (c.scroll_x - w.delta_y * 96.0).clamp(0.0, layout.max_scroll);
                return EventResponse::HANDLED;
            }
        }

        if let Event::Mouse(m) = event {
            match m.kind {
                MouseEventKind::Leave => {
                    self.cursor_pos = None;
                    self.hovered_card = None;
                    self.hover_card_since = None;
                    self.hover_preview_shown = false;
                    self.hovered_envelope = false;
                    self.hovered_basket = false;
                    self.hovered_collapse = false;
                    self.hovered_theme_btn = false;
                    self.update_canvas_height();
                    let mut c = self.ctrl.borrow_mut();
                    if c.config.display_mode == 0 && self.editor.is_none() && self.dragging_card.is_none() && !self.in_context_menu {
                        c.hover_leave_at = Some(Instant::now());
                        drop(c);
                        self.start_anim_timer();
                    }
                    return EventResponse::HANDLED;
                }
                MouseEventKind::Move => {
                    self.cursor_pos = Some(m.position);

                    // Guard against stuck drag/press if mouse button was released externally
                    if self.press_card.is_some() || self.dragging_card.is_some() {
                        let ldown = unsafe {
                            (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0
                        };
                        if !ldown {
                            self.cancel_drag();
                            repaint = true;
                        }
                    }

                    if let Some(pidx) = self.press_card {
                        let dist = ((m.position.x - self.press_pos.x).powi(2)
                            + (m.position.y - self.press_pos.y).powi(2))
                        .sqrt();
                        if dist >= 7.0 {
                            self.clear_hover_state();
                            self.dragging_card = Some(pidx);
                            self.update_canvas_height();
                        }
                    }

                    if let Some(_drag_idx) = self.dragging_card {
                        self.ctrl.borrow_mut().hover_leave_at = None;
                        self.drag_pos = m.position;
                        let dy = m.position.y - self.press_pos.y;
                        self.drag_pull_down = dy > 78.0;
                        if !self.drag_pull_down {
                            let mut ins = layout.slots.len();
                            for (i, slot) in layout.slots.iter().enumerate() {
                                if m.position.x < slot.rect.x + slot.rect.width * 0.5 {
                                    ins = i;
                                    break;
                                }
                            }
                            self.drag_insert_idx = Some(ins);
                        } else {
                            self.drag_insert_idx = None;
                        }
                        return EventResponse::HANDLED;
                    }

                    let next_env = layout.envelope_rect.is_some_and(|r| r.contains(m.position));
                    let next_bsk = layout.basket_rect.is_some_and(|r| r.contains(m.position));
                    let next_col = layout.collapse_rect.contains(m.position);
                    let next_thm = layout.theme_btn_rect.contains(m.position);
                    let over_scroll = layout.scroll_left_rect.is_some_and(|r| r.contains(m.position))
                        || layout.scroll_right_rect.is_some_and(|r| r.contains(m.position));
                    let over_empty_note = layout.empty_new_note_rect.is_some_and(|r| r.contains(m.position));
                    let next_card = if !over_scroll && layout.cards_clip.contains(m.position) {
                        layout
                            .slots
                            .iter()
                            .find(|s| s.rect.contains(m.position))
                            .map(|s| s.idx)
                    } else {
                        None
                    };
                    let s = self.ctrl.borrow().scale();
                    let in_active_band = m.position.y <= 178.0 * s
                        || next_env
                        || next_bsk
                        || next_col
                        || next_thm
                        || over_scroll
                        || over_empty_note
                        || next_card.is_some()
                        || self.editor.is_some();
                    {
                        let mut c = self.ctrl.borrow_mut();
                        if in_active_band {
                            c.hover_leave_at = None;
                        } else if c.config.display_mode == 0 && !self.in_context_menu {
                            if c.hover_leave_at.is_none() {
                                c.hover_leave_at = Some(Instant::now());
                                let raw = *self.hwnd_raw.borrow();
                                if raw != 0 {
                                    unsafe {
                                        let _ = SetTimer(
                                            Some(HWND(raw as *mut std::ffi::c_void)),
                                            TIMER_RACK_ANIM,
                                            16,
                                            None,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    if let Some(box_r) = self.editor_box_rect(size) {
                        let (input_r, btn_cancel, btn_save) = self.editor_subrects(box_r);
                        if input_r.contains(m.position) {
                            _ctx.push_command(WindowCommand::SetCursor(CursorIcon::Text));
                        } else if box_r.contains(m.position)
                            || next_env
                            || next_bsk
                            || next_col
                            || next_thm
                            || over_scroll
                            || over_empty_note
                            || next_card.is_some()
                        {
                            _ctx.push_command(WindowCommand::SetCursor(CursorIcon::Pointer));
                        } else {
                            _ctx.push_command(WindowCommand::SetCursor(CursorIcon::Default));
                        }
                        if btn_cancel.contains(m.position) || btn_save.contains(m.position) || box_r.contains(m.position) {
                            repaint = true;
                        }
                    } else if next_env || next_bsk || next_col || next_thm || over_scroll || over_empty_note || next_card.is_some() {
                        _ctx.push_command(WindowCommand::SetCursor(CursorIcon::Pointer));
                    } else {
                        _ctx.push_command(WindowCommand::SetCursor(CursorIcon::Default));
                    }
                    if next_card != self.hovered_card {
                        self.hover_card_since = next_card.map(|_| Instant::now());
                        self.hover_preview_shown = false;
                        self.update_canvas_height();
                        if next_card.is_some() {
                            self.start_anim_timer();
                        }
                    }
                    if next_env != self.hovered_envelope
                        || next_bsk != self.hovered_basket
                        || next_col != self.hovered_collapse
                        || next_thm != self.hovered_theme_btn
                        || next_card != self.hovered_card
                        || next_card.is_some()
                        || over_scroll
                        || over_empty_note
                    {
                        self.hovered_envelope = next_env;
                        self.hovered_basket = next_bsk;
                        self.hovered_collapse = next_col;
                        self.hovered_theme_btn = next_thm;
                        self.hovered_card = next_card;
                        repaint = true;
                    }
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    // Check inline editor clicks (buttons, color swatches, input focus, or outside click to commit)
                    if let Some(box_r) = self.editor_box_rect(size) {
                        if box_r.contains(m.position) {
                            let (_input_r, btn_cancel, btn_save) = self.editor_subrects(box_r);
                            if btn_cancel.contains(m.position) {
                                self.editor = None;
                                self.blur_after_typing();
                                self.clear_hover_state();
                                self.update_canvas_height();
                                return EventResponse::HANDLED;
                            }
                            if btn_save.contains(m.position) {
                                self.commit_editor();
                                return EventResponse::HANDLED;
                            }
                            if let Some(EditorMode::NewNote { ref mut color_idx, .. }) = self.editor {
                                for i in 0..NOTE_PASTEL_BG.len() {
                                    let cx = box_r.right() - 88.0 + i as f32 * 22.0;
                                    let cy = box_r.y + 22.0;
                                    let d = ((m.position.x - cx).powi(2) + (m.position.y - cy).powi(2)).sqrt();
                                    if d <= 10.0 {
                                        *color_idx = i as u8;
                                        self.focus_for_typing();
                                        return EventResponse::HANDLED;
                                    }
                                }
                            }
                            self.focus_for_typing();
                            return EventResponse::HANDLED;
                        } else {
                            // Commit and stop here so stale pre-commit layout never mis-hits a shifted card
                            self.commit_editor();
                            return EventResponse::HANDLED;
                        }
                    }

                    if layout.theme_btn_rect.contains(m.position) {
                        self.clear_hover_state();
                        self.update_canvas_height();
                        let (cfg, next_name) = {
                            let mut c = self.ctrl.borrow_mut();
                            c.config.theme = (c.config.theme + 1) % 4;
                            let nm = match c.config.theme {
                                1 => "奶白",
                                2 => "木棉",
                                3 => "深沉",
                                _ => "银灰",
                            };
                            (c.config.clone(), nm)
                        };
                        (self.on_action)(RackHostAction::ConfigChanged(cfg));
                        (self.on_action)(RackHostAction::Toast(format!("晾衣架主题已切换：{next_name}")));
                        return EventResponse::HANDLED;
                    }

                    if layout.collapse_rect.contains(m.position) {
                        let mut c = self.ctrl.borrow_mut();
                        c.target_slide = 0.0;
                        c.last_tick = Instant::now();
                        let raw = *self.hwnd_raw.borrow();
                        if raw != 0 {
                            unsafe {
                                let _ = SetTimer(
                                    Some(HWND(raw as *mut std::ffi::c_void)),
                                    TIMER_RACK_ANIM,
                                    16,
                                    None,
                                );
                            }
                        }
                        return EventResponse::HANDLED;
                    }

                    if layout.scroll_left_rect.is_some_and(|r| r.contains(m.position)) {
                        let mut c = self.ctrl.borrow_mut();
                        c.scroll_x = (c.scroll_x - 260.0).clamp(0.0, layout.max_scroll);
                        return EventResponse::HANDLED;
                    }
                    if layout.scroll_right_rect.is_some_and(|r| r.contains(m.position)) {
                        let mut c = self.ctrl.borrow_mut();
                        c.scroll_x = (c.scroll_x + 260.0).clamp(0.0, layout.max_scroll);
                        return EventResponse::HANDLED;
                    }

                    if layout.envelope_rect.is_some_and(|r| r.contains(m.position))
                        || layout.empty_new_note_rect.is_some_and(|r| r.contains(m.position))
                    {
                        self.editor = Some(EditorMode::NewNote {
                            color_idx: 0,
                            text: String::new(),
                        });
                        self.focus_for_typing();
                        return EventResponse::HANDLED;
                    }

                    if layout.basket_rect.is_some_and(|r| r.contains(m.position)) {
                        (self.on_action)(RackHostAction::OpenHistoryGallery);
                        return EventResponse::HANDLED;
                    }

                    if layout.cards_clip.contains(m.position) {
                        if let Some(slot) = layout.slots.iter().find(|s| s.rect.contains(m.position)) {
                            let s = self.ctrl.borrow().scale();
                            let mut visual_rect = slot.rect;
                            if self.hovered_card == Some(slot.idx) && self.dragging_card.is_none() {
                                visual_rect.y -= 4.0 * s;
                            }
                            let (btn_rm, btn_act) = self.card_quick_buttons(visual_rect, s);
                            if btn_rm.contains(m.position) {
                                self.ctrl.borrow_mut().store.remove_at(slot.idx);
                                self.clear_card_transient_indices();
                                return EventResponse::HANDLED;
                            }
                            if btn_act.contains(m.position) {
                                let info = {
                                    let c = self.ctrl.borrow();
                                    c.store.items().get(slot.idx).map(|i| {
                                        (i.kind, i.id, i.text.clone(), i.caption.clone())
                                    })
                                };
                                if let Some((kind, id, text, caption)) = info {
                                    if kind == RackCardKind::Image {
                                        let mut pt = windows::Win32::Foundation::POINT::default();
                                        unsafe {
                                            let _ = GetCursorPos(&mut pt);
                                        }
                                        self.pin_card_at(slot.idx, pt.x - 120, pt.y + 40);
                                    } else {
                                        self.editor = Some(EditorMode::EditCaption {
                                            item_id: id,
                                            anchor_x: slot.rect.x + slot.rect.width * 0.5,
                                            text: if matches!(kind, RackCardKind::Note | RackCardKind::Text) {
                                                text
                                            } else {
                                                caption
                                            },
                                        });
                                        self.focus_for_typing();
                                    }
                                }
                                return EventResponse::HANDLED;
                            }
                            self.press_card = Some(slot.idx);
                            self.press_pos = m.position;
                            self.drag_pos = m.position;
                            self.ctrl.borrow_mut().hover_leave_at = None;
                            let raw = *self.hwnd_raw.borrow();
                            if raw != 0 {
                                unsafe {
                                    SetCapture(HWND(raw as *mut std::ffi::c_void));
                                }
                            }
                            return EventResponse::HANDLED;
                        }
                    }

                    // Clicking empty transparent space below the clothesline retracts in Hover/Hotkey mode
                    let s = self.ctrl.borrow().scale();
                    if m.position.y > 170.0 * s && self.ctrl.borrow().config.display_mode != 1 {
                        let mut c = self.ctrl.borrow_mut();
                        c.target_slide = 0.0;
                        c.last_tick = Instant::now();
                        let raw = *self.hwnd_raw.borrow();
                        if raw != 0 {
                            unsafe {
                                let _ = SetTimer(
                                    Some(HWND(raw as *mut std::ffi::c_void)),
                                    TIMER_RACK_ANIM,
                                    16,
                                    None,
                                );
                            }
                        }
                        return EventResponse::HANDLED;
                    }
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    if let Some(drag_idx) = self.dragging_card.take() {
                        self.press_card = None;
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                        let pull_down = self.drag_pull_down;
                        self.drag_pull_down = false;
                        let ins_opt = self.drag_insert_idx.take();

                        if pull_down {
                            let mut pt = windows::Win32::Foundation::POINT::default();
                            unsafe {
                                let _ = GetCursorPos(&mut pt);
                            }
                            self.pin_card_at(drag_idx, pt.x - 100, pt.y - 60);
                        } else if let Some(ins_raw) = ins_opt {
                            let len = self.ctrl.borrow().store.items().len();
                            if len > 1 {
                                let target = if ins_raw > drag_idx {
                                    (ins_raw - 1).min(len - 1)
                                } else {
                                    ins_raw.min(len - 1)
                                };
                                self.ctrl.borrow_mut().store.reorder(drag_idx, target);
                            }
                        }
                        self.clear_hover_state();
                        self.update_canvas_height();
                        return EventResponse::HANDLED;
                    }

                    if let Some(idx) = self.press_card.take() {
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                        let now = Instant::now();
                        let is_dbl = self.last_click_card == Some(idx)
                            && self
                                .last_click_time
                                .is_some_and(|t| now.duration_since(t).as_millis() <= 350);
                        self.last_click_card = Some(idx);
                        self.last_click_time = Some(now);

                        if is_dbl {
                            let kind_and_id = {
                                let c = self.ctrl.borrow();
                                c.store.items().get(idx).map(|i| (i.kind, i.id, i.text.clone(), i.caption.clone()))
                            };
                            if let Some((kind, id, text, caption)) = kind_and_id {
                                if kind == RackCardKind::Image {
                                    let mut pt = windows::Win32::Foundation::POINT::default();
                                    unsafe {
                                        let _ = GetCursorPos(&mut pt);
                                    }
                                    self.pin_card_at(idx, pt.x - 120, pt.y + 40);
                                } else {
                                    let ax = layout.slots.get(idx).map(|s| s.rect.x + s.rect.width * 0.5).unwrap_or(240.0);
                                    self.editor = Some(EditorMode::EditCaption {
                                        item_id: id,
                                        anchor_x: ax,
                                        text: if matches!(kind, RackCardKind::Note | RackCardKind::Text) {
                                            text
                                        } else {
                                            caption
                                        },
                                    });
                                    self.focus_for_typing();
                                }
                            }
                        } else {
                            // Single click copies immediately + shows exact SnowAir "复制成功" pill!
                            self.copy_card_at(idx);
                        }
                        return EventResponse::HANDLED;
                    }
                }
                MouseEventKind::Up(MouseButton::Right) => {
                    let on_fixture = layout.envelope_rect.is_some_and(|r| r.contains(m.position))
                        || layout.basket_rect.is_some_and(|r| r.contains(m.position));
                    if !on_fixture && layout.cards_clip.contains(m.position) {
                        if let Some(slot) = layout.slots.iter().find(|s| s.rect.contains(m.position)) {
                            let idx = slot.idx;
                            let anchor_x = slot.rect.x + slot.rect.width * 0.5;
                            let info = {
                                let c = self.ctrl.borrow();
                                c.store.items().get(idx).map(|it| {
                                    (
                                        it.id,
                                        it.kind,
                                        it.text.clone(),
                                        it.caption.clone(),
                                        c.store.full_path(it),
                                        c.config.theme,
                                        c.config.size,
                                    )
                                })
                            };
                            let Some((item_id, kind, text, caption, full_path, cur_theme, cur_size)) = info else {
                                return EventResponse::HANDLED;
                            };
                            let raw = *self.hwnd_raw.borrow();
                            if raw == 0 {
                                return EventResponse::HANDLED;
                            }
                            self.clear_hover_state();
                            self.update_canvas_height();
                            self.ctrl.borrow_mut().hover_leave_at = None;
                            self.in_context_menu = true;
                            let prev_busy = self.hook_flags.overlay_busy.swap(true, Ordering::AcqRel);
                            let cmd = show_rack_context_menu(
                                HWND(raw as *mut std::ffi::c_void),
                                kind == RackCardKind::Image,
                                full_path.is_some(),
                                cur_theme,
                                cur_size,
                            );
                            self.hook_flags
                                .overlay_busy
                                .store(prev_busy, Ordering::Release);
                            self.hook_flags.arm_right_click_cooldown(200);
                            self.in_context_menu = false;

                            // Re-resolve item_id after modal TrackPopupMenu in case background updates shifted indices
                            let cur_idx = self
                                .ctrl
                                .borrow()
                                .store
                                .items()
                                .iter()
                                .position(|i| i.id == item_id);

                            if let Some(cmd) = cmd {
                                match cmd {
                                    RackMenuCommand::Copy => {
                                        if let Some(ci) = cur_idx {
                                            self.copy_card_at(ci);
                                        }
                                    }
                                    RackMenuCommand::Pin => {
                                        if let Some(ci) = cur_idx {
                                            let mut pt = windows::Win32::Foundation::POINT::default();
                                            unsafe {
                                                let _ = GetCursorPos(&mut pt);
                                            }
                                            self.pin_card_at(ci, pt.x - 100, pt.y + 40);
                                        }
                                    }
                                    RackMenuCommand::EditCaption => {
                                        if cur_idx.is_some() {
                                            self.editor = Some(EditorMode::EditCaption {
                                                item_id,
                                                anchor_x,
                                                text: if matches!(kind, RackCardKind::Note | RackCardKind::Text) {
                                                    text
                                                } else {
                                                    caption
                                                },
                                            });
                                            self.focus_for_typing();
                                        }
                                    }
                                    RackMenuCommand::SaveAs => {
                                        if let Some(ci) = cur_idx {
                                            self.save_card_at(ci);
                                        }
                                    }
                                    RackMenuCommand::OpenLocation => {
                                        if let Some(p) = full_path {
                                            (self.on_action)(RackHostAction::RevealInExplorer(p));
                                        }
                                    }
                                    RackMenuCommand::RemoveItem => {
                                        if let Some(ci) = cur_idx {
                                            self.ctrl.borrow_mut().store.remove_at(ci);
                                            self.clear_card_transient_indices();
                                        }
                                    }
                                    RackMenuCommand::RemoveLeft => {
                                        if let Some(ci) = cur_idx {
                                            let n = self.ctrl.borrow_mut().store.remove_left_of(ci);
                                            self.clear_card_transient_indices();
                                            (self.on_action)(RackHostAction::Toast(format!("已取下左侧 {n} 张卡片")));
                                        }
                                    }
                                    RackMenuCommand::RemoveRight => {
                                        if let Some(ci) = cur_idx {
                                            let n = self.ctrl.borrow_mut().store.remove_right_of(ci);
                                            self.clear_card_transient_indices();
                                            (self.on_action)(RackHostAction::Toast(format!("已取下右侧 {n} 张卡片")));
                                        }
                                    }
                                    RackMenuCommand::KeepOnly => {
                                        if let Some(ci) = cur_idx {
                                            let n = self.ctrl.borrow_mut().store.keep_only(ci);
                                            self.clear_card_transient_indices();
                                            (self.on_action)(RackHostAction::Toast(format!("已取下其余 {n} 张卡片")));
                                        }
                                    }
                                    RackMenuCommand::RemoveAll => {
                                        let n = self.ctrl.borrow_mut().store.clear_all();
                                        self.clear_card_transient_indices();
                                        (self.on_action)(RackHostAction::Toast(format!("已取下全部 {n} 张卡片")));
                                    }
                                    RackMenuCommand::SetTheme(t) => {
                                        let cfg = {
                                            let mut c = self.ctrl.borrow_mut();
                                            c.config.theme = t;
                                            c.config.clone()
                                        };
                                        (self.on_action)(RackHostAction::ConfigChanged(cfg));
                                    }
                                    RackMenuCommand::SetSize(sz) => {
                                        let cfg = {
                                            let mut c = self.ctrl.borrow_mut();
                                            c.config.size = sz;
                                            c.config.clone()
                                        };
                                        (self.on_action)(RackHostAction::ConfigChanged(cfg));
                                    }
                                    RackMenuCommand::RetractRack => {
                                        let mut c = self.ctrl.borrow_mut();
                                        c.target_slide = 0.0;
                                        c.last_tick = Instant::now();
                                        drop(c);
                                        self.start_anim_timer();
                                    }
                                }
                            }
                            // Keep canvas compact after context menu unless inline editor opened
                            if self.editor.is_none() {
                                self.clear_hover_state();
                                self.update_canvas_height();
                                let (is_hover_mode, wa, s) = {
                                    let c = self.ctrl.borrow();
                                    (c.config.display_mode == 0 && c.target_slide > 0.5, c.work_area, c.scale())
                                };
                                if is_hover_mode {
                                    let mut pt = windows::Win32::Foundation::POINT::default();
                                    if unsafe { GetCursorPos(&mut pt).is_ok() } {
                                        let sys_dpi = unsafe { GetDpiForSystem() };
                                        let dpi = if sys_dpi == 0 { 1.0 } else { (sys_dpi as f32 / 96.0).clamp(1.0, 3.0) };
                                        let band_h = 185.0 * s * dpi;
                                        let inside = (pt.x as f32) >= wa.x
                                            && (pt.x as f32) <= wa.right()
                                            && (pt.y as f32) >= wa.y
                                            && (pt.y as f32) <= wa.y + band_h;
                                        if !inside {
                                            self.ctrl.borrow_mut().hover_leave_at = Some(Instant::now());
                                            self.start_anim_timer();
                                        }
                                    }
                                }
                            }
                            return EventResponse::HANDLED;
                        }
                    }
                }
                _ => {}
            }
        }

        EventResponse {
            handled: repaint,
            needs_repaint: repaint,
        }
    }

    fn on_timer(&mut self, hwnd: HWND, timer_id: usize) -> bool {
        if timer_id == TIMER_RACK_CARET {
            if self.editor.is_some() {
                return true;
            }
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_RACK_CARET);
            }
            return false;
        }
        if timer_id != TIMER_RACK_ANIM {
            return false;
        }
        let now = Instant::now();
        let mut need_keep_timer = false;
        let mut need_repaint = false;
        let mut hide_window = false;

        {
            let mut c = self.ctrl.borrow_mut();
            let dt = now.duration_since(c.last_tick).as_secs_f32().clamp(0.001, 0.05);
            c.last_tick = now;

            // Hover auto-retract check (600ms after cursor leaves in Hover display_mode)
            if c.config.display_mode == 0
                && c.target_slide > 0.5
                && self.editor.is_none()
                && self.dragging_card.is_none()
                && !self.in_context_menu
            {
                if let Some(left_at) = c.hover_leave_at {
                    if now >= left_at && now.duration_since(left_at) >= Duration::from_millis(550) {
                        c.target_slide = 0.0;
                        c.hover_leave_at = None;
                    } else {
                        need_keep_timer = true;
                    }
                }
            }

            // Smooth slide animation (0.0 <-> 1.0 in ~240ms)
            let diff = c.target_slide - c.slide_t;
            if diff.abs() > 0.005 {
                let step = dt * 4.4;
                if diff.abs() <= step {
                    c.slide_t = c.target_slide;
                } else {
                    c.slide_t += diff.signum() * step;
                }
                need_repaint = true;
                need_keep_timer = true;
            } else {
                c.slide_t = c.target_slide;
                if c.target_slide <= 0.01 && c.expanded {
                    c.expanded = false;
                    hide_window = true;
                } else if c.config.display_mode == 0
                    && c.target_slide > 0.5
                    && c.hover_leave_at.is_none()
                    && self.cursor_pos.is_none()
                    && self.editor.is_none()
                    && self.dragging_card.is_none()
                    && !self.in_context_menu
                {
                    // If cursor left before first WM_MOUSEMOVE ever arrived, arm auto-retract
                    let mut pt = windows::Win32::Foundation::POINT::default();
                    if unsafe { GetCursorPos(&mut pt).is_ok() } {
                        let sys_dpi = unsafe { GetDpiForSystem() };
                        let dpi = if sys_dpi == 0 {
                            1.0
                        } else {
                            (sys_dpi as f32 / 96.0).clamp(1.0, 3.0)
                        };
                        let band_h = 185.0 * c.scale() * dpi;
                        let inside = (pt.x as f32) >= c.work_area.x
                            && (pt.x as f32) <= c.work_area.right()
                            && (pt.y as f32) >= c.work_area.y
                            && (pt.y as f32) <= c.work_area.y + band_h;
                        if !inside {
                            c.hover_leave_at = Some(now);
                            need_keep_timer = true;
                        }
                    }
                }
            }

            // New card entrance drop-in animation
            if let Some(st) = c.entrance_started {
                if now.duration_since(st) < Duration::from_millis(400) {
                    need_repaint = true;
                    need_keep_timer = true;
                } else {
                    c.entrance_started = None;
                    c.entrance_item_id = None;
                    need_repaint = true;
                }
            }

            // Hover preview 260ms dwell timer trigger (only when no editor/drag/menu is active)
            if self.editor.is_none() && self.dragging_card.is_none() && !self.in_context_menu {
                if let Some(since) = self.hover_card_since {
                    if !self.hover_preview_shown {
                        if now.duration_since(since) >= Duration::from_millis(260) {
                            self.hover_preview_shown = true;
                            need_repaint = true;
                        } else {
                            need_keep_timer = true;
                        }
                    }
                }
            }

            // "复制成功" toast expiration
            if let Some(until) = c.copied_toast_until {
                if now >= until {
                    c.copied_toast_until = None;
                    c.copied_toast_idx = None;
                    need_repaint = true;
                } else {
                    need_keep_timer = true;
                }
            }
        }

        if self.hover_preview_shown {
            self.update_canvas_height();
        }

        if hide_window {
            self.reset_transient_state_on_hide();
            // Defer hide onto settings HWND so expand_now() cannot race and win.hide() trims VRAM cleanly!
            (self.on_action)(RackHostAction::HideIfRetracted);
            return false;
        }
        if !need_keep_timer {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_RACK_ANIM);
            }
        }
        need_repaint
    }

    fn on_custom_message(&mut self, hwnd: HWND, msg: u32, _wparam: usize, _lparam: isize) -> bool {
        if msg == WM_AITIY_RACK_SYNC {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return true;
        }
        if msg == WM_CAPTURECHANGED {
            self.cancel_drag();
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return true;
        }
        false
    }

    fn on_close_requested(&mut self) -> bool {
        self.reset_transient_state_on_hide();
        {
            let mut c = self.ctrl.borrow_mut();
            c.expanded = false;
            c.slide_t = 0.0;
            c.target_slide = 0.0;
            c.hover_leave_at = None;
        }
        true // Hide (and trim DCompSurface VRAM) instead of destroying persistent Rack window
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

fn ease_out_back(t: f32) -> f32 {
    let c1 = 1.70158;
    let c3 = c1 + 1.0;
    let x = t.clamp(0.0, 1.0) - 1.0;
    1.0 + c3 * x * x * x + c1 * x * x
}
