use aitiy_screenshot::ScreenshotImage;
use zui_core::{Color, CornerRadius, Point, Rect};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextOutline, TextStyle};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnnotationTool {
    #[default]
    None,
    Rect,
    Ellipse,
    Arrow,
    Pen,
    Text,
    StepNumber,
    Mosaic,
    Eraser,
}

/// SnowAir-inspired rich typography & decoration settings for screenshot text annotations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextAnnotStyle {
    pub font_size: f32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// High-contrast outline stroke around text glyphs (SnowAir `tool.textStroke`).
    pub stroke_enabled: bool,
    pub stroke_color: Color,
    pub stroke_width: f32,
    /// Optional translucent rounded pill background behind the text.
    pub fill_bg: bool,
    /// Optional soft drop shadow beneath text glyphs (off by default).
    pub shadow_enabled: bool,
}

impl Default for TextAnnotStyle {
    fn default() -> Self {
        Self {
            font_size: 22.0,
            bold: true,
            italic: false,
            underline: false,
            stroke_enabled: false,
            stroke_color: Color::WHITE,
            stroke_width: 2.2,
            fill_bg: false,
            shadow_enabled: false,
        }
    }
}

impl TextAnnotStyle {
    /// Builds the matching `zui_render::TextStyle` at `scale` for Direct2D live rendering.
    pub fn to_d2d_style(&self, color: Color, scale: f32) -> TextStyle {
        let fs = (self.font_size * scale).clamp(8.0, 128.0);
        let outline = if self.stroke_enabled && self.stroke_width > 0.2 {
            Some(TextOutline {
                color: self.stroke_color,
                width: (self.stroke_width * scale).clamp(1.0, 12.0),
            })
        } else {
            None
        };
        TextStyle {
            font_family: "Microsoft YaHei".into(),
            font_size: fs,
            weight: if self.bold {
                FontWeight::Bold
            } else {
                FontWeight::Regular
            },
            italic: self.italic,
            underline: self.underline,
            color,
            align: TextAlign::Leading,
            top_aligned: true,
            outline,
        }
    }

    /// Computes a crisp background pill color that contrasts cleanly with `text_color`.
    pub fn pill_bg_color(text_color: Color) -> Color {
        let luma = 0.299 * text_color.r + 0.587 * text_color.g + 0.114 * text_color.b;
        if luma > 0.65 {
            Color::from_hex(0x0F172A).with_alpha(0.84)
        } else {
            Color::from_hex(0xFFFFFF).with_alpha(0.90)
        }
    }
}

/// Parameters passed to the platform text rasterizer when baking annotations onto BGRA images.
#[derive(Debug, Clone, Copy)]
pub struct TextBakeParams<'a> {
    pub text: &'a str,
    pub x: i32,
    pub y: i32,
    pub max_w: i32,
    pub max_h: i32,
    pub font_px: i32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub centered: bool,
    pub color: Color,
    pub stroke: Option<(Color, f32)>,
    pub bg_pill: Option<Color>,
    pub shadow: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MosaicCell {
    pub gx: i32,
    pub gy: i32,
    pub color: Color,
}

#[derive(Debug, Clone)]
pub enum Annotation {
    Rect {
        rect: Rect,
        color: Color,
        stroke_width: f32,
    },
    Ellipse {
        rect: Rect,
        color: Color,
        stroke_width: f32,
    },
    Arrow {
        from: Point,
        to: Point,
        color: Color,
        stroke_width: f32,
    },
    Pen {
        points: Vec<Point>,
        color: Color,
        stroke_width: f32,
    },
    Text {
        pos: Point,
        text: String,
        color: Color,
        style: TextAnnotStyle,
    },
    StepNumber {
        center: Point,
        number: u32,
        color: Color,
        radius: f32,
    },
    Mosaic {
        cells: Vec<MosaicCell>,
        block_size: f32,
    },
}

/// Computes block-averaged mosaic cells touched by a circular brush `(brush_center, brush_radius)`
/// in the annotation coordinate space, sampling colors from `img` (whose pixel `(0,0)` maps to
/// `img_origin` and has `img_scale` pixels per annotation unit).
pub fn sample_mosaic_cells(
    img: &ScreenshotImage,
    img_origin: Point,
    img_scale: f32,
    block_size: f32,
    brush_center: Point,
    brush_radius: f32,
    clip_bounds: Option<Rect>,
    out: &mut Vec<MosaicCell>,
) {
    if img.width == 0 || img.height == 0 || block_size <= 0.5 || img_scale <= 0.0 {
        return;
    }
    let min_gx = ((brush_center.x - brush_radius) / block_size).floor() as i32;
    let max_gx = ((brush_center.x + brush_radius) / block_size).floor() as i32;
    let min_gy = ((brush_center.y - brush_radius) / block_size).floor() as i32;
    let max_gy = ((brush_center.y + brush_radius) / block_size).floor() as i32;
    let r_eff = brush_radius + block_size * 0.55;
    let r2 = r_eff * r_eff;

    for gy in min_gy..=max_gy {
        let cy = (gy as f32 + 0.5) * block_size;
        for gx in min_gx..=max_gx {
            let cx = (gx as f32 + 0.5) * block_size;
            let dx = cx - brush_center.x;
            let dy = cy - brush_center.y;
            if dx * dx + dy * dy > r2 {
                continue;
            }
            if let Some(clip) = clip_bounds {
                if !clip.contains(Point::new(cx, cy)) {
                    continue;
                }
            }
            if out.iter().any(|c| c.gx == gx && c.gy == gy) {
                continue;
            }

            let px0 = (((gx as f32 * block_size) - img_origin.x) * img_scale)
                .floor()
                .clamp(0.0, (img.width - 1) as f32) as usize;
            let py0 = (((gy as f32 * block_size) - img_origin.y) * img_scale)
                .floor()
                .clamp(0.0, (img.height - 1) as f32) as usize;
            let px1 = ((((gx + 1) as f32 * block_size) - img_origin.x) * img_scale)
                .ceil()
                .clamp((px0 + 1) as f32, img.width as f32) as usize;
            let py1 = ((((gy + 1) as f32 * block_size) - img_origin.y) * img_scale)
                .ceil()
                .clamp((py0 + 1) as f32, img.height as f32) as usize;

            let mut sum_r = 0u64;
            let mut sum_g = 0u64;
            let mut sum_b = 0u64;
            let mut count = 0u64;
            let stride = img.width as usize;
            let step_x = ((px1 - px0) / 6).max(1);
            let step_y = ((py1 - py0) / 6).max(1);
            let mut y = py0;
            while y < py1 {
                let mut x = px0;
                while x < px1 {
                    let idx = (y * stride + x) * 4;
                    sum_b += img.bgra[idx] as u64;
                    sum_g += img.bgra[idx + 1] as u64;
                    sum_r += img.bgra[idx + 2] as u64;
                    count += 1;
                    x += step_x;
                }
                y += step_y;
            }
            if count > 0 {
                let col = Color::rgba(
                    (sum_r as f32 / count as f32) / 255.0,
                    (sum_g as f32 / count as f32) / 255.0,
                    (sum_b as f32 / count as f32) / 255.0,
                    1.0,
                );
                out.push(MosaicCell { gx, gy, color: col });
            }
        }
    }
}

impl Annotation {
    pub fn paint(&self, canvas: &mut dyn CanvasBackend) {
        self.paint_transformed(canvas, Point::ZERO, 1.0);
    }

    /// Paints the annotation after transforming points via `screen = origin + p * scale`.
    pub fn paint_transformed(&self, canvas: &mut dyn CanvasBackend, origin: Point, scale: f32) {
        let tx = |p: Point| Point::new(origin.x + p.x * scale, origin.y + p.y * scale);
        let tr = |r: Rect| {
            Rect::new(
                origin.x + r.x * scale,
                origin.y + r.y * scale,
                r.width * scale,
                r.height * scale,
            )
        };

        match self {
            Self::Rect {
                rect,
                color,
                stroke_width,
            } => {
                canvas.stroke_rect(tr(*rect), *color, (*stroke_width * scale).max(1.0));
            }
            Self::Ellipse {
                rect,
                color,
                stroke_width,
            } => {
                canvas.stroke_ellipse(tr(*rect), *color, (*stroke_width * scale).max(1.0));
            }
            Self::Arrow {
                from,
                to,
                color,
                stroke_width,
            } => {
                let a = tx(*from);
                let b = tx(*to);
                let sw = (*stroke_width * scale).max(1.0);
                canvas.draw_line(a, b, *color, sw);
                let dx = b.x - a.x;
                let dy = b.y - a.y;
                let len = (dx * dx + dy * dy).sqrt();
                if len > 4.0 {
                    let angle = dy.atan2(dx);
                    let head = (sw * 4.5).clamp(10.0, 26.0);
                    let a1 = angle + 2.6;
                    let a2 = angle - 2.6;
                    let p1 = Point::new(b.x + head * a1.cos(), b.y + head * a1.sin());
                    let p2 = Point::new(b.x + head * a2.cos(), b.y + head * a2.sin());
                    canvas.draw_line(b, p1, *color, sw);
                    canvas.draw_line(b, p2, *color, sw);
                }
            }
            Self::Pen {
                points,
                color,
                stroke_width,
            } => {
                if points.len() >= 2 {
                    let mapped: Vec<Point> = points.iter().map(|p| tx(*p)).collect();
                    canvas.draw_polyline(&mapped, *color, (*stroke_width * scale).max(1.0));
                }
            }
            Self::Text {
                pos,
                text,
                color,
                style,
            } => {
                if text.is_empty() {
                    return;
                }
                let p = tx(*pos);
                let box_w = 640.0 * scale.max(0.5);
                let box_h = 480.0 * scale.max(0.5);
                let d2d_style = style.to_d2d_style(*color, scale);

                // Optional SnowAir-style translucent rounded pill backdrop
                if style.fill_bg {
                    let measured = canvas.measure_text(text, box_w, &d2d_style);
                    let pad_x = (10.0 * scale).max(6.0);
                    let pad_y = (5.0 * scale).max(4.0);
                    let pill_r = Rect::new(
                        p.x - pad_x,
                        p.y - pad_y,
                        (measured.width + pad_x * 2.0).max(24.0 * scale),
                        (measured.height + pad_y * 2.0).max(20.0 * scale),
                    );
                    let rad = (7.0 * scale).clamp(4.0, 14.0);
                    let bg = TextAnnotStyle::pill_bg_color(*color);
                    canvas.fill_rounded_rect(
                        Rect::new(pill_r.x, pill_r.y + 2.0 * scale, pill_r.width, pill_r.height),
                        CornerRadius::uniform(rad),
                        Color::rgba(0.0, 0.0, 0.0, 0.24),
                    );
                    canvas.fill_rounded_rect(pill_r, CornerRadius::uniform(rad), bg);
                    canvas.stroke_rounded_rect(
                        pill_r,
                        CornerRadius::uniform(rad),
                        color.with_alpha(0.32),
                        (1.0 * scale).max(0.8),
                    );
                }

                // Optional soft drop shadow beneath text glyphs
                if style.shadow_enabled {
                    let shadow_offset = (1.5 * scale).clamp(1.0, 3.5);
                    let shadow_style = TextStyle {
                        color: Color::rgba(0.0, 0.0, 0.0, if style.stroke_enabled { 0.28 } else { 0.45 }),
                        outline: None,
                        ..d2d_style.clone()
                    };
                    canvas.draw_text(
                        text,
                        Rect::new(p.x, p.y + shadow_offset, box_w, box_h),
                        &shadow_style,
                    );
                }

                // Crisp stroked + styled foreground text
                canvas.draw_text(text, Rect::new(p.x, p.y, box_w, box_h), &d2d_style);
            }
            Self::StepNumber {
                center,
                number,
                color,
                radius,
            } => {
                let c = tx(*center);
                let r = (*radius * scale).clamp(7.0, 48.0);
                // Clean flat badge: gentle drop shadow + crisp solid colored circle + bold white digit (no white ring!)
                canvas.fill_circle(
                    Point::new(c.x, c.y + 1.5 * scale),
                    r + 0.5,
                    Color::rgba(0.0, 0.0, 0.0, 0.24),
                );
                canvas.fill_circle(c, r, *color);
                let label = number.to_string();
                let fs = if *number >= 10 {
                    (r * 0.96).clamp(8.0, 34.0)
                } else {
                    (r * 1.15).clamp(9.0, 38.0)
                };
                canvas.draw_text(
                    &label,
                    Rect::new(c.x - r, c.y - r, r * 2.0, r * 2.0),
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: fs,
                        weight: FontWeight::Bold,
                        color: Color::WHITE,
                        align: TextAlign::Center,
                        top_aligned: false,
                        ..Default::default()
                    },
                );
            }
            Self::Mosaic { cells, block_size } => {
                let bs = (*block_size * scale).max(1.0);
                for cell in cells {
                    let x = origin.x + (cell.gx as f32 * *block_size) * scale;
                    let y = origin.y + (cell.gy as f32 * *block_size) * scale;
                    // +0.4 overlap avoids sub-pixel hairline seams at non-integer DPI / zoom
                    canvas.fill_rect(Rect::new(x, y, bs + 0.4, bs + 0.4), cell.color);
                }
            }
        }
    }

    /// Returns `true` if a circular eraser at `(center, radius)` touches this annotation.
    fn hit_by_eraser(&self, center: Point, radius: f32) -> bool {
        match self {
            Self::Rect {
                rect,
                stroke_width,
                ..
            } => {
                let pad = radius + stroke_width * 0.5;
                let p0 = Point::new(rect.x, rect.y);
                let p1 = Point::new(rect.right(), rect.y);
                let p2 = Point::new(rect.right(), rect.bottom());
                let p3 = Point::new(rect.x, rect.bottom());
                dist_to_segment(center, p0, p1) <= pad
                    || dist_to_segment(center, p1, p2) <= pad
                    || dist_to_segment(center, p2, p3) <= pad
                    || dist_to_segment(center, p3, p0) <= pad
            }
            Self::Ellipse {
                rect,
                stroke_width,
                ..
            } => {
                let rx = (rect.width * 0.5).max(1.0);
                let ry = (rect.height * 0.5).max(1.0);
                let ecx = rect.x + rx;
                let ecy = rect.y + ry;
                let dx = (center.x - ecx) / rx;
                let dy = (center.y - ecy) / ry;
                let norm = (dx * dx + dy * dy).sqrt();
                let approx_dist = (norm - 1.0).abs() * rx.min(ry);
                approx_dist <= radius + stroke_width * 0.5 + 3.0
            }
            Self::Arrow {
                from,
                to,
                stroke_width,
                ..
            } => dist_to_segment(center, *from, *to) <= radius + stroke_width * 0.5 + 2.0,
            Self::Pen {
                points,
                stroke_width,
                ..
            } => {
                let pad = radius + stroke_width * 0.5 + 1.5;
                if points.len() == 1 {
                    dist_points(center, points[0]) <= pad
                } else {
                    points
                        .windows(2)
                        .any(|w| dist_to_segment(center, w[0], w[1]) <= pad)
                }
            }
            Self::Text {
                pos, text, style, ..
            } => {
                let bounds = estimate_text_bounds(*pos, text, style);
                let expanded = Rect::new(
                    bounds.x - radius,
                    bounds.y - radius,
                    bounds.width + radius * 2.0,
                    bounds.height + radius * 2.0,
                );
                expanded.contains(center)
            }
            Self::StepNumber {
                center: sc, radius: sr, ..
            } => dist_points(center, *sc) <= sr + radius,
            Self::Mosaic { .. } => false, // Mosaic is erased cell-by-cell
        }
    }
}

#[derive(Default)]
pub struct AnnotationStack {
    items: Vec<Annotation>,
    undo_snapshots: Vec<Vec<Annotation>>,
    redo_snapshots: Vec<Vec<Annotation>>,
}

impl AnnotationStack {
    const MAX_HISTORY: usize = 64;

    fn record_snapshot(&mut self, snapshot: Vec<Annotation>) {
        if self.undo_snapshots.len() >= Self::MAX_HISTORY {
            self.undo_snapshots.remove(0);
        }
        self.undo_snapshots.push(snapshot);
        self.redo_snapshots.clear();
    }

    pub fn push(&mut self, ann: Annotation) {
        let before = self.items.clone();
        self.record_snapshot(before);
        self.items.push(ann);
    }

    pub fn snapshot(&self) -> Vec<Annotation> {
        self.items.clone()
    }

    pub fn commit_snapshot(&mut self, before: Vec<Annotation>) {
        self.record_snapshot(before);
    }

    /// Erases any mosaic cells and/or annotations touched by a circular eraser at `(center, radius)`.
    /// Returns `true` if any item or mosaic cell was modified.
    pub fn erase_at(&mut self, center: Point, radius: f32) -> bool {
        let mut changed = false;
        let mut i = 0;
        while i < self.items.len() {
            match &mut self.items[i] {
                Annotation::Mosaic { cells, block_size } => {
                    let bs = *block_size;
                    let r_eff = radius + bs * 0.55;
                    let r2 = r_eff * r_eff;
                    let before_len = cells.len();
                    cells.retain(|cell| {
                        let cx = (cell.gx as f32 + 0.5) * bs;
                        let cy = (cell.gy as f32 + 0.5) * bs;
                        let dx = cx - center.x;
                        let dy = cy - center.y;
                        dx * dx + dy * dy > r2
                    });
                    if cells.len() != before_len {
                        changed = true;
                    }
                    if cells.is_empty() {
                        self.items.remove(i);
                        continue;
                    }
                }
                other => {
                    if other.hit_by_eraser(center, radius) {
                        self.items.remove(i);
                        changed = true;
                        continue;
                    }
                }
            }
            i += 1;
        }
        changed
    }

    /// Finds the top-most committed `Annotation::Text` under `pt`, removes it from the stack
    /// (recording an undo snapshot), and returns `(pos, text, color, style)` so the caller can
    /// re-edit, re-style, or drag it seamlessly like SnowAir.
    pub fn take_text_at(&mut self, pt: Point) -> Option<(Point, String, Color, TextAnnotStyle)> {
        let hit_idx = self.items.iter().enumerate().rev().find_map(|(i, item)| {
            if let Annotation::Text {
                pos, text, style, ..
            } = item
            {
                let b = estimate_text_bounds(*pos, text, style);
                let pad = 8.0;
                let expanded = Rect::new(b.x - pad, b.y - pad, b.width + pad * 2.0, b.height + pad * 2.0);
                if expanded.contains(pt) {
                    return Some(i);
                }
            }
            None
        })?;
        let before = self.items.clone();
        self.record_snapshot(before);
        match self.items.remove(hit_idx) {
            Annotation::Text {
                pos,
                text,
                color,
                style,
            } => Some((pos, text, color, style)),
            _ => None,
        }
    }

    pub fn next_step_number(&self) -> u32 {
        self.items
            .iter()
            .filter_map(|a| match a {
                Annotation::StepNumber { number, .. } => Some(*number),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            + 1
    }

    pub fn undo(&mut self) -> bool {
        if let Some(prev) = self.undo_snapshots.pop() {
            let cur = std::mem::replace(&mut self.items, prev);
            self.redo_snapshots.push(cur);
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some(next) = self.redo_snapshots.pop() {
            let cur = std::mem::replace(&mut self.items, next);
            self.undo_snapshots.push(cur);
            true
        } else {
            false
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.undo_snapshots.clear();
        self.redo_snapshots.clear();
    }

    pub fn items(&self) -> &[Annotation] {
        &self.items
    }

    pub fn paint_all(&self, canvas: &mut dyn CanvasBackend) {
        for item in &self.items {
            item.paint(canvas);
        }
    }

    pub fn paint_all_transformed(&self, canvas: &mut dyn CanvasBackend, origin: Point, scale: f32) {
        for item in &self.items {
            item.paint_transformed(canvas, origin, scale);
        }
    }

    /// Rasterizes all annotations into the target BGRA image using a built-in ASCII/digit fallback
    /// for text. On Windows, prefer `bake_into_bgra_with_styled_text_raster` with
    /// `draw_styled_text_onto_bgra` for antialiased Chinese/Unicode font + outline rendering.
    pub fn bake_into_bgra(
        &self,
        img: &mut ScreenshotImage,
        selection_logical_origin: Point,
        dpi_scale: f32,
    ) {
        self.bake_into_bgra_with_styled_text_raster(
            img,
            selection_logical_origin,
            dpi_scale,
            |dst, req| {
                fallback_draw_ascii_text(
                    dst,
                    req.text,
                    req.x,
                    req.y,
                    req.max_w,
                    req.max_h,
                    req.font_px,
                    req.bold,
                    req.centered,
                    req.color,
                );
            },
        );
    }

    /// Rasterizes all annotations (including Mosaic, StepNumber, and SnowAir-styled Unicode Text
    /// with bold/italic/underline, radial outline stroke, shadow, and optional pill background)
    /// into `img` so Copy / Save / Pin preserve every edit with 1:1 fidelity.
    pub fn bake_into_bgra_with_styled_text_raster<F>(
        &self,
        img: &mut ScreenshotImage,
        selection_logical_origin: Point,
        dpi_scale: f32,
        mut draw_text: F,
    ) where
        F: FnMut(&mut ScreenshotImage, &TextBakeParams<'_>),
    {
        let to_px = |p: Point| {
            (
                (p.x - selection_logical_origin.x) * dpi_scale,
                (p.y - selection_logical_origin.y) * dpi_scale,
            )
        };

        for item in &self.items {
            match item {
                Annotation::Mosaic { cells, block_size } => {
                    for cell in cells {
                        let (x0, y0) = to_px(Point::new(
                            cell.gx as f32 * *block_size,
                            cell.gy as f32 * *block_size,
                        ));
                        let (x1, y1) = to_px(Point::new(
                            (cell.gx + 1) as f32 * *block_size,
                            (cell.gy + 1) as f32 * *block_size,
                        ));
                        fill_rect_bgra(
                            img,
                            x0.floor() as i32,
                            y0.floor() as i32,
                            x1.ceil() as i32,
                            y1.ceil() as i32,
                            to_bgra(cell.color),
                        );
                    }
                }
                Annotation::Rect {
                    rect,
                    color,
                    stroke_width,
                } => {
                    let (x0, y0) = to_px(Point::new(rect.x, rect.y));
                    let (x1, y1) = to_px(Point::new(rect.right(), rect.bottom()));
                    let t = (*stroke_width * dpi_scale).round().max(1.0) as i32;
                    let c = to_bgra(*color);
                    draw_thick_line(img, x0, y0, x1, y0, t, c);
                    draw_thick_line(img, x1, y0, x1, y1, t, c);
                    draw_thick_line(img, x1, y1, x0, y1, t, c);
                    draw_thick_line(img, x0, y1, x0, y0, t, c);
                }
                Annotation::Ellipse {
                    rect,
                    color,
                    stroke_width,
                } => {
                    let (x0, y0) = to_px(Point::new(rect.x, rect.y));
                    let (x1, y1) = to_px(Point::new(rect.right(), rect.bottom()));
                    let cx = (x0 + x1) * 0.5;
                    let cy = (y0 + y1) * 0.5;
                    let rx = (x1 - x0).abs() * 0.5;
                    let ry = (y1 - y0).abs() * 0.5;
                    let t = (*stroke_width * dpi_scale).round().max(1.0) as i32;
                    let c = to_bgra(*color);
                    let steps = ((rx + ry) * 1.5).clamp(24.0, 240.0) as usize;
                    for i in 0..steps {
                        let a0 = std::f32::consts::TAU * (i as f32) / (steps as f32);
                        let a1 = std::f32::consts::TAU * ((i + 1) as f32) / (steps as f32);
                        draw_thick_line(
                            img,
                            cx + rx * a0.cos(),
                            cy + ry * a0.sin(),
                            cx + rx * a1.cos(),
                            cy + ry * a1.sin(),
                            t,
                            c,
                        );
                    }
                }
                Annotation::Arrow {
                    from,
                    to,
                    color,
                    stroke_width,
                } => {
                    let (x0, y0) = to_px(*from);
                    let (x1, y1) = to_px(*to);
                    let t = (*stroke_width * dpi_scale).round().max(1.0) as i32;
                    let c = to_bgra(*color);
                    draw_thick_line(img, x0, y0, x1, y1, t, c);
                    let dx = x1 - x0;
                    let dy = y1 - y0;
                    if dx * dx + dy * dy > 16.0 {
                        let angle = dy.atan2(dx);
                        let head = (*stroke_width * dpi_scale * 4.5).clamp(10.0, 28.0);
                        let a1 = angle + 2.6;
                        let a2 = angle - 2.6;
                        draw_thick_line(
                            img,
                            x1,
                            y1,
                            x1 + head * a1.cos(),
                            y1 + head * a1.sin(),
                            t,
                            c,
                        );
                        draw_thick_line(
                            img,
                            x1,
                            y1,
                            x1 + head * a2.cos(),
                            y1 + head * a2.sin(),
                            t,
                            c,
                        );
                    }
                }
                Annotation::Pen {
                    points,
                    color,
                    stroke_width,
                } => {
                    let t = (*stroke_width * dpi_scale).round().max(1.0) as i32;
                    let c = to_bgra(*color);
                    for pair in points.windows(2) {
                        let (x0, y0) = to_px(pair[0]);
                        let (x1, y1) = to_px(pair[1]);
                        draw_thick_line(img, x0, y0, x1, y1, t, c);
                    }
                }
                Annotation::Text {
                    pos,
                    text,
                    color,
                    style,
                } => {
                    if text.is_empty() {
                        continue;
                    }
                    let (px, py) = to_px(*pos);
                    let fpx = (style.font_size * dpi_scale).round().clamp(10.0, 200.0) as i32;
                    let max_w = (640.0 * dpi_scale).round().max(160.0) as i32;
                    let max_h = (480.0 * dpi_scale).round().max(100.0) as i32;
                    let sx = px.round() as i32;
                    let sy = py.round() as i32;
                    let stroke = if style.stroke_enabled && style.stroke_width > 0.2 {
                        Some((style.stroke_color, (style.stroke_width * dpi_scale).clamp(1.0, 14.0)))
                    } else {
                        None
                    };
                    let bg_pill = if style.fill_bg {
                        Some(TextAnnotStyle::pill_bg_color(*color))
                    } else {
                        None
                    };
                    draw_text(
                        img,
                        &TextBakeParams {
                            text,
                            x: sx,
                            y: sy,
                            max_w,
                            max_h,
                            font_px: fpx,
                            bold: style.bold,
                            italic: style.italic,
                            underline: style.underline,
                            centered: false,
                            color: *color,
                            stroke,
                            bg_pill,
                            shadow: style.shadow_enabled,
                        },
                    );
                }
                Annotation::StepNumber {
                    center,
                    number,
                    color,
                    radius,
                } => {
                    let (cx, cy) = to_px(*center);
                    let r = (*radius * dpi_scale).round().max(6.0) as i32;
                    let icx = cx.round() as i32;
                    let icy = cy.round() as i32;
                    // Clean soft drop shadow + solid colored circle (no harsh white ring!)
                    blend_disk(img, icx, icy + 2, r + 1, [0, 0, 0], 62);
                    plot_disk(img, icx, icy, r, to_bgra(*color));

                    let label = number.to_string();
                    let fpx = if *number >= 10 {
                        ((r as f32) * 1.15).round().clamp(10.0, 96.0) as i32
                    } else {
                        ((r as f32) * 1.38).round().clamp(11.0, 110.0) as i32
                    };
                    draw_text(
                        img,
                        &TextBakeParams {
                            text: &label,
                            x: icx - r,
                            y: icy - r,
                            max_w: r * 2,
                            max_h: r * 2,
                            font_px: fpx,
                            bold: true,
                            italic: false,
                            underline: false,
                            centered: true,
                            color: Color::WHITE,
                            stroke: None,
                            bg_pill: None,
                            shadow: false,
                        },
                    );
                }
            }
        }
    }
}

pub fn estimate_text_bounds(pos: Point, text: &str, style: &TextAnnotStyle) -> Rect {
    let lines = text.split('\n').count().max(1) as f32;
    let max_chars = text
        .split('\n')
        .map(|l| {
            l.chars()
                .map(|c| if c.is_ascii() { 0.60 } else { 1.04 })
                .sum::<f32>()
        })
        .fold(1.0f32, f32::max);
    let w = (max_chars * style.font_size).max(style.font_size * 1.4);
    let h = lines * (style.font_size * 1.38);
    let pad = if style.fill_bg { 10.0 } else { style.stroke_width };
    Rect::new(pos.x - pad, pos.y - pad * 0.5, w + pad * 2.0, h + pad)
}

fn dist_points(a: Point, b: Point) -> f32 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    (dx * dx + dy * dy).sqrt()
}

fn dist_to_segment(p: Point, a: Point, b: Point) -> f32 {
    let vx = b.x - a.x;
    let vy = b.y - a.y;
    let len2 = vx * vx + vy * vy;
    if len2 <= 1e-4 {
        return dist_points(p, a);
    }
    let t = (((p.x - a.x) * vx + (p.y - a.y) * vy) / len2).clamp(0.0, 1.0);
    let proj = Point::new(a.x + vx * t, a.y + vy * t);
    dist_points(p, proj)
}

fn to_bgra(c: Color) -> [u8; 4] {
    [
        (c.b.clamp(0.0, 1.0) * 255.0) as u8,
        (c.g.clamp(0.0, 1.0) * 255.0) as u8,
        (c.r.clamp(0.0, 1.0) * 255.0) as u8,
        255,
    ]
}

fn fill_rect_bgra(
    img: &mut ScreenshotImage,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    bgra: [u8; 4],
) {
    let w = img.width as i32;
    let h = img.height as i32;
    let lx0 = x0.clamp(0, w);
    let ly0 = y0.clamp(0, h);
    let lx1 = x1.clamp(0, w);
    let ly1 = y1.clamp(0, h);
    for py in ly0..ly1 {
        for px in lx0..lx1 {
            let idx = ((py as usize) * (img.width as usize) + (px as usize)) * 4;
            img.bgra[idx..idx + 4].copy_from_slice(&bgra);
        }
    }
}

fn plot_disk(img: &mut ScreenshotImage, cx: i32, cy: i32, radius: i32, bgra: [u8; 4]) {
    let w = img.width as i32;
    let h = img.height as i32;
    let r2 = radius * radius;
    for dy in -radius..=radius {
        let py = cy + dy;
        if py < 0 || py >= h {
            continue;
        }
        for dx in -radius..=radius {
            if dx * dx + dy * dy > r2 {
                continue;
            }
            let px = cx + dx;
            if px < 0 || px >= w {
                continue;
            }
            let idx = ((py as usize) * (img.width as usize) + (px as usize)) * 4;
            img.bgra[idx..idx + 4].copy_from_slice(&bgra);
        }
    }
}

fn blend_disk(img: &mut ScreenshotImage, cx: i32, cy: i32, radius: i32, bgr: [u8; 3], alpha: u8) {
    let w = img.width as i32;
    let h = img.height as i32;
    let r2 = radius * radius;
    let a = alpha as u32;
    let inv = 255 - a;
    for dy in -radius..=radius {
        let py = cy + dy;
        if py < 0 || py >= h {
            continue;
        }
        for dx in -radius..=radius {
            if dx * dx + dy * dy > r2 {
                continue;
            }
            let px = cx + dx;
            if px < 0 || px >= w {
                continue;
            }
            let idx = ((py as usize) * (img.width as usize) + (px as usize)) * 4;
            img.bgra[idx] = ((bgr[0] as u32 * a + img.bgra[idx] as u32 * inv + 127) / 255) as u8;
            img.bgra[idx + 1] =
                ((bgr[1] as u32 * a + img.bgra[idx + 1] as u32 * inv + 127) / 255) as u8;
            img.bgra[idx + 2] =
                ((bgr[2] as u32 * a + img.bgra[idx + 2] as u32 * inv + 127) / 255) as u8;
            img.bgra[idx + 3] = 255;
        }
    }
}

fn draw_thick_line(
    img: &mut ScreenshotImage,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    thickness: i32,
    bgra: [u8; 4],
) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as i32;
    let radius = (thickness / 2).max(1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let x = (x0 + dx * t).round() as i32;
        let y = (y0 + dy * t).round() as i32;
        plot_disk(img, x, y, radius, bgra);
    }
}

/// Minimal fallback pixel-block digit/text rasterizer used only in headless unit tests.
#[allow(clippy::too_many_arguments)]
fn fallback_draw_ascii_text(
    img: &mut ScreenshotImage,
    text: &str,
    x: i32,
    y: i32,
    max_w: i32,
    max_h: i32,
    font_px: i32,
    _bold: bool,
    centered: bool,
    color: Color,
) {
    let scale = (font_px / 7).max(1);
    let char_w = 6 * scale;
    let char_h = 7 * scale;
    let total_w = (text.chars().count() as i32) * char_w;
    let start_x = if centered {
        x + (max_w - total_w) / 2
    } else {
        x
    };
    let start_y = if centered {
        y + (max_h - char_h) / 2
    } else {
        y
    };
    let bgra = to_bgra(color);
    for (ci, _ch) in text.chars().enumerate() {
        let gx = start_x + (ci as i32) * char_w;
        fill_rect_bgra(img, gx, start_y, gx + 4 * scale, start_y + 5 * scale, bgra);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_redo_and_bake_rect() {
        let mut stack = AnnotationStack::default();
        stack.push(Annotation::Rect {
            rect: Rect::new(2.0, 2.0, 6.0, 6.0),
            color: Color::from_hex(0xFF0000),
            stroke_width: 2.0,
        });
        assert_eq!(stack.items().len(), 1);
        assert!(stack.undo());
        assert_eq!(stack.items().len(), 0);
        assert!(stack.redo());
        assert_eq!(stack.items().len(), 1);

        let mut img = ScreenshotImage::new(12, 12, vec![0u8; 12 * 12 * 4]);
        stack.bake_into_bgra(&mut img, Point::ZERO, 1.0);
        let idx = (2 * 12 + 2) * 4;
        assert_eq!(&img.bgra[idx..idx + 4], &[0, 0, 255, 255]);
    }

    #[test]
    fn step_number_mosaic_text_and_eraser_undo() {
        let mut img = ScreenshotImage::new(40, 40, vec![0u8; 40 * 40 * 4]);
        // Fill image with bright blue (BGRA = 240, 120, 20, 255)
        for px in img.bgra.chunks_exact_mut(4) {
            px.copy_from_slice(&[240, 120, 20, 255]);
        }

        let mut stack = AnnotationStack::default();
        assert_eq!(stack.next_step_number(), 1);
        stack.push(Annotation::StepNumber {
            center: Point::new(10.0, 10.0),
            number: 1,
            color: Color::from_hex(0xEF4444),
            radius: 6.0,
        });
        assert_eq!(stack.next_step_number(), 2);

        let mut cells = Vec::new();
        sample_mosaic_cells(
            &img,
            Point::ZERO,
            1.0,
            8.0,
            Point::new(28.0, 28.0),
            8.0,
            None,
            &mut cells,
        );
        assert!(!cells.is_empty());
        let cell_count = cells.len();
        stack.push(Annotation::Mosaic {
            cells,
            block_size: 8.0,
        });
        stack.push(Annotation::Text {
            pos: Point::new(4.0, 28.0),
            text: "Hello".into(),
            color: Color::from_hex(0x22C55E),
            style: TextAnnotStyle {
                font_size: 12.0,
                ..Default::default()
            },
        });
        assert_eq!(stack.items().len(), 3);

        // Erase step #1 and part of mosaic, then undo!
        let before = stack.snapshot();
        assert!(stack.erase_at(Point::new(10.0, 10.0), 4.0));
        assert!(stack.erase_at(Point::new(28.0, 28.0), 4.0));
        stack.commit_snapshot(before);
        assert_eq!(stack.next_step_number(), 1);
        assert!(stack.undo());
        assert_eq!(stack.next_step_number(), 2);
        let restored_cells = match &stack.items()[1] {
            Annotation::Mosaic { cells, .. } => cells.len(),
            _ => 0,
        };
        assert_eq!(restored_cells, cell_count);

        // Bake everything into blank target and verify step #1 circle painted
        let mut target = ScreenshotImage::new(40, 40, vec![0u8; 40 * 40 * 4]);
        stack.bake_into_bgra(&mut target, Point::ZERO, 1.0);
        let c_idx = (10 * 40 + 10) * 4;
        assert_eq!(target.bgra[c_idx + 3], 255);
    }
}
