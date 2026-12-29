use std::cell::RefCell;
use std::rc::Rc;

use aitiy_editor::{
    sample_mosaic_cells, Annotation, AnnotationStack, AnnotationTool, MosaicCell, TextAnnotStyle,
};
use aitiy_platform_win32::{copy_bgra_to_clipboard, get_clipboard_text};
use aitiy_screenshot::{ScreenshotImage, ScrollDirection};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LBUTTON, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
use zui_backend_win32::{D2DCanvas, Win32Window, WindowDelegate};
use zui_core::{
    Color, CornerRadius, CursorIcon, Event, EventCtx, EventResponse, MouseButton, MouseEventKind,
    Point, Rect, Size, WindowCommand,
};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextStyle, WindowConfig};
use zui_widgets::{Button, IconKind};

use crate::text_tool_ui::{
    active_text_hit_rects_approx, apply_smart_stroke_contrast, bake_styled_text_win32,
    build_text_subbar, handle_text_subbar_click, is_on_text_drag_zone, paint_active_text_box,
    paint_text_subbar, text_subbar_tooltip, ActiveTextEdit, TextSubBarRects, TEXT_SUBBAR_H,
    TEXT_SUBBAR_W,
};

pub enum LongPreviewAction {
    Copied(ScreenshotImage),
    SavePng(ScreenshotImage),
    Pinned {
        image: ScreenshotImage,
        screen_x: i32,
        screen_y: i32,
    },
}

/// Interactive full-resolution scrollable & zoomable Long Screenshot Preview + Annotation window
/// (`AitiyRS.LongPreview`):
/// - Renders only the visible viewport slice so even 20,000px-tall/wide stitched images scroll at
///   60 FPS without ever exceeding Direct2D max texture size.
/// - Supports all 8 annotation tools in image-pixel coordinates: Rect, Ellipse, Arrow, Pen,
///   Unicode/Chinese Text input, Circled Step Number (①②③), Mosaic brush, and Eraser + Ctrl+Z Undo.
pub struct LongPreviewDelegate {
    image: ScreenshotImage,
    direction: ScrollDirection,
    origin_screen_x: i32,
    origin_screen_y: i32,

    zoom: f32,
    scroll_x: f32,
    scroll_y: f32,
    initialized_fit: bool,

    // Cached visible viewport slice for fast D2D rendering
    slice_cache: Option<SliceCache>,

    // Interaction state
    tool: AnnotationTool,
    stroke_color: Color,
    panning: bool,
    pan_last: Point,
    drawing_ann: bool,
    ann_start: Point,
    ann_current: Point,
    pen_points: Vec<Point>,
    mosaic_cells: Vec<MosaicCell>,
    erasing: bool,
    erase_before: Option<Vec<Annotation>>,
    erase_changed: bool,
    editing_text: Option<ActiveTextEdit>,
    text_style: TextAnnotStyle,
    last_caret_phase: bool,
    annotations: AnnotationStack,

    cursor_pos: Option<Point>,
    hovered_tip: Option<&'static str>,

    // Header buttons
    btn_fit: Button,
    btn_actual: Button,
    btn_zoom_out: Button,
    btn_zoom_in: Button,
    btn_close: Button,

    // Bottom annotation & export buttons
    btn_rect: Button,
    btn_ellipse: Button,
    btn_arrow: Button,
    btn_pen: Button,
    btn_text: Button,
    btn_step: Button,
    btn_mosaic: Button,
    btn_eraser: Button,
    btn_undo: Button,
    btn_pin: Button,
    btn_copy: Button,
    btn_save: Button,

    on_action: Box<dyn FnMut(LongPreviewAction)>,
    on_closed: Rc<RefCell<Option<Box<dyn FnOnce()>>>>,
}

struct SliceCache {
    src_x: u32,
    src_y: u32,
    src_w: u32,
    src_h: u32,
    slice: ScreenshotImage,
}

impl LongPreviewDelegate {
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        image: ScreenshotImage,
        direction: ScrollDirection,
        screen_x: i32,
        screen_y: i32,
        work_area: Rect,
        on_action: Box<dyn FnMut(LongPreviewAction)>,
        on_closed: Box<dyn FnOnce()>,
    ) -> Result<Rc<Win32Window>, zui_render::SurfaceError> {
        let sys_dpi = unsafe { GetDpiForSystem() };
        let dpi_scale = if sys_dpi == 0 {
            1.0
        } else {
            (sys_dpi as f32 / 96.0).clamp(1.0, 3.0)
        };
        let logical_wa_w = (work_area.width / dpi_scale).max(480.0);
        let logical_wa_h = (work_area.height / dpi_scale).max(400.0);
        let win_w = (logical_wa_w * 0.78)
            .clamp(640.0, 1080.0)
            .min((logical_wa_w - 24.0).max(480.0))
            .round() as u32;
        let win_h = (logical_wa_h * 0.84)
            .clamp(480.0, 820.0)
            .min((logical_wa_h - 24.0).max(400.0))
            .round() as u32;
        let phys_w = (win_w as f32) * dpi_scale;
        let phys_h = (win_h as f32) * dpi_scale;
        let wx = (work_area.x + (work_area.width - phys_w) * 0.5)
            .max(work_area.x + 8.0)
            .round() as i32;
        let wy = (work_area.y + (work_area.height - phys_h) * 0.5)
            .max(work_area.y + 8.0)
            .round() as i32;

        let tool_bg = Color::from_hex(0x1E293B);
        let tool_hover = Color::from_hex(0x334155);
        let hdr_bg = Color::from_hex(0x1E293B);
        let hdr_hover = Color::from_hex(0x334155);

        let delegate = Self {
            image,
            direction,
            origin_screen_x: screen_x,
            origin_screen_y: screen_y,
            zoom: 1.0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            initialized_fit: false,
            slice_cache: None,
            tool: AnnotationTool::None,
            stroke_color: Color::from_hex(0xEF4444),
            panning: false,
            pan_last: Point::ZERO,
            drawing_ann: false,
            ann_start: Point::ZERO,
            ann_current: Point::ZERO,
            pen_points: Vec::new(),
            mosaic_cells: Vec::new(),
            erasing: false,
            erase_before: None,
            erase_changed: false,
            editing_text: None,
            text_style: TextAnnotStyle::default(),
            last_caret_phase: false,
            annotations: AnnotationStack::default(),
            cursor_pos: None,
            hovered_tip: None,
            btn_fit: Button::new("适应", hdr_bg, hdr_hover, Color::WHITE).with_radius(6.0),
            btn_actual: Button::new("100%", hdr_bg, hdr_hover, Color::WHITE).with_radius(6.0),
            btn_zoom_out: Button::new("-", hdr_bg, hdr_hover, Color::WHITE).with_radius(6.0),
            btn_zoom_in: Button::new("+", hdr_bg, hdr_hover, Color::WHITE).with_radius(6.0),
            btn_close: Button::new("", Color::TRANSPARENT, Color::from_hex(0xEF4444), Color::WHITE)
                .with_icon(IconKind::Close)
                .with_radius(6.0),
            btn_rect: Button::new("", tool_bg, tool_hover, Color::WHITE)
                .with_icon(IconKind::RectTool)
                .with_radius(7.0),
            btn_ellipse: Button::new("", tool_bg, tool_hover, Color::WHITE)
                .with_icon(IconKind::EllipseTool)
                .with_radius(7.0),
            btn_arrow: Button::new("", tool_bg, tool_hover, Color::WHITE)
                .with_icon(IconKind::ArrowTool)
                .with_radius(7.0),
            btn_pen: Button::new("", tool_bg, tool_hover, Color::WHITE)
                .with_icon(IconKind::PenTool)
                .with_radius(7.0),
            btn_text: Button::new("", tool_bg, tool_hover, Color::WHITE)
                .with_icon(IconKind::TextTool)
                .with_radius(7.0),
            btn_step: Button::new("", tool_bg, tool_hover, Color::WHITE)
                .with_icon(IconKind::StepNumber)
                .with_radius(7.0),
            btn_mosaic: Button::new("", tool_bg, tool_hover, Color::WHITE)
                .with_icon(IconKind::MosaicTool)
                .with_radius(7.0),
            btn_eraser: Button::new("", tool_bg, tool_hover, Color::WHITE)
                .with_icon(IconKind::EraserTool)
                .with_radius(7.0),
            btn_undo: Button::new("", tool_bg, tool_hover, Color::WHITE)
                .with_icon(IconKind::Undo)
                .with_radius(7.0),
            btn_pin: Button::new(
                "贴图",
                Color::from_hex(0x0E7490),
                Color::from_hex(0x06B6D4),
                Color::WHITE,
            )
            .with_icon(IconKind::Pin)
            .with_radius(7.0),
            btn_copy: Button::new(
                "复制",
                Color::from_hex(0x2563EB),
                Color::from_hex(0x3B82F6),
                Color::WHITE,
            )
            .with_icon(IconKind::Copy)
            .with_radius(7.0),
            btn_save: Button::new(
                "保存",
                Color::from_hex(0x059669),
                Color::from_hex(0x10B981),
                Color::WHITE,
            )
            .with_icon(IconKind::Save)
            .with_radius(7.0),
            on_action,
            on_closed: Rc::new(RefCell::new(Some(on_closed))),
        };

        let win = Win32Window::create(
            WindowConfig {
                title: "长截图预览与标注 - Aitiy-RS".into(),
                class_name: "AitiyRS.LongPreview".into(),
                x: Some(wx),
                y: Some(wy),
                width: win_w,
                height: win_h,
                borderless: true,
                transparent: true,
                topmost: true,
                click_through: false,
                no_activate: false,
                tool_window: false,
                initially_visible: true,
                physical_bounds: false,
            },
            Box::new(delegate),
            false,
        )?;
        win.bring_to_topmost();
        win.set_timer(92, 260);
        unsafe {
            let _ = SetForegroundWindow(win.hwnd());
        }
        win.invalidate();
        Ok(Rc::new(win))
    }

    fn layout(&self, size: Size) -> PreviewLayout {
        let header = Rect::new(0.0, 0.0, size.width, 46.0);
        let footer = Rect::new(0.0, size.height - 54.0, size.width, 54.0);
        let viewport = Rect::new(12.0, 52.0, (size.width - 24.0).max(60.0), (size.height - 114.0).max(60.0));

        let btn_close = Rect::new(size.width - 38.0, 9.0, 28.0, 28.0);
        let btn_zoom_in = Rect::new(btn_close.x - 36.0, 9.0, 28.0, 28.0);
        let btn_zoom_out = Rect::new(btn_zoom_in.x - 32.0, 9.0, 28.0, 28.0);
        let btn_actual = Rect::new(btn_zoom_out.x - 52.0, 9.0, 46.0, 28.0);
        let btn_fit = Rect::new(btn_actual.x - 52.0, 9.0, 46.0, 28.0);

        let by = footer.y + 10.0;
        let bh = 34.0;
        let mut cx = 14.0;
        let mut next = |w: f32, gap: f32| {
            let r = Rect::new(cx, by, w, bh);
            cx += w + gap;
            r
        };
        let rect = next(34.0, 4.0);
        let ellipse = next(34.0, 4.0);
        let arrow = next(34.0, 4.0);
        let pen = next(34.0, 4.0);
        let text = next(34.0, 4.0);
        let step = next(34.0, 4.0);
        let mosaic = next(34.0, 4.0);
        let eraser = next(34.0, 4.0);
        let undo = next(34.0, 14.0);
        let color_dots = [
            next(20.0, 5.0),
            next(20.0, 5.0),
            next(20.0, 5.0),
            next(20.0, 12.0),
        ];

        let act_w = 74.0;
        let save = Rect::new(size.width - 14.0 - act_w, by, act_w, bh);
        let copy = Rect::new(save.x - 8.0 - act_w, by, act_w, bh);
        let pin = Rect::new(copy.x - 8.0 - act_w, by, act_w, bh);

        PreviewLayout {
            header,
            footer,
            viewport,
            btn_fit,
            btn_actual,
            btn_zoom_out,
            btn_zoom_in,
            btn_close,
            rect,
            ellipse,
            arrow,
            pen,
            text,
            step,
            mosaic,
            eraser,
            undo,
            color_dots,
            pin,
            copy,
            save,
        }
    }

    fn fit_zoom(&self, vp: Rect) -> f32 {
        let iw = self.image.width.max(1) as f32;
        let ih = self.image.height.max(1) as f32;
        let pad = 24.0;
        let avail_w = (vp.width - pad).max(40.0);
        let avail_h = (vp.height - pad).max(40.0);
        let z = match self.direction {
            ScrollDirection::Vertical => (avail_w / iw).min(1.0),
            ScrollDirection::Horizontal => (avail_h / ih).min(1.0),
        };
        z.clamp(0.15, 2.0)
    }

    fn clamp_scroll(&mut self, vp: Rect) {
        let iw = self.image.width as f32;
        let ih = self.image.height as f32;
        let view_img_w = (vp.width - 16.0).max(20.0) / self.zoom;
        let view_img_h = (vp.height - 16.0).max(20.0) / self.zoom;
        let max_sx = (iw - view_img_w).max(0.0);
        let max_sy = (ih - view_img_h).max(0.0);
        self.scroll_x = self.scroll_x.clamp(0.0, max_sx);
        self.scroll_y = self.scroll_y.clamp(0.0, max_sy);
    }

    /// Returns `(origin, scale)` mapping image-pixel point `p` to window-logical `origin + p * scale`.
    fn img_transform(&self, vp: Rect) -> (Point, f32) {
        let scaled_w = self.image.width as f32 * self.zoom;
        let scaled_h = self.image.height as f32 * self.zoom;
        let ox = if scaled_w < vp.width - 16.0 {
            vp.x + (vp.width - scaled_w) * 0.5
        } else {
            vp.x + 8.0 - self.scroll_x * self.zoom
        };
        let oy = if scaled_h < vp.height - 16.0 {
            vp.y + (vp.height - scaled_h) * 0.5
        } else {
            vp.y + 8.0 - self.scroll_y * self.zoom
        };
        (Point::new(ox, oy), self.zoom)
    }

    fn screen_to_img(&self, vp: Rect, pt: Point) -> Point {
        let (origin, scale) = self.img_transform(vp);
        Point::new((pt.x - origin.x) / scale, (pt.y - origin.y) / scale)
    }

    fn img_bounds_rect(&self) -> Rect {
        Rect::new(0.0, 0.0, self.image.width as f32, self.image.height as f32)
    }

    fn text_subbar_rects(&self, l: &PreviewLayout, size: Size) -> TextSubBarRects {
        let ax = (size.width - TEXT_SUBBAR_W) * 0.5;
        let ay = (l.footer.y - TEXT_SUBBAR_H - 8.0).max(l.header.bottom() + 8.0);
        build_text_subbar(ax, ay, size)
    }

    fn effective_img_text_style(&self) -> TextAnnotStyle {
        let mut st = self.text_style;
        // Scale logical font size & stroke width into image-pixel coordinates for crisp zoom parity
        st.font_size = (st.font_size / self.zoom).clamp(12.0, 96.0);
        st.stroke_width = (st.stroke_width / self.zoom).clamp(1.2, 10.0);
        st
    }

    fn commit_active_text(&mut self) {
        if let Some(edit) = self.editing_text.take() {
            if !edit.text.trim().is_empty() {
                let st = self.effective_img_text_style();
                self.annotations.push(Annotation::Text {
                    pos: edit.pos,
                    text: edit.text,
                    color: self.stroke_color,
                    style: st,
                });
            }
        }
    }

    /// Cancels active text input; if re-editing an existing text annotation, restores it untouched.
    fn cancel_active_text(&mut self) {
        if let Some(edit) = self.editing_text.take() {
            if let Some((pos, text, color, style)) = edit.original {
                self.annotations.push(Annotation::Text {
                    pos,
                    text,
                    color,
                    style,
                });
            }
        }
    }

    fn bake_final_image(&mut self) -> ScreenshotImage {
        self.commit_active_text();
        let mut out = self.image.clone();
        self.annotations.bake_into_bgra_with_styled_text_raster(
            &mut out,
            Point::ZERO,
            1.0,
            bake_styled_text_win32,
        );
        out
    }

    fn current_preview_annotation(&self) -> Option<Annotation> {
        if !self.drawing_ann {
            return None;
        }
        let sw = (3.0 / self.zoom).clamp(2.0, 8.0);
        match self.tool {
            AnnotationTool::Rect => Some(Annotation::Rect {
                rect: normalize_rect(self.ann_start, self.ann_current),
                color: self.stroke_color,
                stroke_width: sw,
            }),
            AnnotationTool::Ellipse => Some(Annotation::Ellipse {
                rect: normalize_rect(self.ann_start, self.ann_current),
                color: self.stroke_color,
                stroke_width: sw,
            }),
            AnnotationTool::Arrow => Some(Annotation::Arrow {
                from: self.ann_start,
                to: self.ann_current,
                color: self.stroke_color,
                stroke_width: sw,
            }),
            AnnotationTool::Pen => Some(Annotation::Pen {
                points: self.pen_points.clone(),
                color: self.stroke_color,
                stroke_width: sw,
            }),
            AnnotationTool::Mosaic if !self.mosaic_cells.is_empty() => Some(Annotation::Mosaic {
                cells: self.mosaic_cells.clone(),
                block_size: 14.0,
            }),
            _ => None,
        }
    }

    fn hovered_tip_item(&self, l: &PreviewLayout, pt: Point) -> Option<(Rect, &'static str)> {
        let items: [(Rect, &'static str); 13] = [
            (l.rect, "矩形标注"),
            (l.ellipse, "椭圆标注"),
            (l.arrow, "箭头标注"),
            (l.pen, "自由画笔"),
            (l.text, "文字输入 (点击输入 · Enter 确认)"),
            (l.step, "圆圈序号标记 (①②③)"),
            (l.mosaic, "马赛克画笔"),
            (l.eraser, "橡皮擦 (擦除标注/马赛克)"),
            (l.undo, "撤销上一步 (Ctrl+Z)"),
            (l.color_dots[0], "颜色：红色"),
            (l.color_dots[1], "颜色：黄色"),
            (l.color_dots[2], "颜色：绿色"),
            (l.color_dots[3], "颜色：天蓝"),
        ];
        items.into_iter().find(|(r, _)| r.contains(pt))
    }

    fn ensure_visible_slice(&mut self, src_x: u32, src_y: u32, src_w: u32, src_h: u32) {
        let hit = self.slice_cache.as_ref().is_some_and(|c| {
            c.src_x == src_x && c.src_y == src_y && c.src_w == src_w && c.src_h == src_h
        });
        if hit {
            return;
        }
        if let Some(cropped) = self.image.crop(Rect::new(
            src_x as f32,
            src_y as f32,
            src_w as f32,
            src_h as f32,
        )) {
            self.slice_cache = Some(SliceCache {
                src_x,
                src_y,
                src_w,
                src_h,
                slice: cropped,
            });
        }
    }

    fn finalize_active_drag(&mut self) -> bool {
        let mut changed = false;
        if let Some(ref mut edit) = self.editing_text {
            if edit.dragging {
                edit.dragging = false;
                changed = true;
            }
        }
        if self.panning {
            self.panning = false;
            changed = true;
        }
        if self.erasing {
            self.erasing = false;
            if let Some(before) = self.erase_before.take() {
                if self.erase_changed {
                    self.annotations.commit_snapshot(before);
                }
            }
            self.erase_changed = false;
            changed = true;
        }
        if self.drawing_ann {
            if let Some(ann) = self.current_preview_annotation() {
                self.annotations.push(ann);
            }
            self.drawing_ann = false;
            self.pen_points.clear();
            self.mosaic_cells.clear();
            changed = true;
        }
        changed
    }

    fn notify_closed(&mut self) {
        if let Some(cb) = self.on_closed.borrow_mut().take() {
            cb();
        }
    }
}

struct PreviewLayout {
    header: Rect,
    footer: Rect,
    viewport: Rect,
    btn_fit: Rect,
    btn_actual: Rect,
    btn_zoom_out: Rect,
    btn_zoom_in: Rect,
    btn_close: Rect,
    rect: Rect,
    ellipse: Rect,
    arrow: Rect,
    pen: Rect,
    text: Rect,
    step: Rect,
    mosaic: Rect,
    eraser: Rect,
    undo: Rect,
    color_dots: [Rect; 4],
    pin: Rect,
    copy: Rect,
    save: Rect,
}

impl WindowDelegate for LongPreviewDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, _dpi_scale: f32) {
        let l = self.layout(size);
        if !self.initialized_fit {
            self.zoom = self.fit_zoom(l.viewport);
            self.initialized_fit = true;
        }
        self.clamp_scroll(l.viewport);

        canvas.clear(Color::TRANSPARENT);
        let full = Rect::new(1.0, 1.0, size.width - 2.0, size.height - 2.0);
        canvas.fill_rounded_rect(
            full,
            CornerRadius::uniform(12.0),
            Color::from_hex(0x0F172A).with_alpha(0.97),
        );
        canvas.stroke_rounded_rect(
            full,
            CornerRadius::uniform(12.0),
            Color::from_hex(0x38BDF8).with_alpha(0.55),
            1.2,
        );

        // Header title + meta
        let dir_tag = match self.direction {
            ScrollDirection::Vertical => "纵向长图",
            ScrollDirection::Horizontal => "横向长图",
        };
        let zoom_pct = (self.zoom * 100.0).round() as u32;
        canvas.draw_text(
            &format!(
                "长截图预览与标注 · {dir_tag} ({} × {} px · {zoom_pct}%)",
                self.image.width, self.image.height
            ),
            Rect::new(16.0, 11.0, (l.btn_fit.x - 24.0).max(160.0), 24.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 13.5,
                weight: FontWeight::Bold,
                color: Color::WHITE,
                ..Default::default()
            },
        );
        self.btn_fit.paint_at(canvas, l.btn_fit);
        self.btn_actual.paint_at(canvas, l.btn_actual);
        self.btn_zoom_out.paint_at(canvas, l.btn_zoom_out);
        self.btn_zoom_in.paint_at(canvas, l.btn_zoom_in);
        self.btn_close.paint_at(canvas, l.btn_close);

        // Viewport background
        canvas.fill_rounded_rect(
            l.viewport,
            CornerRadius::uniform(8.0),
            Color::from_hex(0x020617),
        );

        // Draw ONLY the visible slice of the long screenshot so GPU texture stays tiny & 60 FPS!
        let (origin, scale) = self.img_transform(l.viewport);
        let vis_x0 = ((l.viewport.x - origin.x) / scale)
            .floor()
            .clamp(0.0, self.image.width as f32) as u32;
        let vis_y0 = ((l.viewport.y - origin.y) / scale)
            .floor()
            .clamp(0.0, self.image.height as f32) as u32;
        let vis_x1 = ((l.viewport.right() - origin.x) / scale)
            .ceil()
            .clamp(0.0, self.image.width as f32) as u32;
        let vis_y1 = ((l.viewport.bottom() - origin.y) / scale)
            .ceil()
            .clamp(0.0, self.image.height as f32) as u32;

        canvas.push_clip_rect(l.viewport);
        if vis_x1 > vis_x0 && vis_y1 > vis_y0 {
            let sw = vis_x1 - vis_x0;
            let sh = vis_y1 - vis_y0;
            self.ensure_visible_slice(vis_x0, vis_y0, sw, sh);
            if let Some(ref cache) = self.slice_cache {
                let dst = Rect::new(
                    origin.x + vis_x0 as f32 * scale,
                    origin.y + vis_y0 as f32 * scale,
                    sw as f32 * scale,
                    sh as f32 * scale,
                );
                canvas.draw_image_bgra(
                    &cache.slice.bgra,
                    cache.slice.width,
                    cache.slice.height,
                    dst,
                    1.0,
                );
            }
        }

        // Annotations in image-pixel coordinates transformed into viewport
        self.annotations.paint_all_transformed(canvas, origin, scale);
        if let Some(preview) = self.current_preview_annotation() {
            preview.paint_transformed(canvas, origin, scale);
        }

        // Live SnowAir-style transparent WYSIWYG inline text editor
        if let Some(ref edit) = self.editing_text {
            let eff = self.effective_img_text_style();
            paint_active_text_box(
                canvas,
                edit,
                &eff,
                self.stroke_color,
                origin,
                scale,
                l.viewport.y,
            );
        }

        // Live brush / ghost cursor inside viewport
        if let Some(cp) = self.cursor_pos {
            if l.viewport.contains(cp) {
                match self.tool {
                    AnnotationTool::Eraser => {
                        canvas.stroke_circle(cp, 18.0, Color::rgba(0.0, 0.0, 0.0, 0.7), 2.8);
                        canvas.stroke_circle(cp, 18.0, Color::WHITE, 1.5);
                    }
                    AnnotationTool::Mosaic => {
                        canvas.stroke_circle(cp, 16.0, Color::rgba(0.0, 0.0, 0.0, 0.65), 2.4);
                        canvas.stroke_circle(cp, 16.0, Color::from_hex(0x38BDF8), 1.4);
                    }
                    AnnotationTool::StepNumber => {
                        let next_n = self.annotations.next_step_number();
                        let ghost = Annotation::StepNumber {
                            center: cp,
                            number: next_n,
                            color: self.stroke_color.with_alpha(0.75),
                            radius: 14.0,
                        };
                        ghost.paint(canvas);
                    }
                    _ => {}
                }
            }
        }

        // Scrollbars inside viewport when image overflows
        let scaled_w = self.image.width as f32 * self.zoom;
        let scaled_h = self.image.height as f32 * self.zoom;
        if scaled_h > l.viewport.height - 16.0 {
            let track_h = (l.viewport.height - 20.0).max(20.0);
            let ratio = ((l.viewport.height - 16.0) / scaled_h).clamp(0.06, 1.0);
            let thumb_h = (track_h * ratio).max(24.0);
            let max_sy = (self.image.height as f32 - (l.viewport.height - 16.0) / self.zoom).max(1.0);
            let frac = (self.scroll_y / max_sy).clamp(0.0, 1.0);
            let tx = l.viewport.right() - 9.0;
            let ty = l.viewport.y + 10.0 + (track_h - thumb_h) * frac;
            canvas.fill_rounded_rect(
                Rect::new(tx, l.viewport.y + 10.0, 6.0, track_h),
                CornerRadius::uniform(3.0),
                Color::rgba(1.0, 1.0, 1.0, 0.12),
            );
            canvas.fill_rounded_rect(
                Rect::new(tx, ty, 6.0, thumb_h),
                CornerRadius::uniform(3.0),
                Color::from_hex(0x38BDF8).with_alpha(0.85),
            );
        }
        if scaled_w > l.viewport.width - 16.0 {
            let track_w = (l.viewport.width - 24.0).max(20.0);
            let ratio = ((l.viewport.width - 16.0) / scaled_w).clamp(0.06, 1.0);
            let thumb_w = (track_w * ratio).max(24.0);
            let max_sx = (self.image.width as f32 - (l.viewport.width - 16.0) / self.zoom).max(1.0);
            let frac = (self.scroll_x / max_sx).clamp(0.0, 1.0);
            let ty = l.viewport.bottom() - 9.0;
            let tx = l.viewport.x + 10.0 + (track_w - thumb_w) * frac;
            canvas.fill_rounded_rect(
                Rect::new(l.viewport.x + 10.0, ty, track_w, 6.0),
                CornerRadius::uniform(3.0),
                Color::rgba(1.0, 1.0, 1.0, 0.12),
            );
            canvas.fill_rounded_rect(
                Rect::new(tx, ty, thumb_w, 6.0),
                CornerRadius::uniform(3.0),
                Color::from_hex(0x34D399).with_alpha(0.85),
            );
        }
        canvas.pop_clip();

        canvas.stroke_rounded_rect(
            l.viewport,
            CornerRadius::uniform(8.0),
            Color::from_hex(0x334155),
            1.0,
        );

        // Footer toolbar
        let active_bg = Color::from_hex(0x2563EB);
        let idle_bg = Color::from_hex(0x1E293B);
        self.btn_rect.bg = if self.tool == AnnotationTool::Rect { active_bg } else { idle_bg };
        self.btn_ellipse.bg = if self.tool == AnnotationTool::Ellipse { active_bg } else { idle_bg };
        self.btn_arrow.bg = if self.tool == AnnotationTool::Arrow { active_bg } else { idle_bg };
        self.btn_pen.bg = if self.tool == AnnotationTool::Pen { active_bg } else { idle_bg };
        self.btn_text.bg = if self.tool == AnnotationTool::Text { active_bg } else { idle_bg };
        self.btn_step.bg = if self.tool == AnnotationTool::StepNumber { active_bg } else { idle_bg };
        self.btn_mosaic.bg = if self.tool == AnnotationTool::Mosaic { active_bg } else { idle_bg };
        self.btn_eraser.bg = if self.tool == AnnotationTool::Eraser { active_bg } else { idle_bg };

        self.btn_rect.paint_at(canvas, l.rect);
        self.btn_ellipse.paint_at(canvas, l.ellipse);
        self.btn_arrow.paint_at(canvas, l.arrow);
        self.btn_pen.paint_at(canvas, l.pen);
        self.btn_text.paint_at(canvas, l.text);
        self.btn_step.paint_at(canvas, l.step);
        self.btn_mosaic.paint_at(canvas, l.mosaic);
        self.btn_eraser.paint_at(canvas, l.eraser);
        self.btn_undo.paint_at(canvas, l.undo);

        let palette = [
            Color::from_hex(0xEF4444),
            Color::from_hex(0xFACC15),
            Color::from_hex(0x22C55E),
            Color::from_hex(0x38BDF8),
        ];
        for (dot_rect, col) in l.color_dots.iter().zip(palette.iter()) {
            let center = Point::new(
                dot_rect.x + dot_rect.width * 0.5,
                dot_rect.y + dot_rect.height * 0.5,
            );
            canvas.fill_circle(center, 7.0, *col);
            if self.stroke_color == *col {
                canvas.stroke_circle(center, 9.0, Color::WHITE, 1.5);
            }
        }

        // Compact hint when no tool selected
        let hint_x = l.color_dots[3].right() + 8.0;
        let hint_w = l.pin.x - hint_x - 10.0;
        if hint_w > 110.0 {
            let hint_txt = match self.tool {
                AnnotationTool::None => "滚轮浏览 · Ctrl+滚轮缩放 · 拖拽平移",
                AnnotationTool::Text => "点击图片输入文字 · Enter 确认 · Shift+Enter 换行",
                AnnotationTool::StepNumber => "点击图片依次标记 ①②③ 序号",
                AnnotationTool::Mosaic => "按住拖动涂抹马赛克",
                AnnotationTool::Eraser => "按住拖动擦除标注或马赛克",
                _ => "在图片上按住拖动绘制标注 · Ctrl+Z 撤销",
            };
            canvas.draw_text(
                hint_txt,
                Rect::new(hint_x, l.footer.y + 15.0, hint_w, 24.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.5,
                    color: Color::from_hex(0x94A3B8),
                    ..Default::default()
                },
            );
        }

        self.btn_pin.paint_at(canvas, l.pin);
        self.btn_copy.paint_at(canvas, l.copy);
        self.btn_save.paint_at(canvas, l.save);

        // SnowAir-style floating Text Typography Sub-Bar when Text tool is active
        let sub_bar_opt = if self.tool == AnnotationTool::Text {
            let sb = self.text_subbar_rects(&l, size);
            paint_text_subbar(
                canvas,
                &sb,
                &self.text_style,
                self.stroke_color,
                self.cursor_pos,
            );
            Some(sb)
        } else {
            None
        };

        // Hover tooltip above bottom tool icons / text sub-bar
        if let Some(cp) = self.cursor_pos {
            let sub_tip = sub_bar_opt
                .as_ref()
                .and_then(|sb| text_subbar_tooltip(sb, cp).map(|t| (sb.bar, t)));
            let main_tip = self.hovered_tip_item(&l, cp);
            if let Some((anchor, tip_text)) = sub_tip.or(main_tip) {
                let tip_style = TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.5,
                    weight: FontWeight::Medium,
                    color: Color::WHITE,
                    align: TextAlign::Center,
                    ..Default::default()
                };
                let measured = canvas.measure_text(tip_text, 260.0, &tip_style);
                let tip_w = (measured.width + 20.0).max(68.0);
                let tip_h = 26.0;
                let tip_x = (cp.x - tip_w * 0.5)
                    .clamp(8.0, (size.width - tip_w - 8.0).max(8.0));
                let tip_y = (anchor.y - tip_h - 6.0).max(8.0);
                let tip_rect = Rect::new(tip_x, tip_y, tip_w, tip_h);
                canvas.fill_rounded_rect(
                    tip_rect,
                    CornerRadius::uniform(6.0),
                    Color::from_hex(0x020617).with_alpha(0.95),
                );
                canvas.stroke_rounded_rect(
                    tip_rect,
                    CornerRadius::uniform(6.0),
                    Color::from_hex(0x38BDF8).with_alpha(0.75),
                    1.0,
                );
                canvas.draw_text(tip_text, tip_rect, &tip_style);
            }
        }
    }

    fn on_event(&mut self, event: &Event, size: Size, ctx: &mut EventCtx) -> EventResponse {
        let l = self.layout(size);
        let mut repaint = false;

        if let Event::Mouse(m) = event {
            if matches!(m.kind, MouseEventKind::Move) {
                self.cursor_pos = Some(m.position);
                // Guard against stuck drag/draw/erase/text-drag if MouseUp happened outside window
                if self.panning
                    || self.drawing_ann
                    || self.erasing
                    || self.editing_text.as_ref().is_some_and(|e| e.dragging)
                {
                    let ldown = unsafe {
                        (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0
                    };
                    if !ldown && self.finalize_active_drag() {
                        repaint = true;
                    }
                }
                let sub_tip = if self.tool == AnnotationTool::Text {
                    let sb = self.text_subbar_rects(&l, size);
                    text_subbar_tooltip(&sb, m.position)
                } else {
                    None
                };
                let next_tip = sub_tip.or_else(|| self.hovered_tip_item(&l, m.position).map(|(_, t)| t));
                if next_tip != self.hovered_tip {
                    self.hovered_tip = next_tip;
                    repaint = true;
                }
                if !l.viewport.contains(m.position) {
                    let on_color_dot = l.color_dots.iter().any(|r| r.contains(m.position));
                    ctx.push_command(WindowCommand::SetCursor(if on_color_dot {
                        CursorIcon::Pointer
                    } else {
                        CursorIcon::Default
                    }));
                }
            } else if matches!(m.kind, MouseEventKind::Leave) {
                self.cursor_pos = None;
                let ldown =
                    unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 };
                if !ldown && self.finalize_active_drag() {
                    repaint = true;
                }
                if self.hovered_tip.take().is_some() {
                    repaint = true;
                }
            }
        }

        // Inline text typing via WM_CHAR & IME composition (supports English + Chinese IME!)
        if let Event::Char(c) = event {
            if let Some(ref mut edit) = self.editing_text {
                if !c.ch.is_control() {
                    edit.text.push(c.ch);
                    edit.touch_caret();
                    return EventResponse::HANDLED;
                }
            }
        }
        if let Event::Composition(comp) = event {
            if comp.committed && !comp.text.is_empty() {
                if let Some(ref mut edit) = self.editing_text {
                    edit.text.push_str(&comp.text);
                    edit.touch_caret();
                    return EventResponse::HANDLED;
                }
            }
        }

        // Keyboard shortcuts
        if let Event::Key(k) = event {
            if k.is_down {
                if self.editing_text.is_some() {
                    let ctrl =
                        unsafe { (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                    match k.vk_code {
                        0x1B => {
                            self.cancel_active_text();
                            return EventResponse::HANDLED;
                        }
                        0x0D => {
                            let shift = unsafe {
                                (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0
                            };
                            if shift {
                                if let Some(ref mut edit) = self.editing_text {
                                    edit.text.push('\n');
                                    edit.touch_caret();
                                }
                            } else {
                                self.commit_active_text();
                            }
                            return EventResponse::HANDLED;
                        }
                        0x08 => {
                            if let Some(ref mut edit) = self.editing_text {
                                if ctrl {
                                    edit.text.clear();
                                } else {
                                    edit.text.pop();
                                }
                                edit.touch_caret();
                            }
                            return EventResponse::HANDLED;
                        }
                        0x56 if ctrl => {
                            if let Ok(Some(clip)) = get_clipboard_text() {
                                let clean: String = clip.chars().filter(|c| *c != '\r').take(500).collect();
                                if !clean.is_empty() {
                                    if let Some(ref mut edit) = self.editing_text {
                                        edit.text.push_str(&clean);
                                        edit.touch_caret();
                                    }
                                }
                            }
                            return EventResponse::HANDLED;
                        }
                        _ => return EventResponse::HANDLED,
                    }
                }
                if k.vk_code == 0x1B {
                    self.finalize_active_drag();
                    self.notify_closed();
                    ctx.push_command(WindowCommand::Close);
                    return EventResponse::HANDLED;
                }
                if k.vk_code == 0x5A {
                    let ctrl =
                        unsafe { (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                    if ctrl && self.annotations.undo() {
                        return EventResponse::HANDLED;
                    }
                }
            }
        }

        // While actively drawing/erasing/panning, let MouseMove / MouseUp finish the stroke cleanly
        // even if the cursor crossed over the header or footer toolbar!
        let active_drag = self.panning
            || self.drawing_ann
            || self.erasing
            || self.editing_text.as_ref().is_some_and(|e| e.dragging);

        // Header buttons (never blocked by annotation state)
        if !active_drag {
            let (c, rp) = self.btn_close.handle_event(event, l.btn_close, ctx);
            repaint |= rp;
            if c {
                self.finalize_active_drag();
                self.editing_text = None;
                self.notify_closed();
                ctx.push_command(WindowCommand::Close);
                return EventResponse::HANDLED;
            }
            let (c, rp) = self.btn_fit.handle_event(event, l.btn_fit, ctx);
            repaint |= rp;
            if c {
                self.zoom = self.fit_zoom(l.viewport);
                self.clamp_scroll(l.viewport);
                return EventResponse::HANDLED;
            }
            let (c, rp) = self.btn_actual.handle_event(event, l.btn_actual, ctx);
            repaint |= rp;
            if c {
                self.zoom = 1.0;
                self.clamp_scroll(l.viewport);
                return EventResponse::HANDLED;
            }
            let (c, rp) = self.btn_zoom_out.handle_event(event, l.btn_zoom_out, ctx);
            repaint |= rp;
            if c {
                self.zoom = (self.zoom * 0.85).clamp(0.15, 2.5);
                self.clamp_scroll(l.viewport);
                return EventResponse::HANDLED;
            }
            let (c, rp) = self.btn_zoom_in.handle_event(event, l.btn_zoom_in, ctx);
            repaint |= rp;
            if c {
                self.zoom = (self.zoom * 1.18).clamp(0.15, 2.5);
                self.clamp_scroll(l.viewport);
                return EventResponse::HANDLED;
            }
        }

        // SnowAir Text Typography Sub-Bar interaction (floating above footer)
        if !active_drag && self.tool == AnnotationTool::Text {
            let sb = self.text_subbar_rects(&l, size);
            if let Event::Mouse(m) = event {
                if matches!(m.kind, MouseEventKind::Move) && sb.bar.contains(m.position) {
                    ctx.push_command(WindowCommand::SetCursor(CursorIcon::Pointer));
                    return EventResponse::HANDLED;
                }
                if matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
                    && handle_text_subbar_click(
                        &sb,
                        m.position,
                        &mut self.text_style,
                        &mut self.stroke_color,
                    )
                {
                    if let Some(ref mut edit) = self.editing_text {
                        edit.touch_caret();
                    }
                    return EventResponse::HANDLED;
                }
                if sb.bar.contains(m.position)
                    && !matches!(m.kind, MouseEventKind::Up(MouseButton::Right))
                {
                    return EventResponse {
                        handled: true,
                        needs_repaint: repaint,
                    };
                }
            }
        }

        // Bottom tool & export buttons (skip during active viewport drag so strokes don't click buttons)
        if !active_drag {
            let (c, rp) = self.btn_rect.handle_event(event, l.rect, ctx);
            repaint |= rp;
            if c {
                self.commit_active_text();
                self.tool = toggle_tool(self.tool, AnnotationTool::Rect);
                return EventResponse::HANDLED;
            }
            let (c, rp) = self.btn_ellipse.handle_event(event, l.ellipse, ctx);
            repaint |= rp;
            if c {
                self.commit_active_text();
                self.tool = toggle_tool(self.tool, AnnotationTool::Ellipse);
                return EventResponse::HANDLED;
            }
            let (c, rp) = self.btn_arrow.handle_event(event, l.arrow, ctx);
            repaint |= rp;
            if c {
                self.commit_active_text();
                self.tool = toggle_tool(self.tool, AnnotationTool::Arrow);
                return EventResponse::HANDLED;
            }
            let (c, rp) = self.btn_pen.handle_event(event, l.pen, ctx);
            repaint |= rp;
            if c {
                self.commit_active_text();
                self.tool = toggle_tool(self.tool, AnnotationTool::Pen);
                return EventResponse::HANDLED;
            }
            let (c, rp) = self.btn_text.handle_event(event, l.text, ctx);
            repaint |= rp;
            if c {
                self.commit_active_text();
                self.tool = toggle_tool(self.tool, AnnotationTool::Text);
                return EventResponse::HANDLED;
            }
            let (c, rp) = self.btn_step.handle_event(event, l.step, ctx);
            repaint |= rp;
            if c {
                self.commit_active_text();
                self.tool = toggle_tool(self.tool, AnnotationTool::StepNumber);
                return EventResponse::HANDLED;
            }
            let (c, rp) = self.btn_mosaic.handle_event(event, l.mosaic, ctx);
            repaint |= rp;
            if c {
                self.commit_active_text();
                self.tool = toggle_tool(self.tool, AnnotationTool::Mosaic);
                return EventResponse::HANDLED;
            }
            let (c, rp) = self.btn_eraser.handle_event(event, l.eraser, ctx);
            repaint |= rp;
            if c {
                self.commit_active_text();
                self.tool = toggle_tool(self.tool, AnnotationTool::Eraser);
                return EventResponse::HANDLED;
            }
            let (c, rp) = self.btn_undo.handle_event(event, l.undo, ctx);
            repaint |= rp;
            if c {
                self.commit_active_text();
                self.annotations.undo();
                return EventResponse::HANDLED;
            }

            // Color palette dots
            let palette = [
                Color::from_hex(0xEF4444),
                Color::from_hex(0xFACC15),
                Color::from_hex(0x22C55E),
                Color::from_hex(0x38BDF8),
            ];
            if let Event::Mouse(m) = event {
                if let MouseEventKind::Down(MouseButton::Left) = m.kind {
                    for (dot_rect, col) in l.color_dots.iter().zip(palette.iter()) {
                        if dot_rect.contains(m.position) {
                            self.stroke_color = *col;
                            apply_smart_stroke_contrast(self.stroke_color, &mut self.text_style);
                            return EventResponse::HANDLED;
                        }
                    }
                }
            }

            // Export buttons: Pin / Copy / Save
            let (c, rp) = self.btn_pin.handle_event(event, l.pin, ctx);
            repaint |= rp;
            if c {
                let img = self.bake_final_image();
                (self.on_action)(LongPreviewAction::Pinned {
                    image: img,
                    screen_x: self.origin_screen_x,
                    screen_y: self.origin_screen_y,
                });
                self.notify_closed();
                ctx.push_command(WindowCommand::Close);
                return EventResponse::HANDLED;
            }
            let (c, rp) = self.btn_copy.handle_event(event, l.copy, ctx);
            repaint |= rp;
            if c {
                let img = self.bake_final_image();
                let _ = copy_bgra_to_clipboard(img.width, img.height, &img.bgra);
                (self.on_action)(LongPreviewAction::Copied(img));
                self.notify_closed();
                ctx.push_command(WindowCommand::Close);
                return EventResponse::HANDLED;
            }
            let (c, rp) = self.btn_save.handle_event(event, l.save, ctx);
            repaint |= rp;
            if c {
                let img = self.bake_final_image();
                (self.on_action)(LongPreviewAction::SavePng(img));
                self.notify_closed();
                ctx.push_command(WindowCommand::Close);
                return EventResponse::HANDLED;
            }
        }

        // Mouse wheel scroll, Ctrl+Wheel zoom, & Alt+Wheel text size inside viewport
        if let Event::Wheel(w) = event {
            if l.viewport.contains(w.position) {
                let ctrl =
                    unsafe { (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                let shift =
                    unsafe { (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
                let alt = unsafe { (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };
                if alt && self.tool == AnnotationTool::Text {
                    let step = if self.text_style.font_size >= 28.0 { 4.0 } else { 2.0 };
                    if w.delta_y > 0.0 {
                        self.text_style.font_size = (self.text_style.font_size + step).clamp(12.0, 72.0);
                    } else if w.delta_y < 0.0 {
                        self.text_style.font_size = (self.text_style.font_size - step).clamp(12.0, 72.0);
                    }
                    return EventResponse::HANDLED;
                }
                if ctrl {
                    let factor = if w.delta_y > 0.0 { 1.12 } else { 1.0 / 1.12 };
                    self.zoom = (self.zoom * factor).clamp(0.15, 2.5);
                } else if shift || self.direction == ScrollDirection::Horizontal {
                    let step = 120.0 / self.zoom;
                    self.scroll_x -= w.delta_y * step;
                } else {
                    let step = 120.0 / self.zoom;
                    self.scroll_y -= w.delta_y * step;
                }
                self.clamp_scroll(l.viewport);
                return EventResponse::HANDLED;
            }
        }

        // Mouse interactions: header drag, viewport panning, and annotation drawing
        if let Event::Mouse(m) = event {
            if l.viewport.contains(m.position) && matches!(m.kind, MouseEventKind::Move) {
                let cur = match self.tool {
                    AnnotationTool::None => CursorIcon::Move,
                    AnnotationTool::Text => CursorIcon::Text,
                    _ => CursorIcon::Crosshair,
                };
                ctx.push_command(WindowCommand::SetCursor(cur));
                if matches!(
                    self.tool,
                    AnnotationTool::Eraser
                        | AnnotationTool::Mosaic
                        | AnnotationTool::StepNumber
                ) {
                    repaint = true;
                }
            }

            match m.kind {
                MouseEventKind::Up(MouseButton::Right) => {
                    if self.editing_text.is_some() {
                        self.cancel_active_text();
                        return EventResponse::HANDLED;
                    }
                    if self.tool != AnnotationTool::None {
                        self.finalize_active_drag();
                        self.tool = AnnotationTool::None;
                        return EventResponse::HANDLED;
                    }
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    let on_header_btn = l.btn_close.contains(m.position)
                        || l.btn_fit.contains(m.position)
                        || l.btn_actual.contains(m.position)
                        || l.btn_zoom_out.contains(m.position)
                        || l.btn_zoom_in.contains(m.position);
                    if l.header.contains(m.position) && !on_header_btn {
                        ctx.push_command(WindowCommand::BeginDrag);
                        return EventResponse::HANDLED;
                    }
                    if l.viewport.contains(m.position) {
                        let img_pt = self.screen_to_img(l.viewport, m.position);
                        let img_bounds = self.img_bounds_rect();
                        if self.tool == AnnotationTool::None {
                            self.panning = true;
                            self.pan_last = m.position;
                            return EventResponse::HANDLED;
                        }
                        // Check active text drag handle / frame BEFORE `img_bounds.contains` so handles
                        // near the top/edge of the image are always draggable!
                        if self.tool == AnnotationTool::Text {
                            let (origin, scale) = self.img_transform(l.viewport);
                            let eff = self.effective_img_text_style();
                            if let Some(ref mut edit) = self.editing_text {
                                let (frame, drag_tab) = active_text_hit_rects_approx(
                                    edit,
                                    &eff,
                                    origin,
                                    scale,
                                    l.viewport.y,
                                );
                                if is_on_text_drag_zone(frame, drag_tab, m.position) {
                                    edit.dragging = true;
                                    edit.drag_offset = Point::new(
                                        img_pt.x - edit.pos.x,
                                        img_pt.y - edit.pos.y,
                                    );
                                    return EventResponse::HANDLED;
                                }
                                if frame.contains(m.position) {
                                    edit.touch_caret();
                                    return EventResponse::HANDLED;
                                }
                            }
                        }
                        if img_bounds.contains(img_pt) {
                            match self.tool {
                                AnnotationTool::Text => {
                                    self.commit_active_text();
                                    if let Some((pos, text, col, orig_st)) =
                                        self.annotations.take_text_at(img_pt)
                                    {
                                        self.stroke_color = col;
                                        let mut st = orig_st;
                                        st.font_size = (st.font_size * self.zoom).clamp(12.0, 72.0);
                                        st.stroke_width = (st.stroke_width * self.zoom).clamp(1.2, 6.0);
                                        self.text_style = st;
                                        self.editing_text = Some(ActiveTextEdit::from_existing(
                                            pos, text, col, orig_st,
                                        ));
                                    } else {
                                        self.editing_text = Some(ActiveTextEdit::new(img_pt));
                                    }
                                    return EventResponse::HANDLED;
                                }
                                AnnotationTool::StepNumber => {
                                    let next_n = self.annotations.next_step_number();
                                    self.annotations.push(Annotation::StepNumber {
                                        center: img_pt,
                                        number: next_n,
                                        color: self.stroke_color,
                                        radius: (14.0 / self.zoom).clamp(11.0, 34.0),
                                    });
                                    return EventResponse::HANDLED;
                                }
                                AnnotationTool::Mosaic => {
                                    self.drawing_ann = true;
                                    self.mosaic_cells.clear();
                                    sample_mosaic_cells(
                                        &self.image,
                                        Point::ZERO,
                                        1.0,
                                        14.0,
                                        img_pt,
                                        (16.0 / self.zoom).clamp(12.0, 42.0),
                                        Some(img_bounds),
                                        &mut self.mosaic_cells,
                                    );
                                    return EventResponse::HANDLED;
                                }
                                AnnotationTool::Eraser => {
                                    self.erasing = true;
                                    self.erase_before = Some(self.annotations.snapshot());
                                    let rad = (18.0 / self.zoom).clamp(12.0, 48.0);
                                    self.erase_changed = self.annotations.erase_at(img_pt, rad);
                                    return EventResponse::HANDLED;
                                }
                                _ => {
                                    self.drawing_ann = true;
                                    self.ann_start = img_pt;
                                    self.ann_current = img_pt;
                                    self.pen_points.clear();
                                    self.pen_points.push(img_pt);
                                    return EventResponse::HANDLED;
                                }
                            }
                        } else if self.editing_text.is_some() {
                            self.commit_active_text();
                            return EventResponse::HANDLED;
                        }
                    }
                }
                MouseEventKind::Move => {
                    if self.editing_text.as_ref().is_some_and(|e| e.dragging) {
                        let img_pt = self.screen_to_img(l.viewport, m.position);
                        if let Some(ref mut edit) = self.editing_text {
                            edit.pos = Point::new(
                                img_pt.x - edit.drag_offset.x,
                                img_pt.y - edit.drag_offset.y,
                            );
                        }
                        return EventResponse::HANDLED;
                    }
                    if self.panning {
                        let dx = (m.position.x - self.pan_last.x) / self.zoom;
                        let dy = (m.position.y - self.pan_last.y) / self.zoom;
                        self.pan_last = m.position;
                        self.scroll_x -= dx;
                        self.scroll_y -= dy;
                        self.clamp_scroll(l.viewport);
                        return EventResponse::HANDLED;
                    }
                    if self.erasing {
                        let img_pt = self.screen_to_img(l.viewport, m.position);
                        let rad = (18.0 / self.zoom).clamp(12.0, 48.0);
                        if self.annotations.erase_at(img_pt, rad) {
                            self.erase_changed = true;
                        }
                        return EventResponse::HANDLED;
                    }
                    if self.drawing_ann {
                        let img_pt = self.screen_to_img(l.viewport, m.position);
                        self.ann_current = img_pt;
                        if self.tool == AnnotationTool::Pen {
                            self.pen_points.push(img_pt);
                        } else if self.tool == AnnotationTool::Mosaic {
                            sample_mosaic_cells(
                                &self.image,
                                Point::ZERO,
                                1.0,
                                14.0,
                                img_pt,
                                (16.0 / self.zoom).clamp(12.0, 42.0),
                                Some(self.img_bounds_rect()),
                                &mut self.mosaic_cells,
                            );
                        }
                        return EventResponse::HANDLED;
                    }
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    if let Some(ref mut edit) = self.editing_text {
                        if edit.dragging {
                            edit.dragging = false;
                            edit.touch_caret();
                            return EventResponse::HANDLED;
                        }
                    }
                    if self.finalize_active_drag() {
                        return EventResponse::HANDLED;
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

    fn on_timer(&mut self, _hwnd: HWND, timer_id: usize) -> bool {
        if timer_id != 92 {
            return false;
        }
        if let Some(ref edit) = self.editing_text {
            let phase = (edit.caret_epoch.elapsed().as_millis() / 530) % 2 == 0;
            if phase != self.last_caret_phase {
                self.last_caret_phase = phase;
                return true;
            }
        }
        false
    }

    fn on_close_requested(&mut self) -> bool {
        self.notify_closed();
        false
    }
}

impl Drop for LongPreviewDelegate {
    fn drop(&mut self) {
        self.notify_closed();
    }
}

fn toggle_tool(cur: AnnotationTool, target: AnnotationTool) -> AnnotationTool {
    if cur == target {
        AnnotationTool::None
    } else {
        target
    }
}

fn normalize_rect(a: Point, b: Point) -> Rect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    Rect::new(x, y, (a.x - b.x).abs(), (a.y - b.y).abs())
}
