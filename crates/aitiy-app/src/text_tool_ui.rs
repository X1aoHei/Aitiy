use std::time::Instant;

use aitiy_editor::{TextAnnotStyle, TextBakeParams};
use aitiy_platform_win32::draw_styled_text_onto_bgra;
use aitiy_screenshot::ScreenshotImage;
use zui_backend_win32::D2DCanvas;
use zui_core::{Color, CornerRadius, Point, Rect, Size};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextStyle};

pub const TEXT_SUBBAR_W: f32 = 610.0;
pub const TEXT_SUBBAR_H: f32 = 38.0;

pub const TEXT_PALETTE: [(u32, &'static str); 8] = [
    (0xEF4444, "红色"),
    (0xF97316, "橙色"),
    (0xFACC15, "黄色"),
    (0x22C55E, "绿色"),
    (0x38BDF8, "天蓝"),
    (0xA855F7, "紫色"),
    (0xFFFFFF, "纯白"),
    (0x0F172A, "炭黑"),
];

pub const STROKE_PALETTE: [u32; 4] = [0xFFFFFF, 0x0F172A, 0xFACC15, 0xEF4444];
pub const STROKE_WIDTHS: [(f32, &'static str); 3] = [(1.8, "细"), (2.8, "中"), (4.4, "粗")];

/// Active inline SnowAir-style WYSIWYG text editor state.
#[derive(Debug, Clone)]
pub struct ActiveTextEdit {
    pub pos: Point,
    pub text: String,
    pub dragging: bool,
    pub drag_offset: Point,
    pub caret_epoch: Instant,
    /// Snapshot of an existing text annotation being re-edited, restored if the user cancels via Esc/right-click.
    pub original: Option<(Point, String, Color, TextAnnotStyle)>,
}

impl ActiveTextEdit {
    pub fn new(pos: Point) -> Self {
        Self {
            pos,
            text: String::new(),
            dragging: false,
            drag_offset: Point::ZERO,
            caret_epoch: Instant::now(),
            original: None,
        }
    }

    pub fn from_existing(pos: Point, text: String, color: Color, style: TextAnnotStyle) -> Self {
        Self {
            pos,
            text: text.clone(),
            dragging: false,
            drag_offset: Point::ZERO,
            caret_epoch: Instant::now(),
            original: Some((pos, text, color, style)),
        }
    }

    pub fn touch_caret(&mut self) {
        self.caret_epoch = Instant::now();
    }
}

/// Bridge helper passed to `AnnotationStack::bake_into_bgra_with_styled_text_raster`.
pub fn bake_styled_text_win32(img: &mut ScreenshotImage, req: &TextBakeParams<'_>) {
    draw_styled_text_onto_bgra(
        img,
        req.text,
        req.x,
        req.y,
        req.max_w,
        req.max_h,
        req.font_px,
        req.bold,
        req.italic,
        req.underline,
        req.centered,
        req.color,
        req.stroke,
        req.bg_pill,
        req.shadow,
    );
}

/// Automatically flips stroke color when the user picks white/black text so text stays high-contrast.
pub fn apply_smart_stroke_contrast(text_color: Color, style: &mut TextAnnotStyle) {
    let white = Color::from_hex(0xFFFFFF);
    let dark = Color::from_hex(0x0F172A);
    if text_color == white && style.stroke_color == white {
        style.stroke_color = dark;
    } else if text_color == dark && style.stroke_color == dark {
        style.stroke_color = white;
    }
}

pub struct TextSubBarRects {
    pub bar: Rect,
    pub btn_size_down: Rect,
    pub size_label: Rect,
    pub btn_size_up: Rect,
    pub btn_bold: Rect,
    pub btn_italic: Rect,
    pub btn_underline: Rect,
    pub btn_stroke: Rect,
    pub btn_stroke_color: Rect,
    pub btn_stroke_width: Rect,
    pub btn_fill_bg: Rect,
    pub btn_shadow: Rect,
    pub color_dots: [Rect; 8],
}

/// Builds a SnowAir-style floating text typography sub-toolbar anchored horizontally at `anchor_x`.
pub fn build_text_subbar(anchor_x: f32, y: f32, bounds: Size) -> TextSubBarRects {
    let bx = anchor_x.clamp(8.0, (bounds.width - TEXT_SUBBAR_W - 8.0).max(8.0));
    let by = y.clamp(8.0, (bounds.height - TEXT_SUBBAR_H - 8.0).max(8.0));
    let bar = Rect::new(bx, by, TEXT_SUBBAR_W, TEXT_SUBBAR_H);

    let iy = by + 6.0;
    let ih = 26.0;
    let mut cx = bx + 8.0;
    let mut next = |w: f32, gap: f32| {
        let r = Rect::new(cx, iy, w, ih);
        cx += w + gap;
        r
    };

    let btn_size_down = next(24.0, 2.0);
    let size_label = next(32.0, 2.0);
    let btn_size_up = next(24.0, 10.0);

    let btn_bold = next(26.0, 4.0);
    let btn_italic = next(26.0, 4.0);
    let btn_underline = next(26.0, 12.0);

    let btn_stroke = next(44.0, 4.0);
    let btn_stroke_color = next(22.0, 4.0);
    let btn_stroke_width = next(28.0, 8.0);

    let btn_fill_bg = next(44.0, 4.0);
    let btn_shadow = next(44.0, 12.0);

    let mut color_dots = [Rect::ZERO; 8];
    for dot in &mut color_dots {
        *dot = next(20.0, 4.0);
    }

    TextSubBarRects {
        bar,
        btn_size_down,
        size_label,
        btn_size_up,
        btn_bold,
        btn_italic,
        btn_underline,
        btn_stroke,
        btn_stroke_color,
        btn_stroke_width,
        btn_fill_bg,
        btn_shadow,
        color_dots,
    }
}

pub fn paint_text_subbar(
    canvas: &mut D2DCanvas<'_>,
    r: &TextSubBarRects,
    style: &TextAnnotStyle,
    text_color: Color,
    cursor: Option<Point>,
) {
    // Soft elevation shadow + SnowAir frosted glass bar
    canvas.fill_rounded_rect(
        Rect::new(r.bar.x, r.bar.y + 4.0, r.bar.width, r.bar.height),
        CornerRadius::uniform(10.0),
        Color::rgba(0.0, 0.0, 0.0, 0.36),
    );
    canvas.fill_rounded_rect(
        r.bar,
        CornerRadius::uniform(10.0),
        Color::from_hex(0x0F172A).with_alpha(0.95),
    );
    canvas.stroke_rounded_rect(
        r.bar,
        CornerRadius::uniform(10.0),
        Color::from_hex(0x38BDF8).with_alpha(0.45),
        1.1,
    );

    let active_bg = Color::from_hex(0x0284C7);
    let idle_bg = Color::from_hex(0x1E293B);
    let hover_bg = Color::from_hex(0x334155);

    let paint_chip = |c: &mut D2DCanvas<'_>,
                      rect: Rect,
                      label: &str,
                      active: bool,
                      bold: bool,
                      italic: bool,
                      underline: bool| {
        let hov = cursor.is_some_and(|p| rect.contains(p));
        let bg = if active {
            active_bg
        } else if hov {
            hover_bg
        } else {
            idle_bg
        };
        c.fill_rounded_rect(rect, CornerRadius::uniform(6.0), bg);
        if active {
            c.stroke_rounded_rect(
                rect,
                CornerRadius::uniform(6.0),
                Color::from_hex(0x7DD3FC).with_alpha(0.75),
                0.9,
            );
        }
        c.draw_text(
            label,
            rect,
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 11.8,
                weight: if bold || active {
                    FontWeight::Bold
                } else {
                    FontWeight::Medium
                },
                italic,
                underline,
                color: Color::WHITE,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    };

    // Font size - / 22 / +
    paint_chip(canvas, r.btn_size_down, "-", false, true, false, false);
    canvas.draw_text(
        &format!("{}", style.font_size.round() as i32),
        r.size_label,
        &TextStyle {
            font_family: "Consolas".into(),
            font_size: 12.5,
            weight: FontWeight::Bold,
            color: Color::from_hex(0x7DD3FC),
            align: TextAlign::Center,
            ..Default::default()
        },
    );
    paint_chip(canvas, r.btn_size_up, "+", false, true, false, false);

    // Subtle divider
    let div1_x = r.btn_size_up.right() + 5.0;
    canvas.draw_line(
        Point::new(div1_x, r.bar.y + 9.0),
        Point::new(div1_x, r.bar.bottom() - 9.0),
        Color::from_hex(0x334155),
        1.0,
    );

    // B / I / U
    paint_chip(canvas, r.btn_bold, "B", style.bold, true, false, false);
    paint_chip(canvas, r.btn_italic, "I", style.italic, false, true, false);
    paint_chip(
        canvas,
        r.btn_underline,
        "U",
        style.underline,
        false,
        false,
        true,
    );

    let div2_x = r.btn_underline.right() + 6.0;
    canvas.draw_line(
        Point::new(div2_x, r.bar.y + 9.0),
        Point::new(div2_x, r.bar.bottom() - 9.0),
        Color::from_hex(0x334155),
        1.0,
    );

    // SnowAir Text Stroke toggle + stroke color swatch + stroke width badge
    paint_chip(
        canvas,
        r.btn_stroke,
        "描边",
        style.stroke_enabled,
        false,
        false,
        false,
    );

    // Stroke color swatch
    let sc_center = Point::new(
        r.btn_stroke_color.x + r.btn_stroke_color.width * 0.5,
        r.btn_stroke_color.y + r.btn_stroke_color.height * 0.5,
    );
    let sc_alpha = if style.stroke_enabled { 1.0 } else { 0.35 };
    canvas.fill_circle(sc_center, 7.2, style.stroke_color.with_alpha(sc_alpha));
    canvas.stroke_circle(
        sc_center,
        8.6,
        if cursor.is_some_and(|p| r.btn_stroke_color.contains(p)) {
            Color::from_hex(0x38BDF8)
        } else {
            Color::WHITE.with_alpha(0.65 * sc_alpha)
        },
        1.3,
    );

    // Stroke width cycle chip (细 / 中 / 粗)
    let sw_label = stroke_width_label(style.stroke_width);
    let sw_hov = cursor.is_some_and(|p| r.btn_stroke_width.contains(p));
    canvas.fill_rounded_rect(
        r.btn_stroke_width,
        CornerRadius::uniform(6.0),
        if sw_hov { hover_bg } else { idle_bg },
    );
    canvas.draw_text(
        sw_label,
        r.btn_stroke_width,
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.0,
            weight: FontWeight::Medium,
            color: Color::WHITE.with_alpha(if style.stroke_enabled { 0.95 } else { 0.4 }),
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    // Fill background pill & optional text shadow toggles
    paint_chip(canvas, r.btn_fill_bg, "底色", style.fill_bg, false, false, false);
    paint_chip(canvas, r.btn_shadow, "阴影", style.shadow_enabled, false, false, false);

    let div3_x = r.btn_shadow.right() + 6.0;
    canvas.draw_line(
        Point::new(div3_x, r.bar.y + 9.0),
        Point::new(div3_x, r.bar.bottom() - 9.0),
        Color::from_hex(0x334155),
        1.0,
    );

    // 8 Text Color dots
    for (i, (hex, _)) in TEXT_PALETTE.iter().enumerate() {
        let dr = r.color_dots[i];
        let c = Color::from_hex(*hex);
        let center = Point::new(dr.x + dr.width * 0.5, dr.y + dr.height * 0.5);
        canvas.fill_circle(center, 6.8, c);
        if text_color == c {
            canvas.stroke_circle(center, 9.0, Color::from_hex(0x38BDF8), 1.7);
        } else if *hex == 0x0F172A || cursor.is_some_and(|p| dr.contains(p)) {
            canvas.stroke_circle(center, 7.6, Color::WHITE.with_alpha(0.55), 1.0);
        }
    }
}

pub fn text_subbar_tooltip(r: &TextSubBarRects, pt: Point) -> Option<&'static str> {
    if r.btn_size_down.contains(pt) {
        return Some("减小字号");
    }
    if r.btn_size_up.contains(pt) {
        return Some("增大字号");
    }
    if r.btn_bold.contains(pt) {
        return Some("加粗 (Bold)");
    }
    if r.btn_italic.contains(pt) {
        return Some("斜体 (Italic)");
    }
    if r.btn_underline.contains(pt) {
        return Some("下划线 (Underline)");
    }
    if r.btn_stroke.contains(pt) {
        return Some("文字描边开关（高对比度更清晰）");
    }
    if r.btn_stroke_color.contains(pt) {
        return Some("切换描边颜色 (白/黑/黄/红)");
    }
    if r.btn_stroke_width.contains(pt) {
        return Some("切换描边粗细 (细/中/粗)");
    }
    if r.btn_fill_bg.contains(pt) {
        return Some("文字圆角底色卡片开关");
    }
    if r.btn_shadow.contains(pt) {
        return Some("文字阴影开关");
    }
    for (i, (_, name)) in TEXT_PALETTE.iter().enumerate() {
        if r.color_dots[i].contains(pt) {
            return Some(name);
        }
    }
    None
}

/// Handles a Left-Mouse-Down click on the SnowAir text sub-bar. Returns `true` if handled.
pub fn handle_text_subbar_click(
    r: &TextSubBarRects,
    pt: Point,
    style: &mut TextAnnotStyle,
    text_color: &mut Color,
) -> bool {
    if !r.bar.contains(pt) {
        return false;
    }
    if r.btn_size_down.contains(pt) {
        let step = if style.font_size > 28.0 { 4.0 } else { 2.0 };
        style.font_size = (style.font_size - step).clamp(12.0, 72.0);
        return true;
    }
    if r.btn_size_up.contains(pt) {
        let step = if style.font_size >= 28.0 { 4.0 } else { 2.0 };
        style.font_size = (style.font_size + step).clamp(12.0, 72.0);
        return true;
    }
    if r.btn_bold.contains(pt) {
        style.bold = !style.bold;
        return true;
    }
    if r.btn_italic.contains(pt) {
        style.italic = !style.italic;
        return true;
    }
    if r.btn_underline.contains(pt) {
        style.underline = !style.underline;
        return true;
    }
    if r.btn_stroke.contains(pt) {
        style.stroke_enabled = !style.stroke_enabled;
        return true;
    }
    if r.btn_stroke_color.contains(pt) {
        style.stroke_enabled = true;
        let cur_idx = STROKE_PALETTE
            .iter()
            .position(|&hex| Color::from_hex(hex) == style.stroke_color)
            .unwrap_or(0);
        let next_hex = STROKE_PALETTE[(cur_idx + 1) % STROKE_PALETTE.len()];
        style.stroke_color = Color::from_hex(next_hex);
        return true;
    }
    if r.btn_stroke_width.contains(pt) {
        style.stroke_enabled = true;
        let cur_idx = stroke_width_index(style.stroke_width);
        style.stroke_width = STROKE_WIDTHS[(cur_idx + 1) % STROKE_WIDTHS.len()].0;
        return true;
    }
    if r.btn_fill_bg.contains(pt) {
        style.fill_bg = !style.fill_bg;
        return true;
    }
    if r.btn_shadow.contains(pt) {
        style.shadow_enabled = !style.shadow_enabled;
        return true;
    }
    for (i, (hex, _)) in TEXT_PALETTE.iter().enumerate() {
        if r.color_dots[i].contains(pt) {
            *text_color = Color::from_hex(*hex);
            apply_smart_stroke_contrast(*text_color, style);
            return true;
        }
    }
    true // Swallow background clicks on sub-bar so they don't dismiss active text
}

fn stroke_width_index(w: f32) -> usize {
    if w < 2.3 {
        0
    } else if w < 3.6 {
        1
    } else {
        2
    }
}

fn stroke_width_label(w: f32) -> &'static str {
    STROKE_WIDTHS[stroke_width_index(w)].1
}

/// Computes the interactive screen-space box & drag handle for an `ActiveTextEdit`.
/// Automatically flips `drag_tab` below the box when near `clip_top` so it is never clipped.
pub fn active_text_screen_rects(
    canvas: &mut D2DCanvas<'_>,
    edit: &ActiveTextEdit,
    style: &TextAnnotStyle,
    text_color: Color,
    origin: Point,
    scale: f32,
    clip_top: f32,
) -> (Rect, Rect) {
    let sp = Point::new(origin.x + edit.pos.x * scale, origin.y + edit.pos.y * scale);
    let d2d = style.to_d2d_style(text_color, scale);
    let max_w = 640.0 * scale.max(0.5);
    let (tw, th) = if edit.text.is_empty() {
        ((d2d.font_size * 5.2).max(108.0), (d2d.font_size * 1.42).max(28.0))
    } else {
        let m = canvas.measure_text(&edit.text, max_w, &d2d);
        let trailing_nl = if edit.text.ends_with('\n') {
            d2d.font_size * 1.35
        } else {
            0.0
        };
        (
            (m.width + 10.0).max(d2d.font_size * 2.0),
            (m.height + trailing_nl).max(d2d.font_size * 1.38),
        )
    };
    let pad_x = (10.0 * scale).clamp(6.0, 14.0);
    let pad_y = (6.0 * scale).clamp(4.0, 10.0);
    let frame = Rect::new(
        sp.x - pad_x,
        sp.y - pad_y,
        tw + pad_x * 2.0,
        th + pad_y * 2.0,
    );
    let drag_y = if frame.y - 20.0 >= clip_top + 2.0 {
        frame.y - 20.0
    } else {
        frame.bottom() + 2.0
    };
    let drag_tab = Rect::new(frame.x, drag_y, 66.0, 18.0);
    (frame, drag_tab)
}

/// Lightweight hit-test approximation (no canvas needed) for dragging an active text box.
pub fn active_text_hit_rects_approx(
    edit: &ActiveTextEdit,
    style: &TextAnnotStyle,
    origin: Point,
    scale: f32,
    clip_top: f32,
) -> (Rect, Rect) {
    let sp = Point::new(origin.x + edit.pos.x * scale, origin.y + edit.pos.y * scale);
    let fs = (style.font_size * scale).clamp(8.0, 128.0);
    let (tw, th) = if edit.text.is_empty() {
        ((fs * 5.2).max(108.0), (fs * 1.42).max(28.0))
    } else {
        let lines = edit.text.split('\n').count().max(1) as f32;
        let max_chars = edit
            .text
            .split('\n')
            .map(|l| {
                l.chars()
                    .map(|c| if c.is_ascii() { 0.62 } else { 1.05 })
                    .sum::<f32>()
            })
            .fold(2.0f32, f32::max);
        ((max_chars * fs + 14.0).max(fs * 2.5), (lines * fs * 1.42).max(fs * 1.4))
    };
    let pad_x = (10.0 * scale).clamp(6.0, 14.0);
    let pad_y = (6.0 * scale).clamp(4.0, 10.0);
    let frame = Rect::new(
        sp.x - pad_x,
        sp.y - pad_y,
        tw + pad_x * 2.0,
        th + pad_y * 2.0,
    );
    let drag_y = if frame.y - 20.0 >= clip_top + 2.0 {
        frame.y - 20.0
    } else {
        frame.bottom() + 2.0
    };
    let drag_tab = Rect::new(frame.x, drag_y, 66.0, 18.0);
    (frame, drag_tab)
}

/// Returns `true` when `pt` is on the drag pill OR along the outer 6px edge strip of `frame`,
/// letting users drag the active text box effortlessly from either the pill or any border edge.
pub fn is_on_text_drag_zone(frame: Rect, drag_tab: Rect, pt: Point) -> bool {
    if drag_tab.contains(pt) {
        return true;
    }
    let outer = Rect::new(frame.x - 4.0, frame.y - 4.0, frame.width + 8.0, frame.height + 8.0);
    let inner = Rect::new(
        frame.x + 6.0,
        frame.y + 6.0,
        (frame.width - 12.0).max(0.0),
        (frame.height - 12.0).max(0.0),
    );
    outer.contains(pt) && !inner.contains(pt)
}

fn draw_dashed_rect(canvas: &mut D2DCanvas<'_>, r: Rect, color: Color, width: f32, dash: f32, gap: f32) {
    let step = (dash + gap).max(2.0);
    // Top & bottom edges
    let mut x = r.x;
    while x < r.right() {
        let x2 = (x + dash).min(r.right());
        canvas.draw_line(Point::new(x, r.y), Point::new(x2, r.y), color, width);
        canvas.draw_line(Point::new(x, r.bottom()), Point::new(x2, r.bottom()), color, width);
        x += step;
    }
    // Left & right edges
    let mut y = r.y;
    while y < r.bottom() {
        let y2 = (y + dash).min(r.bottom());
        canvas.draw_line(Point::new(r.x, y), Point::new(r.x, y2), color, width);
        canvas.draw_line(Point::new(r.right(), y), Point::new(r.right(), y2), color, width);
        y += step;
    }
}

/// Renders the SnowAir-style transparent live WYSIWYG text editor directly over the screenshot:
/// - Shows real styled text with NO opaque dark card blocking the image underneath.
/// - Uses a calm, eye-friendly dashed hairline frame, delicate circular corner dots,
///   subtle frosted drag pill, and a crisp 530ms blinking vertical caret.
#[allow(clippy::too_many_arguments)]
pub fn paint_active_text_box(
    canvas: &mut D2DCanvas<'_>,
    edit: &ActiveTextEdit,
    style: &TextAnnotStyle,
    text_color: Color,
    origin: Point,
    scale: f32,
    clip_top: f32,
) {
    let sp = Point::new(origin.x + edit.pos.x * scale, origin.y + edit.pos.y * scale);
    let d2d = style.to_d2d_style(text_color, scale);
    let max_w = 640.0 * scale.max(0.5);
    let max_h = 480.0 * scale.max(0.5);
    let (frame, drag_tab) =
        active_text_screen_rects(canvas, edit, style, text_color, origin, scale, clip_top);

    // 1. Optional rounded pill backdrop (identical to final committed appearance)
    if style.fill_bg {
        let rad = (7.0 * scale).clamp(4.0, 14.0);
        canvas.fill_rounded_rect(
            Rect::new(frame.x, frame.y + 2.0 * scale, frame.width, frame.height),
            CornerRadius::uniform(rad),
            Color::rgba(0.0, 0.0, 0.0, 0.22),
        );
        canvas.fill_rounded_rect(
            frame,
            CornerRadius::uniform(rad),
            TextAnnotStyle::pill_bg_color(text_color),
        );
    }

    // 2. Live WYSIWYG text (or calm placeholder)
    if edit.text.is_empty() {
        canvas.draw_text(
            "输入文字...",
            Rect::new(sp.x + 2.0, sp.y, frame.width - 8.0, frame.height),
            &TextStyle {
                font_family: "Microsoft YaHei".into(),
                font_size: d2d.font_size.clamp(12.0, 26.0),
                weight: FontWeight::Regular,
                color: Color::from_hex(0xE2E8F0).with_alpha(0.78),
                align: TextAlign::Leading,
                top_aligned: true,
                outline: Some(zui_render::TextOutline {
                    color: Color::rgba(0.0, 0.0, 0.0, 0.42),
                    width: 1.0,
                }),
                ..Default::default()
            },
        );
    } else {
        if style.shadow_enabled {
            let shadow_offset = (1.4 * scale).clamp(1.0, 3.0);
            let shadow_style = TextStyle {
                color: Color::rgba(0.0, 0.0, 0.0, if style.stroke_enabled { 0.24 } else { 0.36 }),
                outline: None,
                ..d2d.clone()
            };
            canvas.draw_text(
                &edit.text,
                Rect::new(sp.x, sp.y + shadow_offset, max_w, max_h),
                &shadow_style,
            );
        }
        canvas.draw_text(&edit.text, Rect::new(sp.x, sp.y, max_w, max_h), &d2d);
    }

    // 3. Calm, eye-friendly dashed hairline frame (soft warm slate-indigo + subtle contrast shadow)
    let soft_accent = Color::from_hex(0x818CF8); // Calm soft periwinkle/indigo
    draw_dashed_rect(
        canvas,
        Rect::new(frame.x + 0.6, frame.y + 0.6, frame.width, frame.height),
        Color::rgba(0.0, 0.0, 0.0, 0.34),
        1.1,
        5.0,
        3.5,
    );
    draw_dashed_rect(
        canvas,
        frame,
        Color::from_hex(0xE2E8F0).with_alpha(0.88),
        1.05,
        5.0,
        3.5,
    );

    // Delicate small circular corner dots (calm frosted style)
    for (hx, hy) in [
        (frame.x, frame.y),
        (frame.right(), frame.y),
        (frame.x, frame.bottom()),
        (frame.right(), frame.bottom()),
    ] {
        let pt = Point::new(hx, hy);
        canvas.fill_circle(pt, 2.8, Color::WHITE.with_alpha(0.95));
        canvas.stroke_circle(pt, 2.8, soft_accent.with_alpha(0.9), 1.1);
    }

    // 4. Minimalist calm frosted drag pill (never clashes visually with the screenshot)
    canvas.fill_rounded_rect(
        drag_tab,
        CornerRadius::uniform(5.0),
        Color::from_hex(0x1E293B).with_alpha(0.78),
    );
    canvas.stroke_rounded_rect(
        drag_tab,
        CornerRadius::uniform(5.0),
        Color::from_hex(0x94A3B8).with_alpha(0.45),
        0.9,
    );
    canvas.draw_text(
        ":: 拖动",
        drag_tab,
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 9.8,
            weight: FontWeight::Medium,
            color: Color::from_hex(0xE2E8F0),
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    // 5. Crisp 530ms blinking vertical caret
    if (edit.caret_epoch.elapsed().as_millis() / 530) % 2 == 0 {
        let single_line_h = canvas
            .measure_text("汉", max_w, &d2d)
            .height
            .max(d2d.font_size * 1.32);
        let (cx, cy) = if edit.text.is_empty() {
            (sp.x, sp.y + 1.0)
        } else {
            let lines: Vec<&str> = edit.text.split('\n').collect();
            let last_line = lines.last().copied().unwrap_or("");
            let last_w = if last_line.is_empty() {
                0.0
            } else {
                canvas.measure_text(last_line, max_w, &d2d).width
            };
            let full_h = (lines.len().saturating_sub(1) as f32) * single_line_h;
            (sp.x + last_w + 1.5, sp.y + full_h + 1.0)
        };
        canvas.draw_line(
            Point::new(cx, cy),
            Point::new(cx, cy + single_line_h),
            Color::rgba(0.0, 0.0, 0.0, 0.45),
            2.6,
        );
        canvas.draw_line(
            Point::new(cx, cy),
            Point::new(cx, cy + single_line_h),
            text_color,
            1.5,
        );
    }
}
