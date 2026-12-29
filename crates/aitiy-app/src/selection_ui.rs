use std::cell::RefCell;
use std::rc::Rc;

use aitiy_platform::WindowManager;
use aitiy_platform_win32::{set_clipboard_text, shell_open, Win32WindowManager};
use aitiy_selection::{encode_base64, encode_url};
use zui_backend_win32::{D2DCanvas, Win32Window, WindowDelegate};
use zui_core::{
    Color, CornerRadius, Event, EventCtx, EventResponse, Point, Rect, Size, WindowCommand,
};
use zui_render::{CanvasBackend, WindowConfig};
use zui_widgets::{Button, IconKind};

pub enum SelectionToolbarResult {
    Dismissed,
    Copied,
    Searched,
    ShowQr(String),
    Base64Copied,
}

/// Floating DirectComposition text selection action bar (`Aitiy.SelectionToolbar`).
pub struct SelectionToolbarDelegate {
    text: String,
    btn_copy: Button,
    btn_search: Button,
    btn_qr: Button,
    btn_b64: Button,
    btn_close: Button,
    on_done: Rc<RefCell<Option<Box<dyn FnOnce(SelectionToolbarResult)>>>>,
}

impl SelectionToolbarDelegate {
    pub fn spawn(
        text: String,
        anchor: Point,
        on_done: Box<dyn FnOnce(SelectionToolbarResult)>,
    ) -> Result<Rc<Win32Window>, zui_render::SurfaceError> {
        let bg = Color::from_hex(0x1E293B);
        let hover = Color::from_hex(0x334155);
        let delegate = Self {
            text,
            btn_copy: Button::new("复制", bg, hover, Color::WHITE).with_icon(IconKind::Copy),
            btn_search: Button::new(
                "搜索",
                Color::from_hex(0x2563EB),
                Color::from_hex(0x3B82F6),
                Color::WHITE,
            )
            .with_icon(IconKind::Search),
            btn_qr: Button::new(
                "二维码",
                Color::from_hex(0x0E7490),
                Color::from_hex(0x06B6D4),
                Color::WHITE,
            )
            .with_icon(IconKind::QrCode),
            btn_b64: Button::new("Base64", bg, hover, Color::WHITE).with_icon(IconKind::Base64),
            btn_close: Button::new(
                "",
                Color::TRANSPARENT,
                Color::from_hex(0xEF4444),
                Color::WHITE,
            )
            .with_icon(IconKind::Close),
            on_done: Rc::new(RefCell::new(Some(on_done))),
        };
        let vr = Win32WindowManager
            .virtual_screen_rect()
            .unwrap_or_else(|_| Rect::new(0.0, 0.0, 1920.0, 1080.0));
        let min_x = vr.x.round() as i32 + 8;
        let min_y = vr.y.round() as i32 + 8;
        let max_x = ((vr.right() - 386.0).round() as i32).max(min_x);
        let max_y = ((vr.bottom() - 52.0).round() as i32).max(min_y);
        let x = ((anchor.x - 180.0).round() as i32).clamp(min_x, max_x);
        let y = ((anchor.y - 54.0).round() as i32).clamp(min_y, max_y);
        let win = Win32Window::create(
            WindowConfig {
                title: "Aitiy SelectionToolbar".into(),
                class_name: "AitiyRS.SelectionToolbar".into(),
                x: Some(x),
                y: Some(y),
                width: 378,
                height: 44,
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
        Ok(Rc::new(win))
    }

    fn rects(&self) -> (Rect, Rect, Rect, Rect, Rect) {
        (
            Rect::new(6.0, 6.0, 70.0, 32.0),
            Rect::new(82.0, 6.0, 72.0, 32.0),
            Rect::new(160.0, 6.0, 82.0, 32.0),
            Rect::new(248.0, 6.0, 84.0, 32.0),
            Rect::new(338.0, 6.0, 32.0, 32.0),
        )
    }

    fn finish(&self, res: SelectionToolbarResult, ctx: &mut EventCtx) {
        if let Some(cb) = self.on_done.borrow_mut().take() {
            cb(res);
        }
        ctx.push_command(WindowCommand::Close);
    }
}

impl WindowDelegate for SelectionToolbarDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, _dpi_scale: f32) {
        canvas.clear(Color::TRANSPARENT);
        let bg = Rect::new(1.0, 1.0, size.width - 2.0, size.height - 2.0);
        canvas.fill_rounded_rect(
            bg,
            CornerRadius::uniform(10.0),
            Color::from_hex(0x0F172A).with_alpha(0.95),
        );
        canvas.stroke_rounded_rect(
            bg,
            CornerRadius::uniform(10.0),
            Color::from_hex(0x38BDF8).with_alpha(0.75),
            1.2,
        );

        let (r_copy, r_search, r_qr, r_b64, r_close) = self.rects();
        self.btn_copy.paint_at(canvas, r_copy);
        self.btn_search.paint_at(canvas, r_search);
        self.btn_qr.paint_at(canvas, r_qr);
        self.btn_b64.paint_at(canvas, r_b64);
        self.btn_close.paint_at(canvas, r_close);
    }

    fn on_event(&mut self, event: &Event, _size: Size, ctx: &mut EventCtx) -> EventResponse {
        if let Event::Key(k) = event {
            if k.is_down && k.vk_code == 0x1B {
                self.finish(SelectionToolbarResult::Dismissed, ctx);
                return EventResponse::HANDLED;
            }
        }

        let (r_copy, r_search, r_qr, r_b64, r_close) = self.rects();
        let mut repaint = false;

        let (c, rp) = self.btn_copy.handle_event(event, r_copy, ctx);
        repaint |= rp;
        if c {
            let _ = set_clipboard_text(&self.text);
            self.finish(SelectionToolbarResult::Copied, ctx);
            return EventResponse::HANDLED;
        }

        let (c, rp) = self.btn_search.handle_event(event, r_search, ctx);
        repaint |= rp;
        if c {
            let url = format!("https://www.bing.com/search?q={}", encode_url(&self.text));
            shell_open(&url);
            self.finish(SelectionToolbarResult::Searched, ctx);
            return EventResponse::HANDLED;
        }

        let (c, rp) = self.btn_qr.handle_event(event, r_qr, ctx);
        repaint |= rp;
        if c {
            self.finish(SelectionToolbarResult::ShowQr(self.text.clone()), ctx);
            return EventResponse::HANDLED;
        }

        let (c, rp) = self.btn_b64.handle_event(event, r_b64, ctx);
        repaint |= rp;
        if c {
            let encoded = encode_base64(&self.text);
            let _ = set_clipboard_text(&encoded);
            self.finish(SelectionToolbarResult::Base64Copied, ctx);
            return EventResponse::HANDLED;
        }

        let (c, rp) = self.btn_close.handle_event(event, r_close, ctx);
        repaint |= rp;
        if c {
            self.finish(SelectionToolbarResult::Dismissed, ctx);
            return EventResponse::HANDLED;
        }

        EventResponse {
            handled: repaint,
            needs_repaint: repaint,
        }
    }

    fn on_close_requested(&mut self) -> bool {
        if let Some(cb) = self.on_done.borrow_mut().take() {
            cb(SelectionToolbarResult::Dismissed);
        }
        false
    }
}
