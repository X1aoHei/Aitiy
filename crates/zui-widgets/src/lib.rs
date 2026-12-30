use zui_core::{
    BoxConstraints, Color, CornerRadius, CursorIcon, EdgeInsets, Event, EventCtx, EventResponse,
    MouseButton, MouseEventKind, Point, Rect, Size,
};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextStyle};

/// Core declarative widget trait for the `zui` UI engine.
pub trait Widget {
    fn layout(&mut self, constraints: BoxConstraints, canvas: &mut dyn CanvasBackend) -> Size;
    fn paint(&self, canvas: &mut dyn CanvasBackend, bounds: Rect);
    fn on_event(&mut self, _event: &Event, _bounds: Rect, _ctx: &mut EventCtx) -> EventResponse {
        EventResponse::IGNORED
    }
}

/// Crisp DPI-independent geometric vector icons rendered directly via `CanvasBackend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    Camera,
    ScrollDown,
    ScrollRight,
    RectTool,
    EllipseTool,
    ArrowTool,
    PenTool,
    Undo,
    Ocr,
    QrCode,
    Pin,
    Copy,
    Save,
    Close,
    Minimize,
    Pause,
    Play,
    Speed,
    Code,
    ScreenShare,
    Spotlight,
    Theme,
    Power,
    Search,
    Base64,
    Filter,
    Trash,
    Star,
    Image,
    Plus,
    TextTool,
    StepNumber,
    MosaicTool,
    EraserTool,
    Eye,
}

/// Renders a crisp `IconKind` centered inside `rect` with `color`.
pub fn paint_icon(canvas: &mut dyn CanvasBackend, icon: IconKind, rect: Rect, color: Color) {
    let s = rect.width.min(rect.height).max(8.0);
    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;
    let r = s * 0.5;
    let sw = (s * 0.11).clamp(1.3, 2.2);

    match icon {
        IconKind::Camera => {
            let body = Rect::new(cx - r * 0.82, cy - r * 0.52, s * 0.82, s * 0.62);
            canvas.stroke_rounded_rect(body, CornerRadius::uniform(s * 0.14), color, sw);
            canvas.fill_rounded_rect(
                Rect::new(cx - r * 0.34, cy - r * 0.74, s * 0.34, s * 0.16),
                CornerRadius::uniform(s * 0.05),
                color,
            );
            canvas.stroke_circle(Point::new(cx, cy + r * 0.08), r * 0.28, color, sw);
        }
        IconKind::ScrollDown => {
            canvas.stroke_rounded_rect(
                Rect::new(cx - r * 0.62, cy - r * 0.78, s * 0.62, s * 0.78),
                CornerRadius::uniform(s * 0.12),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx, cy - r * 0.38),
                Point::new(cx, cy + r * 0.38),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx - r * 0.28, cy + r * 0.12),
                Point::new(cx, cy + r * 0.42),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx + r * 0.28, cy + r * 0.12),
                Point::new(cx, cy + r * 0.42),
                color,
                sw,
            );
        }
        IconKind::ScrollRight => {
            canvas.stroke_rounded_rect(
                Rect::new(cx - r * 0.78, cy - r * 0.62, s * 0.78, s * 0.62),
                CornerRadius::uniform(s * 0.12),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx - r * 0.38, cy),
                Point::new(cx + r * 0.38, cy),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx + r * 0.12, cy - r * 0.28),
                Point::new(cx + r * 0.42, cy),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx + r * 0.12, cy + r * 0.28),
                Point::new(cx + r * 0.42, cy),
                color,
                sw,
            );
        }
        IconKind::RectTool => {
            canvas.stroke_rounded_rect(
                Rect::new(cx - r * 0.72, cy - r * 0.56, s * 0.72, s * 0.56),
                CornerRadius::uniform(s * 0.08),
                color,
                sw,
            );
        }
        IconKind::EllipseTool => {
            canvas.stroke_ellipse(
                Rect::new(cx - r * 0.74, cy - r * 0.56, s * 0.74, s * 0.56),
                color,
                sw,
            );
        }
        IconKind::ArrowTool => {
            let p0 = Point::new(cx - r * 0.65, cy + r * 0.62);
            let p1 = Point::new(cx + r * 0.65, cy - r * 0.62);
            canvas.draw_line(p0, p1, color, sw);
            canvas.draw_line(p1, Point::new(cx + r * 0.05, cy - r * 0.62), color, sw);
            canvas.draw_line(p1, Point::new(cx + r * 0.65, cy - r * 0.05), color, sw);
        }
        IconKind::PenTool => {
            let pts = [
                Point::new(cx - r * 0.68, cy + r * 0.58),
                Point::new(cx - r * 0.22, cy - r * 0.25),
                Point::new(cx + r * 0.24, cy + r * 0.22),
                Point::new(cx + r * 0.68, cy - r * 0.55),
            ];
            canvas.draw_polyline(&pts, color, sw);
        }
        IconKind::Undo => {
            // Left-pointing curved undo arrow
            let pts = [
                Point::new(cx - r * 0.62, cy - r * 0.18),
                Point::new(cx + r * 0.22, cy - r * 0.18),
                Point::new(cx + r * 0.62, cy + r * 0.12),
                Point::new(cx + r * 0.26, cy + r * 0.56),
            ];
            canvas.draw_polyline(&pts, color, sw);
            let tip = Point::new(cx - r * 0.66, cy - r * 0.18);
            canvas.draw_line(tip, Point::new(cx - r * 0.28, cy - r * 0.52), color, sw);
            canvas.draw_line(tip, Point::new(cx - r * 0.28, cy + r * 0.16), color, sw);
        }
        IconKind::Ocr => {
            // Viewfinder brackets + "T" text mark
            let a = r * 0.34;
            let b = r * 0.78;
            for (p1, p2) in [
                (Point::new(cx - b, cy - b), Point::new(cx - b + a, cy - b)),
                (Point::new(cx - b, cy - b), Point::new(cx - b, cy - b + a)),
                (Point::new(cx + b, cy - b), Point::new(cx + b - a, cy - b)),
                (Point::new(cx + b, cy - b), Point::new(cx + b, cy - b + a)),
                (Point::new(cx - b, cy + b), Point::new(cx - b + a, cy + b)),
                (Point::new(cx - b, cy + b), Point::new(cx - b, cy + b - a)),
                (Point::new(cx + b, cy + b), Point::new(cx + b - a, cy + b)),
                (Point::new(cx + b, cy + b), Point::new(cx + b, cy + b - a)),
            ] {
                canvas.draw_line(p1, p2, color, sw * 0.9);
            }
            canvas.draw_line(
                Point::new(cx - r * 0.36, cy - r * 0.28),
                Point::new(cx + r * 0.36, cy - r * 0.28),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx, cy - r * 0.28),
                Point::new(cx, cy + r * 0.38),
                color,
                sw,
            );
        }
        IconKind::QrCode => {
            let q = s * 0.30;
            canvas.stroke_rect(Rect::new(cx - r * 0.72, cy - r * 0.72, q, q), color, sw * 0.9);
            canvas.stroke_rect(
                Rect::new(cx + r * 0.72 - q, cy - r * 0.72, q, q),
                color,
                sw * 0.9,
            );
            canvas.stroke_rect(
                Rect::new(cx - r * 0.72, cy + r * 0.72 - q, q, q),
                color,
                sw * 0.9,
            );
            canvas.fill_rect(Rect::new(cx + r * 0.14, cy + r * 0.14, s * 0.15, s * 0.15), color);
            canvas.fill_rect(Rect::new(cx + r * 0.44, cy + r * 0.44, s * 0.15, s * 0.15), color);
        }
        IconKind::Pin => {
            canvas.stroke_circle(Point::new(cx + r * 0.16, cy - r * 0.22), r * 0.38, color, sw);
            canvas.draw_line(
                Point::new(cx - r * 0.10, cy + r * 0.06),
                Point::new(cx - r * 0.66, cy + r * 0.66),
                color,
                sw,
            );
        }
        IconKind::Copy => {
            canvas.stroke_rounded_rect(
                Rect::new(cx - r * 0.26, cy - r * 0.30, s * 0.52, s * 0.62),
                CornerRadius::uniform(s * 0.08),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx - r * 0.64, cy - r * 0.64),
                Point::new(cx + r * 0.16, cy - r * 0.64),
                color,
                sw * 0.9,
            );
            canvas.draw_line(
                Point::new(cx - r * 0.64, cy - r * 0.64),
                Point::new(cx - r * 0.64, cy + r * 0.24),
                color,
                sw * 0.9,
            );
        }
        IconKind::Save => {
            canvas.stroke_rounded_rect(
                Rect::new(cx - r * 0.68, cy - r * 0.68, s * 0.68, s * 0.68),
                CornerRadius::uniform(s * 0.10),
                color,
                sw,
            );
            canvas.stroke_rect(
                Rect::new(cx - r * 0.36, cy - r * 0.68, s * 0.36, s * 0.26),
                color,
                sw * 0.85,
            );
            canvas.stroke_rect(
                Rect::new(cx - r * 0.40, cy + r * 0.06, s * 0.40, s * 0.31),
                color,
                sw * 0.85,
            );
        }
        IconKind::Close => {
            let d = r * 0.56;
            canvas.draw_line(Point::new(cx - d, cy - d), Point::new(cx + d, cy + d), color, sw);
            canvas.draw_line(Point::new(cx + d, cy - d), Point::new(cx - d, cy + d), color, sw);
        }
        IconKind::Minimize => {
            canvas.draw_line(
                Point::new(cx - r * 0.58, cy),
                Point::new(cx + r * 0.58, cy),
                color,
                sw,
            );
        }
        IconKind::Pause => {
            let w = (s * 0.16).max(2.0);
            let h = s * 0.64;
            canvas.fill_rounded_rect(
                Rect::new(cx - r * 0.42, cy - h * 0.5, w, h),
                CornerRadius::uniform(1.0),
                color,
            );
            canvas.fill_rounded_rect(
                Rect::new(cx + r * 0.42 - w, cy - h * 0.5, w, h),
                CornerRadius::uniform(1.0),
                color,
            );
        }
        IconKind::Play => {
            let p1 = Point::new(cx - r * 0.42, cy - r * 0.58);
            let p2 = Point::new(cx + r * 0.58, cy);
            let p3 = Point::new(cx - r * 0.42, cy + r * 0.58);
            canvas.draw_line(p1, p2, color, sw);
            canvas.draw_line(p2, p3, color, sw);
            canvas.draw_line(p3, p1, color, sw);
        }
        IconKind::Speed => {
            canvas.stroke_circle(Point::new(cx, cy + r * 0.08), r * 0.68, color, sw);
            canvas.draw_line(
                Point::new(cx, cy + r * 0.08),
                Point::new(cx + r * 0.42, cy - r * 0.34),
                color,
                sw,
            );
            canvas.fill_circle(Point::new(cx, cy + r * 0.08), r * 0.14, color);
        }
        IconKind::Code => {
            // < / >
            canvas.draw_line(
                Point::new(cx - r * 0.34, cy - r * 0.42),
                Point::new(cx - r * 0.76, cy),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx - r * 0.76, cy),
                Point::new(cx - r * 0.34, cy + r * 0.42),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx + r * 0.34, cy - r * 0.42),
                Point::new(cx + r * 0.76, cy),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx + r * 0.76, cy),
                Point::new(cx + r * 0.34, cy + r * 0.42),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx + r * 0.14, cy - r * 0.52),
                Point::new(cx - r * 0.14, cy + r * 0.52),
                color,
                sw * 0.9,
            );
        }
        IconKind::ScreenShare => {
            canvas.stroke_rounded_rect(
                Rect::new(cx - r * 0.78, cy - r * 0.64, s * 0.78, s * 0.56),
                CornerRadius::uniform(s * 0.10),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx - r * 0.36, cy + r * 0.66),
                Point::new(cx + r * 0.36, cy + r * 0.66),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx, cy + r * 0.48),
                Point::new(cx, cy + r * 0.66),
                color,
                sw,
            );
        }
        IconKind::Spotlight => {
            canvas.stroke_circle(Point::new(cx, cy), r * 0.70, color, sw);
            canvas.fill_circle(Point::new(cx, cy), r * 0.24, color);
        }
        IconKind::Theme => {
            canvas.stroke_circle(Point::new(cx, cy), r * 0.48, color, sw);
            for (dx, dy) in [
                (0.0, -0.82),
                (0.0, 0.82),
                (-0.82, 0.0),
                (0.82, 0.0),
            ] {
                canvas.fill_circle(Point::new(cx + r * dx, cy + r * dy), r * 0.10, color);
            }
        }
        IconKind::Power => {
            canvas.stroke_circle(Point::new(cx, cy + r * 0.08), r * 0.58, color, sw);
            canvas.draw_line(
                Point::new(cx, cy - r * 0.74),
                Point::new(cx, cy - r * 0.04),
                color,
                sw,
            );
        }
        IconKind::Search => {
            canvas.stroke_circle(Point::new(cx - r * 0.14, cy - r * 0.14), r * 0.48, color, sw);
            canvas.draw_line(
                Point::new(cx + r * 0.22, cy + r * 0.22),
                Point::new(cx + r * 0.70, cy + r * 0.70),
                color,
                sw,
            );
        }
        IconKind::Base64 => {
            canvas.stroke_rounded_rect(
                Rect::new(cx - r * 0.74, cy - r * 0.52, s * 0.74, s * 0.52),
                CornerRadius::uniform(s * 0.12),
                color,
                sw,
            );
            canvas.fill_circle(Point::new(cx - r * 0.28, cy), r * 0.12, color);
            canvas.fill_circle(Point::new(cx, cy), r * 0.12, color);
            canvas.fill_circle(Point::new(cx + r * 0.28, cy), r * 0.12, color);
        }
        IconKind::Filter => {
            // Minimalist funnel icon matching reference top-right button
            let pts = [
                Point::new(cx - r * 0.70, cy - r * 0.56),
                Point::new(cx + r * 0.70, cy - r * 0.56),
                Point::new(cx + r * 0.18, cy + r * 0.04),
                Point::new(cx + r * 0.18, cy + r * 0.64),
                Point::new(cx - r * 0.18, cy + r * 0.48),
                Point::new(cx - r * 0.18, cy + r * 0.04),
                Point::new(cx - r * 0.70, cy - r * 0.56),
            ];
            canvas.draw_polyline(&pts, color, sw * 0.92);
        }
        IconKind::Trash => {
            // Clean trash can icon for circular hover delete button
            canvas.draw_line(
                Point::new(cx - r * 0.66, cy - r * 0.44),
                Point::new(cx + r * 0.66, cy - r * 0.44),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx - r * 0.24, cy - r * 0.68),
                Point::new(cx + r * 0.24, cy - r * 0.68),
                color,
                sw,
            );
            canvas.stroke_rounded_rect(
                Rect::new(cx - r * 0.50, cy - r * 0.44, s * 0.50, s * 0.58),
                CornerRadius::uniform(s * 0.08),
                color,
                sw * 0.95,
            );
            canvas.draw_line(
                Point::new(cx - r * 0.16, cy - r * 0.16),
                Point::new(cx - r * 0.16, cy + r * 0.44),
                color,
                sw * 0.8,
            );
            canvas.draw_line(
                Point::new(cx + r * 0.16, cy - r * 0.16),
                Point::new(cx + r * 0.16, cy + r * 0.44),
                color,
                sw * 0.8,
            );
        }
        IconKind::Star => {
            // 5-point star outline for favorite/pin hover button
            let mut pts = Vec::with_capacity(11);
            for i in 0..=10 {
                let angle = -std::f32::consts::FRAC_PI_2 + (i as f32) * std::f32::consts::PI / 5.0;
                let rad = if i % 2 == 0 { r * 0.74 } else { r * 0.34 };
                pts.push(Point::new(cx + rad * angle.cos(), cy + rad * angle.sin()));
            }
            canvas.draw_polyline(&pts, color, sw * 0.9);
        }
        IconKind::Image => {
            // Picture frame with mountain & sun matching reference image card header
            canvas.stroke_rounded_rect(
                Rect::new(cx - r * 0.74, cy - r * 0.62, s * 0.74, s * 0.62),
                CornerRadius::uniform(s * 0.12),
                color,
                sw * 0.92,
            );
            canvas.fill_circle(Point::new(cx - r * 0.28, cy - r * 0.18), r * 0.13, color);
            let mtn = [
                Point::new(cx - r * 0.56, cy + r * 0.42),
                Point::new(cx - r * 0.06, cy - r * 0.04),
                Point::new(cx + r * 0.22, cy + r * 0.22),
                Point::new(cx + r * 0.40, cy + r * 0.08),
                Point::new(cx + r * 0.58, cy + r * 0.42),
            ];
            canvas.draw_polyline(&mtn, color, sw * 0.85);
        }
        IconKind::Plus => {
            let d = r * 0.52;
            canvas.draw_line(Point::new(cx - d, cy), Point::new(cx + d, cy), color, sw);
            canvas.draw_line(Point::new(cx, cy - d), Point::new(cx, cy + d), color, sw);
        }
        IconKind::TextTool => {
            // Crisp serif "T" icon
            let top = cy - r * 0.62;
            let bot = cy + r * 0.66;
            let hw = r * 0.64;
            canvas.draw_line(Point::new(cx - hw, top), Point::new(cx + hw, top), color, sw);
            canvas.draw_line(
                Point::new(cx - hw, top),
                Point::new(cx - hw, top + r * 0.24),
                color,
                sw * 0.9,
            );
            canvas.draw_line(
                Point::new(cx + hw, top),
                Point::new(cx + hw, top + r * 0.24),
                color,
                sw * 0.9,
            );
            canvas.draw_line(Point::new(cx, top), Point::new(cx, bot), color, sw);
            canvas.draw_line(
                Point::new(cx - r * 0.30, bot),
                Point::new(cx + r * 0.30, bot),
                color,
                sw * 0.9,
            );
        }
        IconKind::StepNumber => {
            // Circled "1" badge icon (①)
            canvas.stroke_circle(Point::new(cx, cy), r * 0.74, color, sw);
            canvas.draw_line(
                Point::new(cx + r * 0.03, cy - r * 0.36),
                Point::new(cx + r * 0.03, cy + r * 0.38),
                color,
                sw,
            );
            canvas.draw_line(
                Point::new(cx - r * 0.18, cy - r * 0.20),
                Point::new(cx + r * 0.04, cy - r * 0.38),
                color,
                sw * 0.9,
            );
            canvas.draw_line(
                Point::new(cx - r * 0.20, cy + r * 0.38),
                Point::new(cx + r * 0.24, cy + r * 0.38),
                color,
                sw * 0.85,
            );
        }
        IconKind::MosaicTool => {
            // 3x3 mosaic checkerboard grid icon
            let cell = s * 0.23;
            let start_x = cx - cell * 1.5;
            let start_y = cy - cell * 1.5;
            for gy in 0..3 {
                for gx in 0..3 {
                    let cr = Rect::new(
                        start_x + gx as f32 * cell,
                        start_y + gy as f32 * cell,
                        cell - 0.6,
                        cell - 0.6,
                    );
                    if (gx + gy) % 2 == 0 {
                        canvas.fill_rect(cr, color);
                    } else {
                        canvas.fill_rect(cr, color.with_alpha(0.32));
                    }
                }
            }
            canvas.stroke_rect(
                Rect::new(start_x - 0.5, start_y - 0.5, cell * 3.0 + 0.4, cell * 3.0 + 0.4),
                color.with_alpha(0.7),
                0.9,
            );
        }
        IconKind::EraserTool => {
            // Angled eraser block with bottom baseline
            let body = [
                Point::new(cx - r * 0.66, cy + r * 0.18),
                Point::new(cx - r * 0.02, cy - r * 0.56),
                Point::new(cx + r * 0.68, cy - r * 0.02),
                Point::new(cx + r * 0.14, cy + r * 0.58),
                Point::new(cx - r * 0.34, cy + r * 0.58),
                Point::new(cx - r * 0.66, cy + r * 0.18),
            ];
            canvas.draw_polyline(&body, color, sw * 0.95);
            canvas.draw_line(
                Point::new(cx - r * 0.28, cy - r * 0.20),
                Point::new(cx + r * 0.36, cy + r * 0.30),
                color,
                sw * 0.85,
            );
            canvas.draw_line(
                Point::new(cx - r * 0.30, cy + r * 0.64),
                Point::new(cx + r * 0.68, cy + r * 0.64),
                color.with_alpha(0.8),
                sw * 0.85,
            );
        }
        IconKind::Eye => {
            // Preview eye icon
            let top = [
                Point::new(cx - r * 0.78, cy),
                Point::new(cx - r * 0.36, cy - r * 0.44),
                Point::new(cx, cy - r * 0.54),
                Point::new(cx + r * 0.36, cy - r * 0.44),
                Point::new(cx + r * 0.78, cy),
            ];
            let bot = [
                Point::new(cx - r * 0.78, cy),
                Point::new(cx - r * 0.36, cy + r * 0.44),
                Point::new(cx, cy + r * 0.54),
                Point::new(cx + r * 0.36, cy + r * 0.44),
                Point::new(cx + r * 0.78, cy),
            ];
            canvas.draw_polyline(&top, color, sw * 0.95);
            canvas.draw_polyline(&bot, color, sw * 0.95);
            canvas.fill_circle(Point::new(cx, cy), r * 0.24, color);
        }
    }
}

pub struct TextWidget {
    pub content: String,
    pub style: TextStyle,
}

impl TextWidget {
    pub fn new(content: impl Into<String>, style: TextStyle) -> Self {
        Self {
            content: content.into(),
            style,
        }
    }
}

impl Widget for TextWidget {
    fn layout(&mut self, constraints: BoxConstraints, canvas: &mut dyn CanvasBackend) -> Size {
        let m = canvas.measure_text(&self.content, constraints.max_width, &self.style);
        constraints.constrain(Size::new(m.width.ceil(), m.height.ceil()))
    }

    fn paint(&self, canvas: &mut dyn CanvasBackend, bounds: Rect) {
        canvas.draw_text(&self.content, bounds, &self.style);
    }
}

pub struct Container {
    pub background: Option<Color>,
    pub border_color: Option<Color>,
    pub border_width: f32,
    pub radius: CornerRadius,
    pub padding: EdgeInsets,
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub child: Option<Box<dyn Widget>>,
    child_size: Size,
}

impl Container {
    pub fn new() -> Self {
        Self {
            background: None,
            border_color: None,
            border_width: 1.0,
            radius: CornerRadius::ZERO,
            padding: EdgeInsets::ZERO,
            width: None,
            height: None,
            child: None,
            child_size: Size::ZERO,
        }
    }
}

impl Default for Container {
    fn default() -> Self {
        Self::new()
    }
}

impl Widget for Container {
    fn layout(&mut self, constraints: BoxConstraints, canvas: &mut dyn CanvasBackend) -> Size {
        let max_w = self.width.unwrap_or(constraints.max_width).min(constraints.max_width);
        let max_h = self.height.unwrap_or(constraints.max_height).min(constraints.max_height);
        let inner = BoxConstraints::new(
            0.0,
            (max_w - self.padding.horizontal()).max(0.0),
            0.0,
            (max_h - self.padding.vertical()).max(0.0),
        );
        self.child_size = if let Some(child) = self.child.as_mut() {
            child.layout(inner, canvas)
        } else {
            Size::ZERO
        };

        let desired = Size::new(
            self.width
                .unwrap_or(self.child_size.width + self.padding.horizontal()),
            self.height
                .unwrap_or(self.child_size.height + self.padding.vertical()),
        );
        constraints.constrain(desired)
    }

    fn paint(&self, canvas: &mut dyn CanvasBackend, bounds: Rect) {
        if let Some(bg) = self.background {
            if self.radius.radius_x > 0.0 || self.radius.radius_y > 0.0 {
                canvas.fill_rounded_rect(bounds, self.radius, bg);
            } else {
                canvas.fill_rect(bounds, bg);
            }
        }
        if let Some(border) = self.border_color {
            if self.radius.radius_x > 0.0 || self.radius.radius_y > 0.0 {
                canvas.stroke_rounded_rect(bounds, self.radius, border, self.border_width);
            } else {
                canvas.stroke_rect(bounds, border, self.border_width);
            }
        }
        if let Some(child) = self.child.as_ref() {
            let content_bounds = bounds.inset(self.padding);
            child.paint(canvas, content_bounds);
        }
    }

    fn on_event(&mut self, event: &Event, bounds: Rect, ctx: &mut EventCtx) -> EventResponse {
        if let Some(child) = self.child.as_mut() {
            return child.on_event(event, bounds.inset(self.padding), ctx);
        }
        EventResponse::IGNORED
    }
}

/// Interactive rounded button widget supporting:
/// - Standard label button
/// - Inline `Icon + Label` button
/// - Stacked `Icon` over `Label` dock button (`stacked_icon = true`)
/// - Rich action card (`Icon badge + Title + Subtitle description`)
pub struct Button {
    pub label: String,
    pub subtitle: Option<String>,
    pub icon: Option<IconKind>,
    pub icon_badge_color: Option<Color>,
    pub stacked_icon: bool,
    pub bg: Color,
    pub bg_hover: Color,
    pub bg_pressed: Color,
    pub border_color: Option<Color>,
    pub text_color: Color,
    pub subtitle_color: Color,
    pub font_size: f32,
    pub radius: f32,
    pub hovered: bool,
    pub pressed: bool,
}

impl Button {
    pub fn new(label: impl Into<String>, bg: Color, bg_hover: Color, text_color: Color) -> Self {
        Self {
            label: label.into(),
            subtitle: None,
            icon: None,
            icon_badge_color: None,
            stacked_icon: false,
            bg,
            bg_hover,
            bg_pressed: bg_hover.with_alpha((bg_hover.a * 0.85).clamp(0.0, 1.0)),
            border_color: None,
            text_color,
            subtitle_color: Color::from_hex(0x94A3B8),
            font_size: 12.5,
            radius: 8.0,
            hovered: false,
            pressed: false,
        }
    }

    pub fn with_icon(mut self, icon: IconKind) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn with_stacked_icon(mut self, icon: IconKind) -> Self {
        self.icon = Some(icon);
        self.stacked_icon = true;
        self
    }

    pub fn with_subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn with_icon_badge(mut self, badge_color: Color) -> Self {
        self.icon_badge_color = Some(badge_color);
        self
    }

    pub fn with_border(mut self, border: Color) -> Self {
        self.border_color = Some(border);
        self
    }

    pub fn with_radius(mut self, radius: f32) -> Self {
        self.radius = radius;
        self
    }

    pub fn paint_at(&self, canvas: &mut dyn CanvasBackend, rect: Rect) {
        // Subtle 1px inward tactile compression on press without shifting sibling geometry
        let rect = if self.pressed {
            rect.inset(EdgeInsets::all(1.0))
        } else {
            rect
        };
        let fill = if self.pressed {
            self.bg_pressed
        } else if self.hovered {
            self.bg_hover
        } else {
            self.bg
        };
        if fill.a > 0.001 {
            canvas.fill_rounded_rect(rect, CornerRadius::uniform(self.radius), fill);
        }
        if let Some(border) = self.border_color {
            let bcol = if self.hovered {
                border.with_alpha((border.a + 0.25).min(1.0))
            } else {
                border
            };
            canvas.stroke_rounded_rect(rect, CornerRadius::uniform(self.radius), bcol, 1.0);
        } else if self.hovered && fill.a > 0.2 {
            canvas.stroke_rounded_rect(
                rect,
                CornerRadius::uniform(self.radius),
                Color::WHITE.with_alpha(0.22),
                1.0,
            );
        }

        // Mode 1: Rich action card (Icon badge + Title + Subtitle description)
        if let Some(sub) = self.subtitle.as_deref() {
            let mut text_x = rect.x + 12.0;
            if let Some(ic) = self.icon {
                let badge_s = (rect.height - 14.0).clamp(24.0, 32.0);
                let badge_rect = Rect::new(
                    rect.x + 10.0,
                    rect.y + (rect.height - badge_s) * 0.5,
                    badge_s,
                    badge_s,
                );
                let badge_bg = self
                    .icon_badge_color
                    .unwrap_or_else(|| Color::WHITE.with_alpha(0.16));
                canvas.fill_rounded_rect(badge_rect, CornerRadius::uniform(8.0), badge_bg);
                let icon_pad = badge_s * 0.22;
                paint_icon(
                    canvas,
                    ic,
                    Rect::new(
                        badge_rect.x + icon_pad,
                        badge_rect.y + icon_pad,
                        badge_s - icon_pad * 2.0,
                        badge_s - icon_pad * 2.0,
                    ),
                    Color::WHITE,
                );
                text_x = badge_rect.right() + 10.0;
            }
            let text_w = (rect.right() - text_x - 8.0).max(12.0);
            let title_h = rect.height * 0.46;
            canvas.draw_text(
                &self.label,
                Rect::new(text_x, rect.y + 7.0, text_w, title_h),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: self.font_size,
                    weight: FontWeight::Regular,
                    color: self.text_color,
                    align: TextAlign::Leading,
                    ..Default::default()
                },
            );
            canvas.draw_text(
                sub,
                Rect::new(text_x, rect.y + title_h + 4.0, text_w, rect.height - title_h - 9.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 10.5,
                    weight: FontWeight::Regular,
                    color: self.subtitle_color,
                    align: TextAlign::Leading,
                    ..Default::default()
                },
            );
            return;
        }

        // Mode 2: Stacked Icon-over-Label (compact floating dock button)
        if self.stacked_icon {
            if let Some(ic) = self.icon {
                let icon_s = 15.0;
                let icon_r = Rect::new(
                    rect.x + (rect.width - icon_s) * 0.5,
                    rect.y + 5.0,
                    icon_s,
                    icon_s,
                );
                paint_icon(canvas, ic, icon_r, self.text_color);
                if !self.label.is_empty() {
                    canvas.draw_text(
                        &self.label,
                        Rect::new(rect.x + 1.0, rect.y + 22.0, rect.width - 2.0, rect.height - 23.0),
                        &TextStyle {
                            font_family: "Microsoft YaHei UI".into(),
                            font_size: 10.2,
                            weight: FontWeight::Regular,
                            color: self.text_color.with_alpha(0.92),
                            align: TextAlign::Center,
                            ..Default::default()
                        },
                    );
                }
                return;
            }
        }

        // Mode 3: Icon-only or Horizontal Icon + Label
        if let Some(ic) = self.icon {
            let icon_s = (rect.height * 0.46).clamp(12.0, 16.0);
            if self.label.is_empty() {
                let ir = Rect::new(
                    rect.x + (rect.width - icon_s) * 0.5,
                    rect.y + (rect.height - icon_s) * 0.5,
                    icon_s,
                    icon_s,
                );
                paint_icon(canvas, ic, ir, self.text_color);
                return;
            }
            let style = TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: self.font_size,
                weight: FontWeight::Regular,
                color: self.text_color,
                align: TextAlign::Leading,
                ..Default::default()
            };
            let text_w = canvas.measure_text(&self.label, rect.width, &style).width;
            let gap = 5.0;
            let total_w = (icon_s + gap + text_w).min(rect.width - 8.0);
            let start_x = rect.x + (rect.width - total_w) * 0.5;
            let ir = Rect::new(start_x, rect.y + (rect.height - icon_s) * 0.5, icon_s, icon_s);
            paint_icon(canvas, ic, ir, self.text_color);
            canvas.draw_text(
                &self.label,
                Rect::new(
                    ir.right() + gap,
                    rect.y,
                    (rect.right() - (ir.right() + gap) - 4.0).max(4.0),
                    rect.height,
                ),
                &style,
            );
            return;
        }

        // Mode 4: Plain label button
        let style = TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: self.font_size,
            weight: FontWeight::Regular,
            color: self.text_color,
            align: TextAlign::Center,
            ..Default::default()
        };
        canvas.draw_text(&self.label, rect, &style);
    }

    /// Returns `(clicked, needs_repaint)`.
    pub fn handle_event(&mut self, event: &Event, rect: Rect, ctx: &mut EventCtx) -> (bool, bool) {
        let mut clicked = false;
        let mut repaint = false;
        if let Event::Mouse(m) = event {
            let inside = rect.contains(m.position);
            match m.kind {
                MouseEventKind::Move => {
                    if inside != self.hovered {
                        self.hovered = inside;
                        repaint = true;
                    }
                    if inside {
                        ctx.push_command(zui_core::WindowCommand::SetCursor(CursorIcon::Pointer));
                    }
                }
                MouseEventKind::Leave => {
                    if self.hovered || self.pressed {
                        self.hovered = false;
                        self.pressed = false;
                        repaint = true;
                    }
                }
                MouseEventKind::Down(MouseButton::Left) if inside => {
                    self.pressed = true;
                    repaint = true;
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    if self.pressed && inside {
                        clicked = true;
                    }
                    if self.pressed {
                        self.pressed = false;
                        repaint = true;
                    }
                }
                _ => {}
            }
        }
        (clicked, repaint)
    }
}

/// Interactive toggle switch widget mirroring `Switch@zui`.
pub struct Switch {
    pub checked: bool,
    pub hovered: bool,
    pub active_color: Color,
    pub inactive_color: Color,
    /// Animated thumb progress in `[0.0, 1.0]` (`0.0` = off, `1.0` = on).
    pub knob_t: f32,
}

impl Switch {
    pub fn new(checked: bool, active_color: Color, inactive_color: Color) -> Self {
        Self {
            checked,
            hovered: false,
            active_color,
            inactive_color,
            knob_t: if checked { 1.0 } else { 0.0 },
        }
    }

    /// Advances the 140 ms thumb & track transition. Returns `true` while still animating.
    pub fn step_anim(&mut self, dt_secs: f32) -> bool {
        let target = if self.checked { 1.0 } else { 0.0 };
        let diff = target - self.knob_t;
        if diff.abs() < 0.005 {
            self.knob_t = target;
            return false;
        }
        let step = (dt_secs / 0.14).clamp(0.02, 1.0);
        if diff > 0.0 {
            self.knob_t = (self.knob_t + step).min(1.0);
        } else {
            self.knob_t = (self.knob_t - step).max(0.0);
        }
        (target - self.knob_t).abs() >= 0.005
    }

    /// Returns `true` if `knob_t` has not yet settled on `checked`.
    pub fn is_animating(&self) -> bool {
        let target = if self.checked { 1.0 } else { 0.0 };
        (target - self.knob_t).abs() >= 0.005
    }

    pub fn paint_at(&self, canvas: &mut dyn CanvasBackend, rect: Rect) {
        let t = self.knob_t.clamp(0.0, 1.0);
        let ease = t * t * (3.0 - 2.0 * t);
        let track_color = Color::rgba(
            self.inactive_color.r + (self.active_color.r - self.inactive_color.r) * ease,
            self.inactive_color.g + (self.active_color.g - self.inactive_color.g) * ease,
            self.inactive_color.b + (self.active_color.b - self.inactive_color.b) * ease,
            self.inactive_color.a + (self.active_color.a - self.inactive_color.a) * ease,
        );
        let r = rect.height * 0.5;
        canvas.fill_rounded_rect(rect, CornerRadius::uniform(r), track_color);
        if self.hovered {
            canvas.stroke_rounded_rect(
                rect,
                CornerRadius::uniform(r),
                Color::WHITE.with_alpha(0.35),
                1.0,
            );
        }

        let knob_r = (rect.height - 6.0) * 0.5;
        let x0 = rect.x + r;
        let x1 = rect.right() - r;
        let knob_x = x0 + (x1 - x0) * ease;
        let knob_y = rect.y + r;
        canvas.fill_circle(Point::new(knob_x, knob_y), knob_r, Color::WHITE);
    }

    pub fn handle_event(&mut self, event: &Event, rect: Rect, ctx: &mut EventCtx) -> (bool, bool) {
        let mut toggled = false;
        let mut repaint = false;
        if let Event::Mouse(m) = event {
            let inside = rect.contains(m.position);
            match m.kind {
                MouseEventKind::Move => {
                    if inside != self.hovered {
                        self.hovered = inside;
                        repaint = true;
                    }
                    if inside {
                        ctx.push_command(zui_core::WindowCommand::SetCursor(CursorIcon::Pointer));
                    }
                }
                MouseEventKind::Leave => {
                    if self.hovered {
                        self.hovered = false;
                        repaint = true;
                    }
                }
                MouseEventKind::Down(MouseButton::Left) if inside => {
                    self.checked = !self.checked;
                    toggled = true;
                    repaint = true;
                }
                _ => {}
            }
        }
        (toggled, repaint)
    }
}
