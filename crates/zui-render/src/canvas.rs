use zui_core::{Color, CornerRadius, Point, Rect};

use crate::{TextMetrics, TextStyle};

/// Cross-platform 2D native canvas abstraction.
/// Implemented by `zui-backend-win32` (Direct2D + DirectWrite) and future macOS/software backends.
pub trait CanvasBackend {
    fn clear(&mut self, color: Color);

    fn fill_rect(&mut self, rect: Rect, color: Color);
    fn stroke_rect(&mut self, rect: Rect, color: Color, stroke_width: f32);

    fn fill_rounded_rect(&mut self, rect: Rect, radius: CornerRadius, color: Color);
    fn stroke_rounded_rect(
        &mut self,
        rect: Rect,
        radius: CornerRadius,
        color: Color,
        stroke_width: f32,
    );

    fn fill_circle(&mut self, center: Point, radius: f32, color: Color);
    fn stroke_circle(&mut self, center: Point, radius: f32, color: Color, stroke_width: f32);

    fn draw_line(&mut self, from: Point, to: Point, color: Color, stroke_width: f32);
    fn draw_polyline(&mut self, points: &[Point], color: Color, stroke_width: f32);

    fn stroke_ellipse(&mut self, rect: Rect, color: Color, stroke_width: f32);

    /// Draws an opaque or premultiplied BGRA32 image buffer into `dst`.
    fn draw_image_bgra(
        &mut self,
        pixels: &[u8],
        img_width: u32,
        img_height: u32,
        dst: Rect,
        opacity: f32,
    );

    fn draw_text(&mut self, text: &str, bounds: Rect, style: &TextStyle);
    fn measure_text(&mut self, text: &str, max_width: f32, style: &TextStyle) -> TextMetrics;

    fn push_clip_rect(&mut self, rect: Rect);
    fn pop_clip(&mut self);

    fn push_opacity(&mut self, opacity: f32, bounds: Rect);
    fn pop_opacity(&mut self);
}
