use std::cell::RefCell;
use std::rc::Rc;

use aitiy_pin::PinItemState;
use aitiy_platform_win32::copy_bgra_to_clipboard;
use aitiy_screenshot::ScreenshotImage;
use tracing::info;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};
use zui_backend_win32::{D2DCanvas, Win32Window, WindowDelegate};
use zui_core::{
    Color, CornerRadius, Event, EventCtx, EventResponse, MouseButton, MouseEventKind, Rect, Size,
    WindowCommand,
};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextStyle, WindowConfig};

/// Floating topmost DirectComposition pin window (`Aitiy.Pin`).
pub struct PinWindowDelegate {
    state: PinItemState,
    hovered: bool,
    on_closed: Rc<RefCell<Option<Box<dyn FnOnce()>>>>,
}

impl PinWindowDelegate {
    pub fn spawn(
        image: ScreenshotImage,
        screen_x: i32,
        screen_y: i32,
        on_closed: Box<dyn FnOnce()>,
    ) -> Result<Rc<Win32Window>, zui_render::SurfaceError> {
        let w = image.width.max(48);
        let h = image.height.max(48);
        let delegate = Self {
            state: PinItemState::new(image),
            hovered: false,
            on_closed: Rc::new(RefCell::new(Some(on_closed))),
        };
        let win = Win32Window::create(
            WindowConfig {
                title: "Aitiy Pin".into(),
                class_name: "AitiyRS.Pin".into(),
                x: Some(screen_x),
                y: Some(screen_y),
                width: w,
                height: h,
                borderless: true,
                transparent: true,
                topmost: true,
                click_through: false,
                no_activate: false,
                tool_window: true,
                initially_visible: true,
                physical_bounds: true,
            },
            Box::new(delegate),
            false,
        )?;
        win.bring_to_topmost();
        info!(w, h, screen_x, screen_y, "Spawned Aitiy.Pin floating window (HWND_TOPMOST)");
        Ok(Rc::new(win))
    }
}

impl WindowDelegate for PinWindowDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, _dpi_scale: f32) {
        canvas.clear(Color::TRANSPARENT);

        let full = Rect::new(0.0, 0.0, size.width, size.height);
        canvas.draw_image_bgra(
            &self.state.image.bgra,
            self.state.image.width,
            self.state.image.height,
            full,
            self.state.opacity,
        );

        let border_col = if self.hovered {
            Color::from_hex(0x38BDF8)
        } else {
            Color::from_hex(0x38BDF8).with_alpha(0.55)
        };
        canvas.stroke_rect(
            Rect::new(1.0, 1.0, (size.width - 2.0).max(1.0), (size.height - 2.0).max(1.0)),
            border_col,
            2.0,
        );

        if self.hovered {
            let badge = Rect::new(8.0, 8.0, 152.0, 24.0);
            canvas.fill_rounded_rect(
                badge,
                CornerRadius::uniform(6.0),
                Color::from_hex(0x0F172A).with_alpha(0.82),
            );
            canvas.draw_text(
                &format!(
                    "{:.0}% · 透明度 {:.0}% · 右键关闭",
                    self.state.scale * 100.0,
                    self.state.opacity * 100.0
                ),
                badge,
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 10.5,
                    weight: FontWeight::Medium,
                    color: Color::WHITE,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        }
    }

    fn on_event(&mut self, event: &Event, _size: Size, ctx: &mut EventCtx) -> EventResponse {
        match event {
            Event::Mouse(m) => match m.kind {
                MouseEventKind::Move => {
                    if !self.hovered {
                        self.hovered = true;
                        return EventResponse::HANDLED;
                    }
                }
                MouseEventKind::Leave => {
                    if self.hovered {
                        self.hovered = false;
                        return EventResponse::HANDLED;
                    }
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    ctx.push_command(WindowCommand::BeginDrag);
                    return EventResponse::HANDLED;
                }
                MouseEventKind::Up(MouseButton::Right) => {
                    if let Some(cb) = self.on_closed.borrow_mut().take() {
                        cb();
                    }
                    ctx.push_command(WindowCommand::Close);
                    return EventResponse::HANDLED;
                }
                _ => {}
            },
            Event::Wheel(w) => {
                let ctrl_down =
                    unsafe { (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                if ctrl_down {
                    self.state.adjust_opacity(w.delta_y);
                } else {
                    self.state.zoom_by(w.delta_y);
                    let (pw, ph) = self.state.physical_size();
                    ctx.push_command(WindowCommand::ResizePhysical(pw, ph));
                }
                return EventResponse::HANDLED;
            }
            Event::Key(k) if k.is_down => {
                if k.vk_code == 0x1B {
                    // Esc closes pin
                    if let Some(cb) = self.on_closed.borrow_mut().take() {
                        cb();
                    }
                    ctx.push_command(WindowCommand::Close);
                    return EventResponse::HANDLED;
                }
                if k.vk_code == 0x43 {
                    let ctrl_down =
                        unsafe { (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                    if ctrl_down {
                        let _ = copy_bgra_to_clipboard(
                            self.state.image.width,
                            self.state.image.height,
                            &self.state.image.bgra,
                        );
                    }
                }
            }
            _ => {}
        }
        EventResponse::IGNORED
    }

    fn on_close_requested(&mut self) -> bool {
        if let Some(cb) = self.on_closed.borrow_mut().take() {
            cb();
        }
        false
    }
}
