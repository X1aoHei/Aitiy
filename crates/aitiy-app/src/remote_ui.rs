use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use aitiy_remote_screen::RemoteScreenClient;
use aitiy_screenshot::ScreenshotImage;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::KillTimer;
use zui_backend_win32::{D2DCanvas, Win32Window, WindowDelegate};
use zui_core::{
    Color, CornerRadius, Event, EventCtx, EventResponse, MouseButton, MouseEventKind, Rect, Size,
    WindowCommand,
};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextStyle, WindowConfig};
use zui_widgets::{Button, IconKind};

const TIMER_REMOTE_FRAME: usize = 3;

/// DirectComposition LAN Remote Screen Viewer window (`AitiyRS.RemoteScreen`).
/// Connects asynchronously and ONLY repaints when `frame_seq` advances (0% GPU/CPU when idle).
pub struct RemoteViewerDelegate {
    addr: String,
    client: RemoteScreenClient,
    cached_frame: Option<Arc<ScreenshotImage>>,
    last_seq: u64,
    last_connected: bool,
    last_status: String,
    btn_close: Button,
    on_closed: Rc<RefCell<Option<Box<dyn FnOnce()>>>>,
}

impl RemoteViewerDelegate {
    pub fn spawn(addr: &str, on_closed: Box<dyn FnOnce()>) -> Result<Rc<Win32Window>, String> {
        let client = RemoteScreenClient::connect_async(addr.to_string());
        let delegate = Self {
            addr: addr.to_string(),
            client,
            cached_frame: None,
            last_seq: 0,
            last_connected: false,
            last_status: String::new(),
            btn_close: Button::new(
                "",
                Color::TRANSPARENT,
                Color::from_hex(0xEF4444),
                Color::WHITE,
            )
            .with_icon(IconKind::Close),
            on_closed: Rc::new(RefCell::new(Some(on_closed))),
        };
        let win = Win32Window::create(
            WindowConfig {
                title: format!("Aitiy RemoteScreen - {addr}"),
                class_name: "AitiyRS.RemoteScreen".into(),
                x: Some(140),
                y: Some(100),
                width: 820,
                height: 500,
                borderless: true,
                transparent: true,
                topmost: false,
                click_through: false,
                no_activate: false,
                tool_window: false,
                initially_visible: true,
                physical_bounds: false,
            },
            Box::new(delegate),
            false,
        )
        .map_err(|e| e.to_string())?;
        win.set_timer(TIMER_REMOTE_FRAME, 60);
        Ok(Rc::new(win))
    }
}

impl WindowDelegate for RemoteViewerDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, _dpi_scale: f32) {
        canvas.clear(Color::TRANSPARENT);
        let full = Rect::new(1.0, 1.0, size.width - 2.0, size.height - 2.0);
        canvas.fill_rounded_rect(
            full,
            CornerRadius::uniform(12.0),
            Color::from_hex(0x0F172A).with_alpha(0.96),
        );
        canvas.stroke_rounded_rect(
            full,
            CornerRadius::uniform(12.0),
            Color::from_hex(0x334155),
            1.2,
        );

        canvas.draw_text(
            &format!("Aitiy 远程屏幕实时预览  ·  {}", self.addr),
            Rect::new(16.0, 6.0, size.width - 70.0, 28.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 13.0,
                weight: FontWeight::SemiBold,
                color: Color::WHITE,
                ..Default::default()
            },
        );
        self.btn_close
            .paint_at(canvas, Rect::new(size.width - 42.0, 6.0, 32.0, 26.0));

        let view = Rect::new(
            8.0,
            38.0,
            (size.width - 16.0).max(1.0),
            (size.height - 46.0).max(1.0),
        );
        if let Some(frame) = self.client.latest_frame() {
            self.cached_frame = Some(frame);
        }
        if let Some(ref frame) = self.cached_frame {
            canvas.draw_image_bgra(&frame.bgra, frame.width, frame.height, view, 1.0);
            if !self.client.is_connected() {
                canvas.fill_rect(view, Color::rgba(0.0, 0.0, 0.0, 0.56));
                let pill_w = 240.0f32.min(view.width - 24.0).max(120.0);
                let pill = Rect::new(
                    view.x + (view.width - pill_w) * 0.5,
                    view.y + (view.height - 40.0) * 0.5,
                    pill_w,
                    40.0,
                );
                canvas.fill_rounded_rect(
                    pill,
                    CornerRadius::uniform(10.0),
                    Color::from_hex(0x0F172A).with_alpha(0.92),
                );
                canvas.stroke_rounded_rect(
                    pill,
                    CornerRadius::uniform(10.0),
                    Color::from_hex(0xEF4444).with_alpha(0.8),
                    1.2,
                );
                let st = self.client.status_text();
                canvas.draw_text(
                    &st,
                    pill,
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 13.5,
                        weight: FontWeight::SemiBold,
                        color: Color::from_hex(0xFCA5A5),
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            }
        } else {
            canvas.fill_rect(view, Color::from_hex(0x020617));
            let st = self.client.status_text();
            canvas.draw_text(
                &st,
                view,
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 14.0,
                    color: Color::from_hex(0x94A3B8),
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        }
    }

    fn on_event(&mut self, event: &Event, size: Size, ctx: &mut EventCtx) -> EventResponse {
        let close_rect = Rect::new(size.width - 42.0, 6.0, 32.0, 26.0);
        let (clicked, repaint) = self.btn_close.handle_event(event, close_rect, ctx);
        if clicked {
            if let Some(cb) = self.on_closed.borrow_mut().take() {
                cb();
            }
            ctx.push_command(WindowCommand::Close);
            return EventResponse::HANDLED;
        }
        if let Event::Mouse(m) = event {
            if let MouseEventKind::Down(MouseButton::Left) = m.kind {
                if m.position.y <= 38.0 && !close_rect.contains(m.position) {
                    ctx.push_command(WindowCommand::BeginDrag);
                    return EventResponse::HANDLED;
                }
            }
        }
        EventResponse {
            handled: repaint,
            needs_repaint: repaint,
        }
    }

    fn on_timer(&mut self, _hwnd: HWND, timer_id: usize) -> bool {
        if timer_id != TIMER_REMOTE_FRAME {
            return false;
        }
        let seq = self.client.frame_seq();
        let connected = self.client.is_connected();
        let st = self.client.status_text();
        let changed = seq != self.last_seq || connected != self.last_connected || st != self.last_status;
        if changed {
            self.last_seq = seq;
            self.last_connected = connected;
            self.last_status = st;
            return true;
        }
        false
    }

    fn on_close_requested(&mut self) -> bool {
        if let Some(cb) = self.on_closed.borrow_mut().take() {
            cb();
        }
        false
    }
}

impl Drop for RemoteViewerDelegate {
    fn drop(&mut self) {
        if let Some(cb) = self.on_closed.borrow_mut().take() {
            cb();
        }
        let _ = KillTimer;
    }
}
