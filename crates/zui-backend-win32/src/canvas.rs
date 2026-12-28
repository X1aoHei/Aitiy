use windows::core::HSTRING;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN,
    D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1, D2D1_QUADRATIC_BEZIER_SEGMENT,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_ITALIC,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_LIGHT, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_FONT_WEIGHT_SEMI_LIGHT,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS,
    DWRITE_TEXT_RANGE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows_numerics::{Matrix3x2, Vector2};
use zui_core::{Color, CornerRadius, Point, Rect};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextMetrics, TextStyle};

use crate::graphics::{CachedBitmap, NativeGraphicsDevice, TextFormatKey};

pub struct D2DCanvas<'a> {
    ctx: &'a ID2D1DeviceContext,
    device: &'a NativeGraphicsDevice,
    brush: Option<&'a ID2D1SolidColorBrush>,
    cached_bitmaps: &'a mut Vec<CachedBitmap>,
}

impl<'a> D2DCanvas<'a> {
    pub(crate) fn new(
        ctx: &'a ID2D1DeviceContext,
        device: &'a NativeGraphicsDevice,
        brush: Option<&'a ID2D1SolidColorBrush>,
        cached_bitmaps: &'a mut Vec<CachedBitmap>,
    ) -> Self {
        Self {
            ctx,
            device,
            brush,
            cached_bitmaps,
        }
    }

    fn brush_with(&self, color: Color) -> Option<&ID2D1SolidColorBrush> {
        let brush = self.brush?;
        unsafe {
            brush.SetColor(&to_d2d_color(color));
        }
        Some(brush)
    }

    fn resolve_family_and_weight<'b>(&'b self, style: &'b TextStyle) -> (&'b str, DWRITE_FONT_WEIGHT) {
        let is_ui_alias = matches!(
            style.font_family.as_str(),
            "" | "Microsoft YaHei UI" | "Microsoft YaHei" | "Segoe UI"
        );
        let is_mono_alias = style.font_family == "Consolas";

        let family: &str = if is_ui_alias {
            self.device.ui_font_family.as_str()
        } else if is_mono_alias {
            self.device.mono_font_family.as_str()
        } else {
            style.font_family.as_str()
        };

        let weight = if is_ui_alias || is_mono_alias {
            // Optical size-adaptive sleek weight: genuinely slender Light (300) for standard &
            // heading sizes, SemiLight (350) for tiny captions (<11.5px) to stay crisp at 96 DPI.
            match style.weight {
                FontWeight::Light => DWRITE_FONT_WEIGHT_LIGHT,
                FontWeight::Regular => {
                    if style.font_size >= 11.5 {
                        DWRITE_FONT_WEIGHT_LIGHT
                    } else {
                        DWRITE_FONT_WEIGHT_SEMI_LIGHT
                    }
                }
                FontWeight::Medium => DWRITE_FONT_WEIGHT_SEMI_LIGHT,
                FontWeight::SemiBold => DWRITE_FONT_WEIGHT_NORMAL,
                FontWeight::Bold => DWRITE_FONT_WEIGHT_BOLD,
            }
        } else {
            match style.weight {
                FontWeight::Light => DWRITE_FONT_WEIGHT_LIGHT,
                FontWeight::Regular => DWRITE_FONT_WEIGHT_NORMAL,
                FontWeight::Medium => DWRITE_FONT_WEIGHT_MEDIUM,
                FontWeight::SemiBold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
                FontWeight::Bold => DWRITE_FONT_WEIGHT_BOLD,
            }
        };
        (family, weight)
    }

    fn get_text_format(&self, style: &TextStyle) -> Option<IDWriteTextFormat> {
        let (resolved_family, dwrite_weight) = self.resolve_family_and_weight(style);
        let align_id = match style.align {
            TextAlign::Leading => 0,
            TextAlign::Center => 1,
            TextAlign::Trailing => 2,
        };
        let key = TextFormatKey {
            family: resolved_family.to_string(),
            size_bits: style.font_size.to_bits(),
            weight: dwrite_weight.0 as u16,
            italic: style.italic,
            align: align_id,
            top_aligned: style.top_aligned,
        };

        self.device.get_or_create_text_format(key, |dwrite| {
            let family = HSTRING::from(resolved_family);
            let locale = HSTRING::from("zh-CN");
            let font_style = if style.italic {
                DWRITE_FONT_STYLE_ITALIC
            } else {
                DWRITE_FONT_STYLE_NORMAL
            };
            unsafe {
                let fmt = dwrite
                    .CreateTextFormat(
                        &family,
                        None,
                        dwrite_weight,
                        font_style,
                        DWRITE_FONT_STRETCH_NORMAL,
                        style.font_size,
                        &locale,
                    )
                    .ok()?;

                let align = match style.align {
                    TextAlign::Leading => DWRITE_TEXT_ALIGNMENT_LEADING,
                    TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                    TextAlign::Trailing => DWRITE_TEXT_ALIGNMENT_TRAILING,
                };
                let _ = fmt.SetTextAlignment(align);
                let _ = fmt.SetParagraphAlignment(if style.top_aligned {
                    DWRITE_PARAGRAPH_ALIGNMENT_NEAR
                } else {
                    DWRITE_PARAGRAPH_ALIGNMENT_CENTER
                });
                Some(fmt)
            }
        })
    }
}

impl CanvasBackend for D2DCanvas<'_> {
    fn clear(&mut self, color: Color) {
        unsafe {
            self.ctx.Clear(Some(&to_d2d_color(color)));
        }
    }

    fn fill_rect(&mut self, rect: Rect, color: Color) {
        if let Some(brush) = self.brush_with(color) {
            unsafe {
                self.ctx.FillRectangle(&to_d2d_rect(rect), brush);
            }
        }
    }

    fn stroke_rect(&mut self, rect: Rect, color: Color, stroke_width: f32) {
        if let Some(brush) = self.brush_with(color) {
            unsafe {
                self.ctx
                    .DrawRectangle(&to_d2d_rect(rect), brush, stroke_width, None);
            }
        }
    }

    fn fill_rounded_rect(&mut self, rect: Rect, radius: CornerRadius, color: Color) {
        if let Some(brush) = self.brush_with(color) {
            let rr = D2D1_ROUNDED_RECT {
                rect: to_d2d_rect(rect),
                radiusX: radius.radius_x,
                radiusY: radius.radius_y,
            };
            unsafe {
                self.ctx.FillRoundedRectangle(&rr, brush);
            }
        }
    }

    fn stroke_rounded_rect(
        &mut self,
        rect: Rect,
        radius: CornerRadius,
        color: Color,
        stroke_width: f32,
    ) {
        if let Some(brush) = self.brush_with(color) {
            let rr = D2D1_ROUNDED_RECT {
                rect: to_d2d_rect(rect),
                radiusX: radius.radius_x,
                radiusY: radius.radius_y,
            };
            unsafe {
                self.ctx
                    .DrawRoundedRectangle(&rr, brush, stroke_width, None);
            }
        }
    }

    fn fill_circle(&mut self, center: Point, radius: f32, color: Color) {
        if let Some(brush) = self.brush_with(color) {
            let ellipse = D2D1_ELLIPSE {
                point: Vector2::new(center.x, center.y),
                radiusX: radius,
                radiusY: radius,
            };
            unsafe {
                self.ctx.FillEllipse(&ellipse, brush);
            }
        }
    }

    fn stroke_circle(&mut self, center: Point, radius: f32, color: Color, stroke_width: f32) {
        if let Some(brush) = self.brush_with(color) {
            let ellipse = D2D1_ELLIPSE {
                point: Vector2::new(center.x, center.y),
                radiusX: radius,
                radiusY: radius,
            };
            unsafe {
                self.ctx.DrawEllipse(&ellipse, brush, stroke_width, None);
            }
        }
    }

    fn draw_line(&mut self, from: Point, to: Point, color: Color, stroke_width: f32) {
        if let Some(brush) = self.brush_with(color) {
            unsafe {
                self.ctx.DrawLine(
                    Vector2::new(from.x, from.y),
                    Vector2::new(to.x, to.y),
                    brush,
                    stroke_width,
                    None,
                );
            }
        }
    }

    fn draw_polyline(&mut self, points: &[Point], color: Color, stroke_width: f32) {
        if points.len() < 2 {
            return;
        }
        let Some(brush) = self.brush_with(color) else {
            return;
        };
        unsafe {
            let Ok(geometry) = self.device.d2d_factory.CreatePathGeometry() else {
                return;
            };
            let Ok(sink) = geometry.Open() else {
                return;
            };
            sink.BeginFigure(
                Vector2::new(points[0].x, points[0].y),
                D2D1_FIGURE_BEGIN_HOLLOW,
            );
            if points.len() == 2 {
                sink.AddLine(Vector2::new(points[1].x, points[1].y));
            } else {
                // Quadratic Bezier midpoint smoothing for silky-smooth gesture trails
                for i in 1..(points.len() - 1) {
                    let ctrl = points[i];
                    let next = points[i + 1];
                    let mid = Vector2::new((ctrl.x + next.x) * 0.5, (ctrl.y + next.y) * 0.5);
                    sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
                        point1: Vector2::new(ctrl.x, ctrl.y),
                        point2: mid,
                    });
                }
                let last = points[points.len() - 1];
                sink.AddLine(Vector2::new(last.x, last.y));
            }
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            if sink.Close().is_ok() {
                self.ctx.DrawGeometry(
                    &geometry,
                    brush,
                    stroke_width,
                    self.device.round_stroke.as_ref(),
                );
            }
        }
    }

    fn stroke_ellipse(&mut self, rect: Rect, color: Color, stroke_width: f32) {
        if let Some(brush) = self.brush_with(color) {
            let ellipse = D2D1_ELLIPSE {
                point: Vector2::new(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5),
                radiusX: (rect.width * 0.5).abs(),
                radiusY: (rect.height * 0.5).abs(),
            };
            unsafe {
                self.ctx.DrawEllipse(&ellipse, brush, stroke_width, None);
            }
        }
    }

    fn draw_image_bgra(
        &mut self,
        pixels: &[u8],
        img_width: u32,
        img_height: u32,
        dst: Rect,
        opacity: f32,
    ) {
        if img_width == 0 || img_height == 0 {
            return;
        }
        let expected = (img_width as usize) * (img_height as usize) * 4;
        if pixels.len() < expected {
            return;
        }

        let ptr = pixels.as_ptr() as usize;
        let len = pixels.len();
        let content_hash = quick_pixel_hash(&pixels[..expected]);

        // 1. Exact cache hit (same pointer, size, dimensions, and content hash)
        let mut hit_idx = self.cached_bitmaps.iter().position(|c| {
            c.ptr == ptr
                && c.len == len
                && c.width == img_width
                && c.height == img_height
                && c.content_hash == content_hash
        });

        // 2. Same pointer & dimensions with updated pixels (e.g. live long-screenshot preview or
        //    remote screen frame): update existing GPU texture in-place via CopyFromMemory!
        if hit_idx.is_none() {
            if let Some(pos) = self
                .cached_bitmaps
                .iter()
                .position(|c| c.ptr == ptr && c.width == img_width && c.height == img_height)
            {
                let ok = unsafe {
                    self.cached_bitmaps[pos]
                        .bitmap
                        .CopyFromMemory(
                            None,
                            pixels.as_ptr() as *const std::ffi::c_void,
                            img_width * 4,
                        )
                        .is_ok()
                };
                if ok {
                    self.cached_bitmaps[pos].len = len;
                    self.cached_bitmaps[pos].content_hash = content_hash;
                    hit_idx = Some(pos);
                } else {
                    self.cached_bitmaps.remove(pos);
                }
            }
        }

        // 3. Cache miss: upload new GPU bitmap (capped at 12 slots with FIFO eviction to bound VRAM)
        if hit_idx.is_none() {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let size = D2D_SIZE_U {
                width: img_width,
                height: img_height,
            };
            unsafe {
                if let Ok(bitmap) = self.ctx.CreateBitmap(
                    size,
                    Some(pixels.as_ptr() as *const std::ffi::c_void),
                    img_width * 4,
                    &props,
                ) {
                    if self.cached_bitmaps.len() >= 8 {
                        self.cached_bitmaps.remove(0);
                    }
                    self.cached_bitmaps.push(CachedBitmap {
                        ptr,
                        len,
                        width: img_width,
                        height: img_height,
                        content_hash,
                        bitmap,
                    });
                    hit_idx = Some(self.cached_bitmaps.len() - 1);
                } else {
                    return;
                }
            }
        }

        if let Some(idx) = hit_idx {
            let d2d_dst = to_d2d_rect(dst);
            unsafe {
                self.ctx.DrawBitmap(
                    &self.cached_bitmaps[idx].bitmap,
                    Some(&d2d_dst),
                    opacity.clamp(0.0, 1.0),
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    None,
                    None,
                );
            }
        }
    }

    fn draw_text(&mut self, text: &str, bounds: Rect, style: &TextStyle) {
        let Some(fmt) = self.get_text_format(style) else {
            return;
        };
        let wide: Vec<u16> = text.encode_utf16().collect();
        if wide.is_empty() {
            return;
        }

        // Use IDWriteTextLayout when underline OR radial outline is active so glyph outlines
        // and underlines render cleanly with zero notch artifacts (SnowAir-grade crisp stroke).
        if style.underline || style.outline.is_some() {
            let layout_opt = unsafe {
                self.device.dwrite_factory.CreateTextLayout(
                    &wide,
                    &fmt,
                    bounds.width.max(1.0),
                    bounds.height.max(1.0),
                )
            }
            .ok();

            if let Some(layout) = layout_opt {
                if style.underline {
                    unsafe {
                        let _ = layout.SetUnderline(
                            true,
                            DWRITE_TEXT_RANGE {
                                startPosition: 0,
                                length: wide.len() as u32,
                            },
                        );
                    }
                }
                let opts = if style.top_aligned {
                    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT | D2D1_DRAW_TEXT_OPTIONS_CLIP
                } else {
                    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT
                };

                if let Some(outline) = style.outline {
                    if let Some(brush) = self.brush_with(outline.color) {
                        let d = outline.width.clamp(0.8, 12.0);
                        // Smooth 16-angle outer ring (+ inner ring when stroke is thick)
                        let rings: &[f32] = if d > 2.4 { &[d * 0.55, d] } else { &[d] };
                        let steps: usize = if d > 2.0 { 16 } else { 12 };
                        for &radius in rings {
                            for i in 0..steps {
                                let ang = (i as f32) * std::f32::consts::TAU / (steps as f32);
                                let dx = ang.cos() * radius;
                                let dy = ang.sin() * radius;
                                unsafe {
                                    self.ctx.DrawTextLayout(
                                        Vector2 {
                                            X: bounds.x + dx,
                                            Y: bounds.y + dy,
                                        },
                                        &layout,
                                        brush,
                                        D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                                    );
                                }
                            }
                        }
                    }
                }

                if let Some(brush) = self.brush_with(style.color) {
                    unsafe {
                        self.ctx.DrawTextLayout(
                            Vector2 {
                                X: bounds.x,
                                Y: bounds.y,
                            },
                            &layout,
                            brush,
                            opts,
                        );
                    }
                }
                return;
            }
        }

        if let Some(brush) = self.brush_with(style.color) {
            let r = to_d2d_rect(bounds);
            let opts = if style.top_aligned {
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT | D2D1_DRAW_TEXT_OPTIONS_CLIP
            } else {
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT
            };
            unsafe {
                self.ctx.DrawText(
                    &wide,
                    &fmt,
                    &r,
                    brush,
                    opts,
                    windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        }
    }

    fn measure_text(&mut self, text: &str, max_width: f32, style: &TextStyle) -> TextMetrics {
        let Some(fmt) = self.get_text_format(style) else {
            return TextMetrics::default();
        };
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self
                .device
                .dwrite_factory
                .CreateTextLayout(&wide, &fmt, max_width.max(1.0), 10_000.0)
            else {
                return TextMetrics::default();
            };
            let mut metrics = DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut metrics).is_ok() {
                TextMetrics {
                    width: metrics.widthIncludingTrailingWhitespace,
                    height: metrics.height,
                }
            } else {
                TextMetrics::default()
            }
        }
    }

    fn push_clip_rect(&mut self, rect: Rect) {
        unsafe {
            self.ctx
                .PushAxisAlignedClip(&to_d2d_rect(rect), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
    }

    fn pop_clip(&mut self) {
        unsafe {
            self.ctx.PopAxisAlignedClip();
        }
    }

    fn push_opacity(&mut self, opacity: f32, bounds: Rect) {
        let params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: to_d2d_rect(bounds),
            geometricMask: std::mem::ManuallyDrop::new(None),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity: opacity.clamp(0.0, 1.0),
            opacityBrush: std::mem::ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        unsafe {
            self.ctx.PushLayer(&params, None);
        }
    }

    fn pop_opacity(&mut self) {
        unsafe {
            self.ctx.PopLayer();
        }
    }
}

fn to_d2d_color(c: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    }
}

fn to_d2d_rect(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.right(),
        bottom: r.bottom(),
    }
}

/// Fast sampled 64-bit FNV-1a fingerprint (~128 samples across the buffer, < 0.002ms)
/// to detect pixel updates even when the heap allocator reuses the exact same `Vec<u8>` address.
fn quick_pixel_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325 ^ (bytes.len() as u64);
    let len = bytes.len();
    if len == 0 {
        return hash;
    }
    let step = (len / 128).max(1);
    let mut i = 0;
    while i < len {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
        i += step;
    }
    hash ^= bytes[len - 1] as u64;
    hash.wrapping_mul(0x0000_0100_0000_01B3)
}
