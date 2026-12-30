use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use aitiy_editor::{
    sample_mosaic_cells, Annotation, AnnotationStack, AnnotationTool, MosaicCell, TextAnnotStyle,
};
use aitiy_platform_win32::{
    copy_bgra_to_clipboard, hit_test_window_chain, AsyncUiaScanner, DetectedWindow, WindowHitChain,
    WM_AITIY_SCREENSHOT_ESC, WM_AITIY_UIA_UPDATED,
};
use crate::text_tool_ui::{
    active_text_hit_rects_approx, apply_smart_stroke_contrast, bake_styled_text_win32,
    build_text_subbar, handle_text_subbar_click, is_on_text_drag_zone, paint_active_text_box,
    paint_text_subbar, text_subbar_tooltip, ActiveTextEdit, TextSubBarRects, TEXT_SUBBAR_H,
};
use aitiy_screenshot::{ScreenshotImage, ScrollDirection};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ScreenToClient};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_LBUTTON, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, PostMessageW, WM_CAPTURECHANGED, WM_CLOSE,
};
use zui_backend_win32::{D2DCanvas, WindowDelegate};
use zui_core::{
    Color, CornerRadius, CursorIcon, Event, EventCtx, EventResponse, MouseButton, MouseEventKind,
    Point, Rect, Size, WindowCommand,
};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextStyle};
use zui_widgets::{Button, IconKind};

pub enum ScreenshotResult {
    Cancelled,
    Copied(ScreenshotImage),
    SavePng(ScreenshotImage),
    RunOcr(ScreenshotImage),
    RunQr(ScreenshotImage),
    LongScreenshot {
        capture_rect: Rect,
        initial: ScreenshotImage,
        direction: ScrollDirection,
    },
    Pinned {
        image: ScreenshotImage,
        screen_x: i32,
        screen_y: i32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResizeHandle {
    Nw,
    N,
    Ne,
    E,
    Se,
    S,
    Sw,
    W,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum SelectionDragMode {
    None,
    New,
    Move { start_pos: Point, orig: Rect },
    Resize { handle: ResizeHandle, orig: Rect },
}

pub struct ScreenshotOverlayDelegate {
    frozen: ScreenshotImage,
    virtual_origin: Point,
    overlay_hwnd: Arc<AtomicIsize>,
    loupe_buf: Vec<u8>,
    detected_windows: Vec<DetectedWindow>,
    uia_scanner: AsyncUiaScanner,
    initial_cursor_phys: Option<Point>,
    hover_depth_level: usize,
    last_hover_hwnd: isize,
    click_candidate_window: Option<Rect>,
    selecting: bool,
    drag_mode: SelectionDragMode,
    sel_start: Point,
    selection: Option<Rect>,
    tool: AnnotationTool,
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
    stroke_color: Color,
    last_dpi: f32,
    cursor_pos: Option<Point>,
    hovered_tip: Option<&'static str>,
    last_click_time: Option<Instant>,
    last_click_pos: Point,

    btn_rect: Button,
    btn_ellipse: Button,
    btn_arrow: Button,
    btn_pen: Button,
    btn_text: Button,
    btn_step: Button,
    btn_mosaic: Button,
    btn_eraser: Button,
    btn_undo: Button,
    btn_long_v: Button,
    btn_long_h: Button,
    btn_ocr: Button,
    btn_qr: Button,
    btn_pin: Button,
    btn_copy: Button,
    btn_save: Button,
    btn_cancel: Button,

    on_finish: Option<Box<dyn FnOnce(ScreenshotResult)>>,
}

impl ScreenshotOverlayDelegate {
    pub fn new(
        frozen: ScreenshotImage,
        virtual_origin: Point,
        detected_windows: Vec<DetectedWindow>,
        initial_cursor_phys: Option<Point>,
        uia_notify_hwnd: Arc<AtomicIsize>,
        on_finish: Box<dyn FnOnce(ScreenshotResult)>,
    ) -> Self {
        let overlay_hwnd = Arc::clone(&uia_notify_hwnd);
        let uia_scanner = AsyncUiaScanner::spawn(detected_windows.clone(), uia_notify_hwnd);
        // Kick off immediate point-guided UIA+MSAA probe for the initial cursor position!
        if let Some(phys) = initial_cursor_phys {
            uia_scanner.update_cursor(phys);
        }
        let btn_bg = Color::from_hex(0x1E293B);
        let btn_hover = Color::from_hex(0x334155);
        Self {
            frozen,
            virtual_origin,
            overlay_hwnd,
            loupe_buf: vec![0u8; 99 * 99 * 4],
            detected_windows,
            uia_scanner,
            initial_cursor_phys,
            hover_depth_level: 0,
            last_hover_hwnd: 0,
            click_candidate_window: None,
            selecting: false,
            drag_mode: SelectionDragMode::None,
            sel_start: Point::ZERO,
            selection: None,
            tool: AnnotationTool::None,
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
            stroke_color: Color::from_hex(0xEF4444),
            last_dpi: 1.0,
            cursor_pos: None,
            hovered_tip: None,
            last_click_time: None,
            last_click_pos: Point::ZERO,
            btn_rect: Button::new("", btn_bg, btn_hover, Color::WHITE)
                .with_icon(IconKind::RectTool)
                .with_radius(7.0),
            btn_ellipse: Button::new("", btn_bg, btn_hover, Color::WHITE)
                .with_icon(IconKind::EllipseTool)
                .with_radius(7.0),
            btn_arrow: Button::new("", btn_bg, btn_hover, Color::WHITE)
                .with_icon(IconKind::ArrowTool)
                .with_radius(7.0),
            btn_pen: Button::new("", btn_bg, btn_hover, Color::WHITE)
                .with_icon(IconKind::PenTool)
                .with_radius(7.0),
            btn_text: Button::new("", btn_bg, btn_hover, Color::WHITE)
                .with_icon(IconKind::TextTool)
                .with_radius(7.0),
            btn_step: Button::new("", btn_bg, btn_hover, Color::WHITE)
                .with_icon(IconKind::StepNumber)
                .with_radius(7.0),
            btn_mosaic: Button::new("", btn_bg, btn_hover, Color::WHITE)
                .with_icon(IconKind::MosaicTool)
                .with_radius(7.0),
            btn_eraser: Button::new("", btn_bg, btn_hover, Color::WHITE)
                .with_icon(IconKind::EraserTool)
                .with_radius(7.0),
            btn_undo: Button::new("", btn_bg, btn_hover, Color::WHITE)
                .with_icon(IconKind::Undo)
                .with_radius(7.0),
            btn_long_v: Button::new(
                "",
                Color::from_hex(0x0369A1),
                Color::from_hex(0x0284C7),
                Color::WHITE,
            )
            .with_icon(IconKind::ScrollDown)
            .with_radius(7.0),
            btn_long_h: Button::new(
                "",
                Color::from_hex(0x0369A1),
                Color::from_hex(0x0284C7),
                Color::WHITE,
            )
            .with_icon(IconKind::ScrollRight)
            .with_radius(7.0),
            btn_ocr: Button::new(
                "",
                Color::from_hex(0x7C3AED),
                Color::from_hex(0x8B5CF6),
                Color::WHITE,
            )
            .with_icon(IconKind::Ocr)
            .with_radius(7.0),
            btn_qr: Button::new(
                "",
                Color::from_hex(0xD97706),
                Color::from_hex(0xF59E0B),
                Color::WHITE,
            )
            .with_icon(IconKind::QrCode)
            .with_radius(7.0),
            btn_pin: Button::new(
                "",
                Color::from_hex(0x0E7490),
                Color::from_hex(0x06B6D4),
                Color::WHITE,
            )
            .with_icon(IconKind::Pin)
            .with_radius(7.0),
            btn_copy: Button::new(
                "",
                Color::from_hex(0x2563EB),
                Color::from_hex(0x3B82F6),
                Color::WHITE,
            )
            .with_icon(IconKind::Copy)
            .with_radius(7.0),
            btn_save: Button::new(
                "",
                Color::from_hex(0x059669),
                Color::from_hex(0x10B981),
                Color::WHITE,
            )
            .with_icon(IconKind::Save)
            .with_radius(7.0),
            btn_cancel: Button::new(
                "",
                Color::from_hex(0x334155),
                Color::from_hex(0xEF4444),
                Color::WHITE,
            )
            .with_icon(IconKind::Close)
            .with_radius(7.0),
            on_finish: Some(on_finish),
        }
    }

    fn toolbar_rects(&self, sel: Rect, viewport: Size) -> ToolbarRects {
        // Compute exact content width dynamically so buttons can NEVER overflow the background bar.
        let pad_x = 8.0;
        let est_w = 752.0;
        let bar_h = 42.0;
        let x = sel.x.clamp(8.0, (viewport.width - est_w - 8.0).max(8.0));
        let y = if sel.bottom() + 10.0 + bar_h <= viewport.height {
            sel.bottom() + 10.0
        } else if sel.y - 10.0 - bar_h >= 8.0 {
            sel.y - 10.0 - bar_h
        } else {
            (sel.bottom() - bar_h - 8.0).max(8.0)
        };
        let mut cx = x + pad_x;
        let by = y + 5.0;
        let bh = 32.0;
        let mut next = |w: f32, gap_after: f32| {
            let r = Rect::new(cx, by, w, bh);
            cx += w + gap_after;
            r
        };
        let rect = next(32.0, 4.0);
        let ellipse = next(32.0, 4.0);
        let arrow = next(32.0, 4.0);
        let pen = next(32.0, 4.0);
        let text = next(32.0, 4.0);
        let step = next(32.0, 4.0);
        let mosaic = next(32.0, 4.0);
        let eraser = next(32.0, 4.0);
        let undo = next(32.0, 12.0);

        let color_dots = [
            next(18.0, 4.0),
            next(18.0, 4.0),
            next(18.0, 4.0),
            next(18.0, 12.0),
        ];

        let long_v = next(34.0, 4.0);
        let long_h = next(34.0, 12.0);
        let ocr = next(32.0, 4.0);
        let qr = next(32.0, 4.0);
        let pin = next(32.0, 12.0);
        let copy = next(34.0, 4.0);
        let save = next(34.0, 4.0);
        let cancel = next(32.0, 0.0);

        // Always size the background bar from the true right edge of the last button + right padding!
        let actual_w = (cx - x) + pad_x;
        let bar = Rect::new(x, y, actual_w, bar_h);

        ToolbarRects {
            bar,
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
            long_v,
            long_h,
            ocr,
            qr,
            pin,
            copy,
            save,
            cancel,
        }
    }

    fn hovered_toolbar_item(&self, tb: &ToolbarRects, pt: Point) -> Option<(Rect, &'static str)> {
        let items: [(Rect, &'static str); 21] = [
            (tb.rect, "矩形标注"),
            (tb.ellipse, "椭圆标注"),
            (tb.arrow, "箭头标注"),
            (tb.pen, "自由画笔"),
            (tb.text, "文字输入 (点击输入 · Enter 确认)"),
            (tb.step, "圆圈序号标记 (①②③)"),
            (tb.mosaic, "马赛克画笔"),
            (tb.eraser, "橡皮擦 (擦除标注/马赛克)"),
            (tb.undo, "撤销上一步 (Ctrl+Z)"),
            (tb.color_dots[0], "画笔颜色：红色"),
            (tb.color_dots[1], "画笔颜色：黄色"),
            (tb.color_dots[2], "画笔颜色：绿色"),
            (tb.color_dots[3], "画笔颜色：天蓝"),
            (tb.long_v, "纵向滚动长截图 (↓)"),
            (tb.long_h, "横向滚动长截图 (→)"),
            (tb.ocr, "离线文字识别 (OCR)"),
            (tb.qr, "识别二维码"),
            (tb.pin, "置顶贴图到屏幕"),
            (tb.copy, "复制到剪贴板 (Enter / 双击)"),
            (tb.save, "保存为 PNG 图片"),
            (tb.cancel, "取消截图 (Esc / 右键)"),
        ];
        items.into_iter().find(|(r, _)| r.contains(pt))
    }

    fn text_subbar_rects(&self, tb: &ToolbarRects, viewport: Size) -> TextSubBarRects {
        let sub_y = if tb.bar.bottom() + 6.0 + TEXT_SUBBAR_H <= viewport.height - 6.0 {
            tb.bar.bottom() + 6.0
        } else {
            (tb.bar.y - TEXT_SUBBAR_H - 6.0).max(8.0)
        };
        build_text_subbar(tb.bar.x, sub_y, viewport)
    }

    fn commit_active_text(&mut self) {
        if let Some(edit) = self.editing_text.take() {
            if !edit.text.trim().is_empty() {
                self.annotations.push(Annotation::Text {
                    pos: edit.pos,
                    text: edit.text,
                    color: self.stroke_color,
                    style: self.text_style,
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

    fn crop_and_bake_with_phys_rect(&mut self, sel: Rect) -> Option<(ScreenshotImage, Rect)> {
        self.commit_active_text();
        let x0 = (sel.x * self.last_dpi)
            .round()
            .clamp(0.0, self.frozen.width as f32);
        let y0 = (sel.y * self.last_dpi)
            .round()
            .clamp(0.0, self.frozen.height as f32);
        let x1 = ((sel.x + sel.width) * self.last_dpi)
            .round()
            .clamp(0.0, self.frozen.width as f32);
        let y1 = ((sel.y + sel.height) * self.last_dpi)
            .round()
            .clamp(0.0, self.frozen.height as f32);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let local_phys = Rect::new(x0, y0, x1 - x0, y1 - y0);
        let mut cropped = self.frozen.crop(local_phys)?;
        self.annotations.bake_into_bgra_with_styled_text_raster(
            &mut cropped,
            Point::new(sel.x, sel.y),
            self.last_dpi,
            bake_styled_text_win32,
        );
        // Guarantee exact integer pixel match between `cropped.(width, height)` and `screen_phys_rect`!
        let screen_phys = Rect::new(
            self.virtual_origin.x.round() + x0,
            self.virtual_origin.y.round() + y0,
            cropped.width as f32,
            cropped.height as f32,
        );
        Some((cropped, screen_phys))
    }

    fn crop_and_bake(&mut self, sel: Rect) -> Option<ScreenshotImage> {
        self.crop_and_bake_with_phys_rect(sel).map(|(img, _)| img)
    }

    fn cleanup_and_cancel(&mut self) {
        self.uia_scanner.stop();
        self.frozen.bgra = Vec::new();
        self.frozen.width = 0;
        self.frozen.height = 0;
        self.detected_windows.clear();
        if let Some(cb) = self.on_finish.take() {
            cb(ScreenshotResult::Cancelled);
        }
    }

    fn finish_with(&mut self, result: ScreenshotResult, ctx: &mut EventCtx) {
        // Immediately stop background UIA scanner & drop large frozen desktop BGRA buffer!
        self.uia_scanner.stop();
        self.frozen.bgra = Vec::new();
        self.frozen.width = 0;
        self.frozen.height = 0;
        self.detected_windows.clear();
        if let Some(cb) = self.on_finish.take() {
            cb(result);
        }
        ctx.push_command(WindowCommand::Close);
    }

    /// Resolves the SnowAir-style strictly-contained hierarchy (UIA lazy-tree descent +
    /// dual-HWND + MSAA fallback + Desktop icons -> parent panels -> top-level window) at `logical_pt`.
    fn detect_chain_at_logical(
        &mut self,
        logical_pt: Point,
        dpi_scale: f32,
    ) -> Option<(Rect, Rect, WindowHitChain, usize)> {
        let scale = dpi_scale.max(0.5);
        let phys_pt = Point::new(
            self.virtual_origin.x + logical_pt.x * scale,
            self.virtual_origin.y + logical_pt.y * scale,
        );
        let chain = self
            .uia_scanner
            .latest_chain_for(phys_pt)
            .or_else(|| hit_test_window_chain(&self.detected_windows, phys_pt, None))?;

        if chain.hwnd != self.last_hover_hwnd {
            self.last_hover_hwnd = chain.hwnd;
            self.hover_depth_level = 0;
        }
        let idx = self
            .hover_depth_level
            .min(chain.levels_phys.len().saturating_sub(1));
        let chosen_phys = chain.levels_phys[idx];
        let logical_rect = Rect::new(
            (chosen_phys.x - self.virtual_origin.x) / scale,
            (chosen_phys.y - self.virtual_origin.y) / scale,
            chosen_phys.width / scale,
            chosen_phys.height / scale,
        );
        Some((logical_rect, chosen_phys, chain, idx))
    }

    fn begin_mouse_capture(&self) {
        let raw = self.overlay_hwnd.load(Ordering::Acquire);
        if raw != 0 {
            unsafe {
                let _ = SetCapture(HWND(raw as *mut std::ffi::c_void));
            }
        }
    }

    fn end_mouse_capture(&self) {
        unsafe {
            let _ = ReleaseCapture();
        }
    }

    /// Samples the live OS hardware cursor position in logical overlay coordinates right at
    /// paint time so the rendered selection corner tracks the crosshair with zero queue lag.
    fn sample_live_cursor_logical(&self, dpi_scale: f32) -> Option<Point> {
        let raw = self.overlay_hwnd.load(Ordering::Acquire);
        if raw == 0 {
            return None;
        }
        let mut pt = POINT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_err() {
                return None;
            }
            let _ = ScreenToClient(HWND(raw as *mut std::ffi::c_void), &mut pt);
        }
        let s = dpi_scale.max(0.5);
        Some(Point::new(pt.x as f32 / s, pt.y as f32 / s))
    }

    fn is_dragging_selection(&self) -> bool {
        self.selecting || self.drag_mode != SelectionDragMode::None
    }

    fn paint_cursor_loupe(
        &mut self,
        canvas: &mut D2DCanvas<'_>,
        cursor: Point,
        viewport: Size,
        dpi_scale: f32,
    ) {
        if self.frozen.width == 0 || self.frozen.height == 0 {
            return;
        }
        let px = ((cursor.x * dpi_scale).round() as i32).clamp(0, self.frozen.width as i32 - 1);
        let py = ((cursor.y * dpi_scale).round() as i32).clamp(0, self.frozen.height as i32 - 1);
        let screen_x = self.virtual_origin.x.round() as i32 + px;
        let screen_y = self.virtual_origin.y.round() as i32 + py;

        let card_w = 148.0;
        let card_h = 152.0;
        let mut x = cursor.x + 18.0;
        let mut y = cursor.y + 18.0;
        if x + card_w + 8.0 > viewport.width {
            x = (cursor.x - card_w - 18.0).max(8.0);
        }
        if y + card_h + 8.0 > viewport.height {
            y = (cursor.y - card_h - 18.0).max(8.0);
        }

        let card = Rect::new(x, y, card_w, card_h);
        canvas.fill_rounded_rect(
            card,
            CornerRadius::uniform(8.0),
            Color::from_hex(0x0F172A).with_alpha(0.92),
        );
        canvas.stroke_rounded_rect(
            card,
            CornerRadius::uniform(8.0),
            Color::from_hex(0x38BDF8).with_alpha(0.75),
            1.1,
        );

        // 9x9 zoomed pixel loupe (11x11 px per cell -> 99x99 BGRA blit in 1 D2D draw call instead of 81)
        const GRID_N: i32 = 9;
        const HALF: i32 = GRID_N / 2;
        const CELL_PX: usize = 11;
        const LOUPE_SIDE: usize = (GRID_N as usize) * CELL_PX;
        let cell = CELL_PX as f32;
        let grid_size = LOUPE_SIDE as f32;
        let gx = x + (card_w - grid_size) * 0.5;
        let gy = y + 8.0;
        let fw = self.frozen.width as i32;
        let fh = self.frozen.height as i32;

        if self.loupe_buf.len() != LOUPE_SIDE * LOUPE_SIDE * 4 {
            self.loupe_buf.resize(LOUPE_SIDE * LOUPE_SIDE * 4, 255);
        }
        let mut center_rgb = (0u8, 0u8, 0u8);
        for dy in -HALF..=HALF {
            let sy = (py + dy).clamp(0, fh - 1) as usize;
            let cell_y0 = ((dy + HALF) as usize) * CELL_PX;
            for dx in -HALF..=HALF {
                let sx = (px + dx).clamp(0, fw - 1) as usize;
                let idx = (sy * self.frozen.width as usize + sx) * 4;
                let b = self.frozen.bgra[idx];
                let g = self.frozen.bgra[idx + 1];
                let r = self.frozen.bgra[idx + 2];
                if dx == 0 && dy == 0 {
                    center_rgb = (r, g, b);
                }
                let cell_x0 = ((dx + HALF) as usize) * CELL_PX;
                let px_bytes = [b, g, r, 255u8];
                for ry in 0..CELL_PX {
                    let row_start = ((cell_y0 + ry) * LOUPE_SIDE + cell_x0) * 4;
                    for rx in 0..CELL_PX {
                        let o = row_start + rx * 4;
                        self.loupe_buf[o..o + 4].copy_from_slice(&px_bytes);
                    }
                }
            }
        }
        canvas.draw_image_bgra(
            &self.loupe_buf,
            LOUPE_SIDE as u32,
            LOUPE_SIDE as u32,
            Rect::new(gx, gy, grid_size, grid_size),
            1.0,
        );
        // Subtle crosshair & center pixel highlight
        canvas.stroke_rect(
            Rect::new(gx, gy, grid_size, grid_size),
            Color::from_hex(0x475569),
            1.0,
        );
        let cx_cell = gx + HALF as f32 * cell;
        let cy_cell = gy + HALF as f32 * cell;
        canvas.stroke_rect(
            Rect::new(cx_cell, cy_cell, cell, cell),
            Color::from_hex(0x38BDF8),
            1.6,
        );

        // Position text: exact screen (X, Y)
        let info_y = gy + grid_size + 5.0;
        canvas.draw_text(
            &format!("位置 ({screen_x}, {screen_y})"),
            Rect::new(x + 8.0, info_y, card_w - 16.0, 18.0),
            &TextStyle {
                font_family: "Consolas".into(),
                font_size: 11.0,
                weight: FontWeight::SemiBold,
                color: Color::WHITE,
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        // Live color swatch + HEX code
        let (cr, cg, cb) = center_rgb;
        let swatch = Rect::new(x + 18.0, info_y + 20.0, 12.0, 12.0);
        canvas.fill_rounded_rect(
            swatch,
            CornerRadius::uniform(3.0),
            Color::rgba(cr as f32 / 255.0, cg as f32 / 255.0, cb as f32 / 255.0, 1.0),
        );
        canvas.stroke_rounded_rect(
            swatch,
            CornerRadius::uniform(3.0),
            Color::WHITE.with_alpha(0.7),
            0.8,
        );
        canvas.draw_text(
            &format!("#{cr:02X}{cg:02X}{cb:02X}"),
            Rect::new(x + 34.0, info_y + 18.0, card_w - 44.0, 16.0),
            &TextStyle {
                font_family: "Consolas".into(),
                font_size: 11.0,
                color: Color::from_hex(0x94A3B8),
                ..Default::default()
            },
        );
    }

    fn current_preview_annotation(&self) -> Option<Annotation> {
        if !self.drawing_ann {
            return None;
        }
        match self.tool {
            AnnotationTool::Rect => Some(Annotation::Rect {
                rect: normalize_rect(self.ann_start, self.ann_current),
                color: self.stroke_color,
                stroke_width: 2.8,
            }),
            AnnotationTool::Ellipse => Some(Annotation::Ellipse {
                rect: normalize_rect(self.ann_start, self.ann_current),
                color: self.stroke_color,
                stroke_width: 2.8,
            }),
            AnnotationTool::Arrow => Some(Annotation::Arrow {
                from: self.ann_start,
                to: self.ann_current,
                color: self.stroke_color,
                stroke_width: 3.0,
            }),
            AnnotationTool::Pen => Some(Annotation::Pen {
                points: self.pen_points.clone(),
                color: self.stroke_color,
                stroke_width: 3.0,
            }),
            AnnotationTool::Mosaic if !self.mosaic_cells.is_empty() => Some(Annotation::Mosaic {
                cells: self.mosaic_cells.clone(),
                block_size: 10.0,
            }),
            _ => None,
        }
    }
}

struct ToolbarRects {
    bar: Rect,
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
    long_v: Rect,
    long_h: Rect,
    ocr: Rect,
    qr: Rect,
    pin: Rect,
    copy: Rect,
    save: Rect,
    cancel: Rect,
}

impl WindowDelegate for ScreenshotOverlayDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, dpi_scale: f32) {
        self.last_dpi = dpi_scale;
        if self.drag_mode != SelectionDragMode::None {
            if let Some(live_pt) = self.sample_live_cursor_logical(dpi_scale) {
                self.cursor_pos = Some(live_pt);
                match self.drag_mode {
                    SelectionDragMode::New => {
                        let moved = ((live_pt.x - self.sel_start.x).powi(2)
                            + (live_pt.y - self.sel_start.y).powi(2))
                        .sqrt();
                        if moved >= 2.0 {
                            self.click_candidate_window = None;
                            self.selection = Some(normalize_rect(self.sel_start, live_pt));
                        }
                    }
                    SelectionDragMode::Move { start_pos, orig } => {
                        let dx = live_pt.x - start_pos.x;
                        let dy = live_pt.y - start_pos.y;
                        let max_x = (size.width - orig.width).max(0.0);
                        let max_y = (size.height - orig.height).max(0.0);
                        let nx = (orig.x + dx).clamp(0.0, max_x);
                        let ny = (orig.y + dy).clamp(0.0, max_y);
                        self.selection = Some(Rect::new(nx, ny, orig.width, orig.height));
                    }
                    SelectionDragMode::Resize { handle, orig } => {
                        self.selection = Some(apply_resize_handle(orig, handle, live_pt, size));
                    }
                    SelectionDragMode::None => {}
                }
            }
        } else if self.cursor_pos.is_none() {
            if let Some(phys) = self.initial_cursor_phys.take() {
                let s = dpi_scale.max(0.5);
                self.cursor_pos = Some(Point::new(
                    (phys.x - self.virtual_origin.x) / s,
                    (phys.y - self.virtual_origin.y) / s,
                ));
            }
        }
        // 1. Frozen full-desktop screenshot (opaque full-surface blit; skip redundant clear() to save 16MB+ VRAM write/frame)
        canvas.draw_image_bgra(
            &self.frozen.bgra,
            self.frozen.width,
            self.frozen.height,
            Rect::new(0.0, 0.0, size.width, size.height),
            1.0,
        );

        let mask = Color::rgba(0.0, 0.0, 0.0, 0.48);

        if let Some(sel) = self.selection {
            // 2. Dim outside the selected rectangle
            canvas.fill_rect(Rect::new(0.0, 0.0, size.width, sel.y), mask);
            canvas.fill_rect(
                Rect::new(0.0, sel.bottom(), size.width, (size.height - sel.bottom()).max(0.0)),
                mask,
            );
            canvas.fill_rect(Rect::new(0.0, sel.y, sel.x, sel.height), mask);
            canvas.fill_rect(
                Rect::new(sel.right(), sel.y, (size.width - sel.right()).max(0.0), sel.height),
                mask,
            );

            // 3. Vector annotations, mosaic & live inline text editor clipped inside selection
            canvas.push_clip_rect(sel);
            self.annotations.paint_all(canvas);
            if let Some(preview) = self.current_preview_annotation() {
                preview.paint(canvas);
            }
            if let Some(ref edit) = self.editing_text {
                paint_active_text_box(
                    canvas,
                    edit,
                    &self.text_style,
                    self.stroke_color,
                    Point::ZERO,
                    1.0,
                    sel.y,
                );
            }
            // Live cursor brush ring for Mosaic / Eraser / StepNumber inside selection
            if !self.selecting {
                if let Some(cp) = self.cursor_pos {
                    if sel.contains(cp) {
                        match self.tool {
                            AnnotationTool::Eraser => {
                                canvas.stroke_circle(cp, 16.0, Color::rgba(0.0, 0.0, 0.0, 0.7), 2.8);
                                canvas.stroke_circle(cp, 16.0, Color::WHITE, 1.5);
                            }
                            AnnotationTool::Mosaic => {
                                canvas.stroke_circle(cp, 14.0, Color::rgba(0.0, 0.0, 0.0, 0.65), 2.4);
                                canvas.stroke_circle(cp, 14.0, Color::from_hex(0x38BDF8), 1.4);
                            }
                            AnnotationTool::StepNumber => {
                                let next_n = self.annotations.next_step_number();
                                let ghost = Annotation::StepNumber {
                                    center: cp,
                                    number: next_n,
                                    color: self.stroke_color.with_alpha(0.75),
                                    radius: 13.0,
                                };
                                ghost.paint(canvas);
                            }
                            _ => {}
                        }
                    }
                }
            }
            canvas.pop_clip();

            // 4. Crisp selection frame + 8 corner/edge handles + size pill
            canvas.stroke_rect(sel, Color::from_hex(0x38BDF8), 2.0);
            let hs = 6.0;
            let mx = sel.x + sel.width * 0.5;
            let my = sel.y + sel.height * 0.5;
            for (hx, hy) in [
                (sel.x, sel.y),
                (mx, sel.y),
                (sel.right(), sel.y),
                (sel.right(), my),
                (sel.right(), sel.bottom()),
                (mx, sel.bottom()),
                (sel.x, sel.bottom()),
                (sel.x, my),
            ] {
                let hr = Rect::new(hx - hs * 0.5, hy - hs * 0.5, hs, hs);
                canvas.fill_rect(hr, Color::WHITE);
                canvas.stroke_rect(hr, Color::from_hex(0x38BDF8), 1.2);
            }
            let px = (self.virtual_origin.x + sel.x * dpi_scale).round() as i32;
            let py = (self.virtual_origin.y + sel.y * dpi_scale).round() as i32;
            let pw = (sel.width * dpi_scale).round() as u32;
            let ph = (sel.height * dpi_scale).round() as u32;
            let badge_w = 216.0;
            let badge_x = sel.x.clamp(6.0, (size.width - badge_w - 6.0).max(6.0));
            let badge_y = if sel.y >= 30.0 { sel.y - 28.0 } else { sel.y + 6.0 };
            let badge = Rect::new(badge_x, badge_y, badge_w, 22.0);
            canvas.fill_rounded_rect(
                badge,
                CornerRadius::uniform(5.0),
                Color::from_hex(0x0F172A).with_alpha(0.90),
            );
            canvas.stroke_rounded_rect(
                badge,
                CornerRadius::uniform(5.0),
                Color::from_hex(0x38BDF8).with_alpha(0.6),
                1.0,
            );
            canvas.draw_text(
                &format!("({px}, {py}) · {pw} × {ph} px"),
                badge,
                &TextStyle {
                    font_family: "Consolas".into(),
                    font_size: 11.5,
                    weight: FontWeight::SemiBold,
                    color: Color::WHITE,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );

            // 5. Floating annotation & action toolbar
            if !self.is_dragging_selection() && sel.width >= 10.0 && sel.height >= 10.0 {
                let tb = self.toolbar_rects(sel, size);
                canvas.fill_rounded_rect(
                    tb.bar,
                    CornerRadius::uniform(11.0),
                    Color::from_hex(0x0F172A).with_alpha(0.95),
                );
                canvas.stroke_rounded_rect(
                    tb.bar,
                    CornerRadius::uniform(11.0),
                    Color::from_hex(0x38BDF8).with_alpha(0.45),
                    1.1,
                );
                // Crisp vertical group dividers between tool clusters
                let div_col = Color::from_hex(0x334155);
                for div_x in [
                    tb.undo.right() + 6.0,
                    tb.color_dots[3].right() + 6.0,
                    tb.long_h.right() + 6.0,
                    tb.pin.right() + 6.0,
                ] {
                    canvas.draw_line(
                        Point::new(div_x, tb.bar.y + 9.0),
                        Point::new(div_x, tb.bar.bottom() - 9.0),
                        div_col,
                        1.0,
                    );
                }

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

                self.btn_rect.paint_at(canvas, tb.rect);
                self.btn_ellipse.paint_at(canvas, tb.ellipse);
                self.btn_arrow.paint_at(canvas, tb.arrow);
                self.btn_pen.paint_at(canvas, tb.pen);
                self.btn_text.paint_at(canvas, tb.text);
                self.btn_step.paint_at(canvas, tb.step);
                self.btn_mosaic.paint_at(canvas, tb.mosaic);
                self.btn_eraser.paint_at(canvas, tb.eraser);
                self.btn_undo.paint_at(canvas, tb.undo);
                let palette = [
                    Color::from_hex(0xEF4444),
                    Color::from_hex(0xFACC15),
                    Color::from_hex(0x22C55E),
                    Color::from_hex(0x38BDF8),
                ];
                for (dot_rect, col) in tb.color_dots.iter().zip(palette.iter()) {
                    let center = Point::new(
                        dot_rect.x + dot_rect.width * 0.5,
                        dot_rect.y + dot_rect.height * 0.5,
                    );
                    canvas.fill_circle(center, 6.5, *col);
                    if self.stroke_color == *col {
                        canvas.stroke_circle(center, 8.5, Color::WHITE, 1.5);
                    }
                }
                self.btn_long_v.paint_at(canvas, tb.long_v);
                self.btn_long_h.paint_at(canvas, tb.long_h);
                self.btn_ocr.paint_at(canvas, tb.ocr);
                self.btn_qr.paint_at(canvas, tb.qr);
                self.btn_pin.paint_at(canvas, tb.pin);
                self.btn_copy.paint_at(canvas, tb.copy);
                self.btn_save.paint_at(canvas, tb.save);
                self.btn_cancel.paint_at(canvas, tb.cancel);

                // SnowAir-style floating Text Typography Sub-Bar when Text tool is active
                let sub_bar_opt = if self.tool == AnnotationTool::Text {
                    let sb = self.text_subbar_rects(&tb, size);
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

                // Floating hover tooltip pill describing the hovered icon button
                if let Some(cp) = self.cursor_pos {
                    let sub_tip = sub_bar_opt
                        .as_ref()
                        .and_then(|sb| text_subbar_tooltip(sb, cp).map(|t| (sb.bar, t)));
                    let main_tip = self.hovered_toolbar_item(&tb, cp);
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
                            .clamp(6.0, (size.width - tip_w - 6.0).max(6.0));
                        let tip_y = if anchor.bottom() + 8.0 + tip_h <= size.height
                            && sub_bar_opt
                                .as_ref()
                                .is_none_or(|sb| anchor.y == sb.bar.y || sb.bar.y < tb.bar.y)
                        {
                            anchor.bottom() + 8.0
                        } else {
                            (anchor.y - 8.0 - tip_h).max(6.0)
                        };
                        let tip_rect = Rect::new(tip_x, tip_y, tip_w, tip_h);
                        canvas.fill_rounded_rect(
                            tip_rect,
                            CornerRadius::uniform(6.0),
                            Color::from_hex(0x020617).with_alpha(0.94),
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
        } else {
            // Auto-detect window / UIA internal sub-region under cursor and highlight with glowing border!
            let detected = self
                .cursor_pos
                .and_then(|cp| self.detect_chain_at_logical(cp, dpi_scale));

            if let Some((win_rect, chosen_phys, chain, idx)) = detected {
                let total_levels = chain.levels_phys.len();
                let is_subregion = idx + 1 < total_levels;

                // Dim everything OUTSIDE the detected region so the target pops brightly
                canvas.fill_rect(Rect::new(0.0, 0.0, size.width, win_rect.y.max(0.0)), mask);
                canvas.fill_rect(
                    Rect::new(
                        0.0,
                        win_rect.bottom(),
                        size.width,
                        (size.height - win_rect.bottom()).max(0.0),
                    ),
                    mask,
                );
                canvas.fill_rect(
                    Rect::new(0.0, win_rect.y, win_rect.x.max(0.0), win_rect.height),
                    mask,
                );
                canvas.fill_rect(
                    Rect::new(
                        win_rect.right(),
                        win_rect.y,
                        (size.width - win_rect.right()).max(0.0),
                        win_rect.height,
                    ),
                    mask,
                );

                // Soft glowing outer halo + crisp vibrant primary highlight border
                let glow_color = if is_subregion {
                    Color::from_hex(0x34D399)
                } else {
                    Color::from_hex(0x38BDF8)
                };
                canvas.stroke_rect(win_rect, glow_color.with_alpha(0.35), 6.5);
                canvas.stroke_rect(win_rect, glow_color, 2.6);

                // Crisp white L-shaped corner accents
                let arm = 16.0f32.min(win_rect.width * 0.25).min(win_rect.height * 0.25);
                let (l, t, r, b) = (win_rect.x, win_rect.y, win_rect.right(), win_rect.bottom());
                for (p1, p2) in [
                    (Point::new(l, t), Point::new(l + arm, t)),
                    (Point::new(l, t), Point::new(l, t + arm)),
                    (Point::new(r, t), Point::new(r - arm, t)),
                    (Point::new(r, t), Point::new(r, t + arm)),
                    (Point::new(l, b), Point::new(l + arm, b)),
                    (Point::new(l, b), Point::new(l, b - arm)),
                    (Point::new(r, b), Point::new(r - arm, b)),
                    (Point::new(r, b), Point::new(r, b - arm)),
                ] {
                    canvas.draw_line(p1, p2, Color::WHITE.with_alpha(0.95), 2.8);
                }

                // Floating badge showing window title, hierarchy level, exact size, and hint
                let short_title: String = if chain.title.chars().count() > 20 {
                    format!("{}…", chain.title.chars().take(19).collect::<String>())
                } else {
                    chain.title.clone()
                };
                let pw = chosen_phys.width.round() as u32;
                let ph = chosen_phys.height.round() as u32;
                let label = if total_levels > 1 {
                    let scope = if is_subregion { "子区域" } else { "整窗" };
                    format!(
                        "{short_title} [{scope} {}/{total_levels}] · {pw}×{ph} px · 单击选中 · 滚轮/Tab 切层级",
                        idx + 1
                    )
                } else {
                    format!("{short_title} · {pw}×{ph} px · 单击选中 / 拖动自选")
                };
                let badge_style = TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 12.0,
                    weight: FontWeight::SemiBold,
                    color: Color::WHITE,
                    align: TextAlign::Center,
                    ..Default::default()
                };
                let measured = canvas.measure_text(&label, 680.0, &badge_style);
                let badge_w = (measured.width + 22.0).clamp(220.0, (size.width - 16.0).max(220.0));
                let badge_h = 26.0;
                let badge_x = win_rect.x.clamp(8.0, (size.width - badge_w - 8.0).max(8.0));
                let badge_y = if win_rect.y >= badge_h + 8.0 {
                    win_rect.y - badge_h - 6.0
                } else {
                    (win_rect.y + 8.0).min(size.height - badge_h - 8.0)
                };
                let badge = Rect::new(badge_x, badge_y, badge_w, badge_h);
                canvas.fill_rounded_rect(
                    badge,
                    CornerRadius::uniform(6.0),
                    Color::from_hex(0x0F172A).with_alpha(0.92),
                );
                canvas.stroke_rounded_rect(
                    badge,
                    CornerRadius::uniform(6.0),
                    glow_color.with_alpha(0.85),
                    1.2,
                );
                canvas.draw_text(&label, badge, &badge_style);
            } else {
                // Fallback dimmed hint when cursor is over empty desktop background
                canvas.fill_rect(Rect::new(0.0, 0.0, size.width, size.height), mask);
                let hint = Rect::new((size.width - 380.0) * 0.5, 42.0, 380.0, 38.0);
                canvas.fill_rounded_rect(
                    hint,
                    CornerRadius::uniform(10.0),
                    Color::from_hex(0x0F172A).with_alpha(0.88),
                );
                canvas.draw_text(
                    "移动鼠标自动探测窗口（单击选中）或拖动框选 · Esc / 右键取消",
                    hint,
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 13.0,
                        weight: FontWeight::Medium,
                        color: Color::WHITE,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            }
        }

        // Live cursor position + RGB/HEX + 9x9 pixel magnifier loupe while locating before drag.
        if self.selection.is_none() && !self.is_dragging_selection() {
            if let Some(cp) = self.cursor_pos {
                self.paint_cursor_loupe(canvas, cp, size, dpi_scale);
            }
        }

        // Frame-locked software crosshair during active selection drag/resize:
        // rendered in the exact same frame as the selection corner for 0px absolute alignment!
        if matches!(
            self.drag_mode,
            SelectionDragMode::New | SelectionDragMode::Resize { .. }
        ) {
            if let Some(cp) = self.cursor_pos {
                paint_software_crosshair(canvas, cp);
            }
        }
    }

    fn on_event(&mut self, event: &Event, size: Size, ctx: &mut EventCtx) -> EventResponse {
        let mut repaint = false;

        if let Event::Mouse(m) = event {
            if matches!(m.kind, MouseEventKind::Move) {
                self.cursor_pos = Some(m.position);
                if self.editing_text.as_ref().is_some_and(|e| e.dragging) {
                    let ldown = unsafe {
                        (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0
                    };
                    if !ldown {
                        if let Some(ref mut edit) = self.editing_text {
                            edit.dragging = false;
                            edit.touch_caret();
                        }
                        repaint = true;
                    }
                }
                if self.selection.is_none() && !self.selecting {
                    let s = self.last_dpi.max(0.5);
                    let phys = Point::new(
                        self.virtual_origin.x + m.position.x * s,
                        self.virtual_origin.y + m.position.y * s,
                    );
                    self.uia_scanner.update_cursor(phys);
                }
            } else if matches!(m.kind, MouseEventKind::Leave) {
                self.cursor_pos = None;
                let ldown =
                    unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 };
                if !ldown {
                    if let Some(ref mut edit) = self.editing_text {
                        if edit.dragging {
                            edit.dragging = false;
                            repaint = true;
                        }
                    }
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

        // Mouse wheel: cycles window sub-region before selection, OR adjusts font size in Text tool!
        if let Event::Wheel(w) = event {
            if self.selection.is_some() && self.tool == AnnotationTool::Text {
                let step = if self.text_style.font_size >= 28.0 { 4.0 } else { 2.0 };
                if w.delta_y > 0.0 {
                    self.text_style.font_size = (self.text_style.font_size + step).clamp(12.0, 72.0);
                } else if w.delta_y < 0.0 {
                    self.text_style.font_size = (self.text_style.font_size - step).clamp(12.0, 72.0);
                }
                return EventResponse::HANDLED;
            }
            if self.selection.is_none() && !self.selecting {
                if let Some(cp) = self.cursor_pos {
                    if let Some((_, _, chain, cur_idx)) =
                        self.detect_chain_at_logical(cp, self.last_dpi)
                    {
                        let max_idx = chain.levels_phys.len().saturating_sub(1);
                        if w.delta_y > 0.0 {
                            self.hover_depth_level = (cur_idx + 1).min(max_idx);
                        } else if w.delta_y < 0.0 {
                            self.hover_depth_level = cur_idx.saturating_sub(1);
                        }
                        return EventResponse::HANDLED;
                    }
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
                            // Esc cancels ONLY the active text input box (restoring original if re-editing)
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
                            if let Ok(Some(clip)) = aitiy_platform_win32::get_clipboard_text() {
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
                    self.finish_with(ScreenshotResult::Cancelled, ctx);
                    return EventResponse::HANDLED;
                }
                if k.vk_code == 0x09 && self.selection.is_none() {
                    // Tab cycles through nested sub-region -> parent panels -> full top-level window
                    if let Some(cp) = self.cursor_pos {
                        if let Some((_, _, chain, cur_idx)) =
                            self.detect_chain_at_logical(cp, self.last_dpi)
                        {
                            let count = chain.levels_phys.len().max(1);
                            self.hover_depth_level = (cur_idx + 1) % count;
                            return EventResponse::HANDLED;
                        }
                    }
                    return EventResponse::HANDLED;
                }
                if k.vk_code == 0x0D {
                    if let Some(sel) = self.selection {
                        if let Some(img) = self.crop_and_bake(sel) {
                            let _ = copy_bgra_to_clipboard(img.width, img.height, &img.bgra);
                            self.finish_with(ScreenshotResult::Copied(img), ctx);
                            return EventResponse::HANDLED;
                        }
                    }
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

        // Toolbar interaction when selection exists (never intercept while actively dragging/drawing!)
        if let Some(sel) = self.selection {
            if !self.is_dragging_selection()
                && !self.drawing_ann
                && !self.erasing
                && !self.editing_text.as_ref().is_some_and(|e| e.dragging)
                && sel.width >= 10.0
                && sel.height >= 10.0
            {
                let tb = self.toolbar_rects(sel, size);
                let sub_bar_opt = if self.tool == AnnotationTool::Text {
                    Some(self.text_subbar_rects(&tb, size))
                } else {
                    None
                };
                if let Event::Mouse(m) = event {
                    if matches!(m.kind, MouseEventKind::Move) {
                        let sub_tip = sub_bar_opt
                            .as_ref()
                            .and_then(|sb| text_subbar_tooltip(sb, m.position));
                        let next_tip = sub_tip.or_else(|| {
                            self.hovered_toolbar_item(&tb, m.position)
                                .map(|(_, txt)| txt)
                        });
                        if next_tip != self.hovered_tip {
                            self.hovered_tip = next_tip;
                            repaint = true;
                        }
                        if sub_bar_opt.as_ref().is_some_and(|sb| sb.bar.contains(m.position)) {
                            ctx.push_command(WindowCommand::SetCursor(CursorIcon::Pointer));
                            repaint = true;
                        } else if tb.color_dots.iter().any(|r| r.contains(m.position)) {
                            ctx.push_command(WindowCommand::SetCursor(CursorIcon::Pointer));
                        }
                    } else if matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) {
                        if let Some(ref sb) = sub_bar_opt {
                            if handle_text_subbar_click(
                                sb,
                                m.position,
                                &mut self.text_style,
                                &mut self.stroke_color,
                            ) {
                                if let Some(ref mut edit) = self.editing_text {
                                    edit.touch_caret();
                                }
                                return EventResponse::HANDLED;
                            }
                        }
                    }
                    if let Some(ref sb) = sub_bar_opt {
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
                let (c_rect, rp) = self.btn_rect.handle_event(event, tb.rect, ctx);
                repaint |= rp;
                if c_rect {
                    self.commit_active_text();
                    self.tool = toggle_tool(self.tool, AnnotationTool::Rect);
                    return EventResponse::HANDLED;
                }
                let (c_ell, rp) = self.btn_ellipse.handle_event(event, tb.ellipse, ctx);
                repaint |= rp;
                if c_ell {
                    self.commit_active_text();
                    self.tool = toggle_tool(self.tool, AnnotationTool::Ellipse);
                    return EventResponse::HANDLED;
                }
                let (c_arr, rp) = self.btn_arrow.handle_event(event, tb.arrow, ctx);
                repaint |= rp;
                if c_arr {
                    self.commit_active_text();
                    self.tool = toggle_tool(self.tool, AnnotationTool::Arrow);
                    return EventResponse::HANDLED;
                }
                let (c_pen, rp) = self.btn_pen.handle_event(event, tb.pen, ctx);
                repaint |= rp;
                if c_pen {
                    self.commit_active_text();
                    self.tool = toggle_tool(self.tool, AnnotationTool::Pen);
                    return EventResponse::HANDLED;
                }
                let (c_text, rp) = self.btn_text.handle_event(event, tb.text, ctx);
                repaint |= rp;
                if c_text {
                    self.commit_active_text();
                    self.tool = toggle_tool(self.tool, AnnotationTool::Text);
                    return EventResponse::HANDLED;
                }
                let (c_step, rp) = self.btn_step.handle_event(event, tb.step, ctx);
                repaint |= rp;
                if c_step {
                    self.commit_active_text();
                    self.tool = toggle_tool(self.tool, AnnotationTool::StepNumber);
                    return EventResponse::HANDLED;
                }
                let (c_mosaic, rp) = self.btn_mosaic.handle_event(event, tb.mosaic, ctx);
                repaint |= rp;
                if c_mosaic {
                    self.commit_active_text();
                    self.tool = toggle_tool(self.tool, AnnotationTool::Mosaic);
                    return EventResponse::HANDLED;
                }
                let (c_eraser, rp) = self.btn_eraser.handle_event(event, tb.eraser, ctx);
                repaint |= rp;
                if c_eraser {
                    self.commit_active_text();
                    self.tool = toggle_tool(self.tool, AnnotationTool::Eraser);
                    return EventResponse::HANDLED;
                }
                let (c_undo, rp) = self.btn_undo.handle_event(event, tb.undo, ctx);
                repaint |= rp;
                if c_undo {
                    self.commit_active_text();
                    self.annotations.undo();
                    return EventResponse::HANDLED;
                }
                let palette = [
                    Color::from_hex(0xEF4444),
                    Color::from_hex(0xFACC15),
                    Color::from_hex(0x22C55E),
                    Color::from_hex(0x38BDF8),
                ];
                if let Event::Mouse(m) = event {
                    if let MouseEventKind::Down(MouseButton::Left) = m.kind {
                        for (dot_rect, col) in tb.color_dots.iter().zip(palette.iter()) {
                            if dot_rect.contains(m.position) {
                                self.stroke_color = *col;
                                apply_smart_stroke_contrast(self.stroke_color, &mut self.text_style);
                                return EventResponse::HANDLED;
                            }
                        }
                    }
                }
                let (c_lv, rp) = self.btn_long_v.handle_event(event, tb.long_v, ctx);
                repaint |= rp;
                if c_lv {
                    if let Some((img, capture_rect)) = self.crop_and_bake_with_phys_rect(sel) {
                        self.finish_with(
                            ScreenshotResult::LongScreenshot {
                                capture_rect,
                                initial: img,
                                direction: ScrollDirection::Vertical,
                            },
                            ctx,
                        );
                        return EventResponse::HANDLED;
                    }
                }
                let (c_lh, rp) = self.btn_long_h.handle_event(event, tb.long_h, ctx);
                repaint |= rp;
                if c_lh {
                    if let Some((img, capture_rect)) = self.crop_and_bake_with_phys_rect(sel) {
                        self.finish_with(
                            ScreenshotResult::LongScreenshot {
                                capture_rect,
                                initial: img,
                                direction: ScrollDirection::Horizontal,
                            },
                            ctx,
                        );
                        return EventResponse::HANDLED;
                    }
                }
                let (c_ocr, rp) = self.btn_ocr.handle_event(event, tb.ocr, ctx);
                repaint |= rp;
                if c_ocr {
                    if let Some(img) = self.crop_and_bake(sel) {
                        self.finish_with(ScreenshotResult::RunOcr(img), ctx);
                        return EventResponse::HANDLED;
                    }
                }
                let (c_qr, rp) = self.btn_qr.handle_event(event, tb.qr, ctx);
                repaint |= rp;
                if c_qr {
                    if let Some(img) = self.crop_and_bake(sel) {
                        self.finish_with(ScreenshotResult::RunQr(img), ctx);
                        return EventResponse::HANDLED;
                    }
                }
                let (c_pin, rp) = self.btn_pin.handle_event(event, tb.pin, ctx);
                repaint |= rp;
                if c_pin {
                    if let Some(img) = self.crop_and_bake(sel) {
                        let sx = (self.virtual_origin.x + sel.x * self.last_dpi).round() as i32;
                        let sy = (self.virtual_origin.y + sel.y * self.last_dpi).round() as i32;
                        self.finish_with(
                            ScreenshotResult::Pinned {
                                image: img,
                                screen_x: sx,
                                screen_y: sy,
                            },
                            ctx,
                        );
                        return EventResponse::HANDLED;
                    }
                }
                let (c_copy, rp) = self.btn_copy.handle_event(event, tb.copy, ctx);
                repaint |= rp;
                if c_copy {
                    if let Some(img) = self.crop_and_bake(sel) {
                        let _ = copy_bgra_to_clipboard(img.width, img.height, &img.bgra);
                        self.finish_with(ScreenshotResult::Copied(img), ctx);
                        return EventResponse::HANDLED;
                    }
                }
                let (c_save, rp) = self.btn_save.handle_event(event, tb.save, ctx);
                repaint |= rp;
                if c_save {
                    if let Some(img) = self.crop_and_bake(sel) {
                        self.finish_with(ScreenshotResult::SavePng(img), ctx);
                        return EventResponse::HANDLED;
                    }
                }
                let (c_cancel, rp) = self.btn_cancel.handle_event(event, tb.cancel, ctx);
                repaint |= rp;
                if c_cancel {
                    self.finish_with(ScreenshotResult::Cancelled, ctx);
                    return EventResponse::HANDLED;
                }

                if let Event::Mouse(m) = event {
                    if tb.bar.contains(m.position)
                        && !matches!(m.kind, MouseEventKind::Up(MouseButton::Right))
                    {
                        return EventResponse {
                            handled: true,
                            needs_repaint: repaint,
                        };
                    }
                }
            }
        }

        // Mouse drag for region selection, moving/resizing selection, or annotation drawing
        if let Event::Mouse(m) = event {
            if matches!(m.kind, MouseEventKind::Move) {
                self.cursor_pos = Some(m.position);
                let cur = match self.drag_mode {
                    SelectionDragMode::New | SelectionDragMode::Resize { .. } => CursorIcon::None,
                    SelectionDragMode::Move { .. } => CursorIcon::Move,
                    SelectionDragMode::None => match self.tool {
                        AnnotationTool::Text => CursorIcon::Text,
                        AnnotationTool::None => {
                            if let Some(sel) = self.selection {
                                if let Some(h) = hit_test_resize_handle(sel, m.position) {
                                    cursor_for_resize_handle(h)
                                } else if sel.contains(m.position) {
                                    CursorIcon::Move
                                } else {
                                    CursorIcon::Crosshair
                                }
                            } else {
                                CursorIcon::Crosshair
                            }
                        }
                        _ => CursorIcon::Crosshair,
                    },
                };
                ctx.push_command(WindowCommand::SetCursor(cur));
                if self.selection.is_none()
                    || self.is_dragging_selection()
                    || matches!(
                        self.tool,
                        AnnotationTool::Eraser
                            | AnnotationTool::Mosaic
                            | AnnotationTool::StepNumber
                    )
                {
                    repaint = true;
                }
            }
            match m.kind {
                MouseEventKind::Up(MouseButton::Right) => {
                    if self.editing_text.is_some() {
                        self.cancel_active_text();
                        return EventResponse::HANDLED;
                    }
                    self.finish_with(ScreenshotResult::Cancelled, ctx);
                    return EventResponse::HANDLED;
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    // Double-click inside selection copies immediately (classic Snipaste/Aitiy UX)
                    if let Some(sel) = self.selection {
                        if self.tool == AnnotationTool::None && sel.contains(m.position) {
                            let now = Instant::now();
                            let is_dbl = self.last_click_time.is_some_and(|t| {
                                now.duration_since(t).as_millis() <= 360
                                    && (m.position.x - self.last_click_pos.x).abs() <= 6.0
                                    && (m.position.y - self.last_click_pos.y).abs() <= 6.0
                            });
                            self.last_click_time = Some(now);
                            self.last_click_pos = m.position;
                            if is_dbl {
                                if let Some(img) = self.crop_and_bake(sel) {
                                    let _ = copy_bgra_to_clipboard(img.width, img.height, &img.bgra);
                                    self.finish_with(ScreenshotResult::Copied(img), ctx);
                                    return EventResponse::HANDLED;
                                }
                            }
                        }
                    }
                    // Check active text box drag handle / frame BEFORE `sel.contains` so clicking
                    // a handle near the selection border NEVER resets the selection or clears annotations!
                    if let Some(sel) = self.selection {
                        if self.tool == AnnotationTool::Text {
                            if let Some(ref mut edit) = self.editing_text {
                                let (frame, drag_tab) = active_text_hit_rects_approx(
                                    edit,
                                    &self.text_style,
                                    Point::ZERO,
                                    1.0,
                                    sel.y,
                                );
                                if is_on_text_drag_zone(frame, drag_tab, m.position) {
                                    edit.dragging = true;
                                    edit.drag_offset = Point::new(
                                        m.position.x - edit.pos.x,
                                        m.position.y - edit.pos.y,
                                    );
                                    return EventResponse::HANDLED;
                                }
                                if frame.contains(m.position) {
                                    edit.touch_caret();
                                    return EventResponse::HANDLED;
                                }
                            }
                        }
                        if self.tool != AnnotationTool::None && sel.contains(m.position) {
                            match self.tool {
                                AnnotationTool::Text => {
                                    // Commit current text, then either re-open existing text under cursor or start a new box!
                                    self.commit_active_text();
                                    if let Some((pos, text, col, st)) =
                                        self.annotations.take_text_at(m.position)
                                    {
                                        self.stroke_color = col;
                                        self.text_style = st;
                                        self.editing_text =
                                            Some(ActiveTextEdit::from_existing(pos, text, col, st));
                                    } else {
                                        self.editing_text = Some(ActiveTextEdit::new(m.position));
                                    }
                                    return EventResponse::HANDLED;
                                }
                                AnnotationTool::StepNumber => {
                                    let next_n = self.annotations.next_step_number();
                                    self.annotations.push(Annotation::StepNumber {
                                        center: m.position,
                                        number: next_n,
                                        color: self.stroke_color,
                                        radius: 13.0,
                                    });
                                    return EventResponse::HANDLED;
                                }
                                AnnotationTool::Mosaic => {
                                    self.drawing_ann = true;
                                    self.mosaic_cells.clear();
                                    sample_mosaic_cells(
                                        &self.frozen,
                                        Point::ZERO,
                                        self.last_dpi,
                                        10.0,
                                        m.position,
                                        14.0,
                                        Some(sel),
                                        &mut self.mosaic_cells,
                                    );
                                    return EventResponse::HANDLED;
                                }
                                AnnotationTool::Eraser => {
                                    self.erasing = true;
                                    self.erase_before = Some(self.annotations.snapshot());
                                    self.erase_changed =
                                        self.annotations.erase_at(m.position, 16.0);
                                    return EventResponse::HANDLED;
                                }
                                _ => {
                                    self.drawing_ann = true;
                                    self.ann_start = m.position;
                                    self.ann_current = m.position;
                                    self.pen_points.clear();
                                    self.pen_points.push(m.position);
                                    return EventResponse::HANDLED;
                                }
                            }
                        }
                    }
                    if self.editing_text.is_some() {
                        self.commit_active_text();
                        return EventResponse::HANDLED;
                    }
                    // If no annotation tool is active and a selection already exists:
                    // 1) Grab any of the 8 handles to resize smoothly
                    // 2) Grab inside the selection to move ("push/drag") it smoothly 1:1 with the cursor
                    if self.tool == AnnotationTool::None {
                        if let Some(sel) = self.selection {
                            if let Some(handle) = hit_test_resize_handle(sel, m.position) {
                                self.drag_mode = SelectionDragMode::Resize { handle, orig: sel };
                                self.begin_mouse_capture();
                                ctx.push_command(WindowCommand::SetCursor(CursorIcon::None));
                                return EventResponse::HANDLED;
                            }
                            if sel.contains(m.position) {
                                self.drag_mode = SelectionDragMode::Move {
                                    start_pos: m.position,
                                    orig: sel,
                                };
                                self.begin_mouse_capture();
                                return EventResponse::HANDLED;
                            }
                        }
                    }
                    // Start a fresh selection: if clicking on an auto-detected window/sub-region
                    // without dragging >= 2px, MouseUp will snap immediately to that detected region!
                    let candidate = self
                        .detect_chain_at_logical(m.position, self.last_dpi)
                        .map(|(r, _, _, _)| r);
                    self.selecting = true;
                    self.drag_mode = SelectionDragMode::New;
                    self.sel_start = m.position;
                    self.click_candidate_window = candidate;
                    self.selection = None;
                    self.annotations.clear();
                    self.editing_text = None;
                    self.tool = AnnotationTool::None;
                    self.begin_mouse_capture();
                    ctx.push_command(WindowCommand::SetCursor(CursorIcon::None));
                    return EventResponse::HANDLED;
                }
                MouseEventKind::Move => {
                    if let Some(ref mut edit) = self.editing_text {
                        if edit.dragging {
                            edit.pos = Point::new(
                                m.position.x - edit.drag_offset.x,
                                m.position.y - edit.drag_offset.y,
                            );
                            return EventResponse::HANDLED;
                        }
                    }
                    match self.drag_mode {
                        SelectionDragMode::Move { start_pos, orig } => {
                            let dx = m.position.x - start_pos.x;
                            let dy = m.position.y - start_pos.y;
                            let max_x = (size.width - orig.width).max(0.0);
                            let max_y = (size.height - orig.height).max(0.0);
                            let nx = (orig.x + dx).clamp(0.0, max_x);
                            let ny = (orig.y + dy).clamp(0.0, max_y);
                            self.selection = Some(Rect::new(nx, ny, orig.width, orig.height));
                            return EventResponse::HANDLED;
                        }
                        SelectionDragMode::Resize { handle, orig } => {
                            let next = apply_resize_handle(orig, handle, m.position, size);
                            self.selection = Some(next);
                            return EventResponse::HANDLED;
                        }
                        SelectionDragMode::New => {
                            let moved = ((m.position.x - self.sel_start.x).powi(2)
                                + (m.position.y - self.sel_start.y).powi(2))
                            .sqrt();
                            if moved >= 2.0 {
                                self.click_candidate_window = None;
                                self.selection = Some(normalize_rect(self.sel_start, m.position));
                            }
                            return EventResponse::HANDLED;
                        }
                        SelectionDragMode::None => {}
                    }
                    if self.erasing {
                        if self.annotations.erase_at(m.position, 16.0) {
                            self.erase_changed = true;
                        }
                        return EventResponse::HANDLED;
                    }
                    if self.drawing_ann {
                        self.ann_current = m.position;
                        if self.tool == AnnotationTool::Pen {
                            self.pen_points.push(m.position);
                        } else if self.tool == AnnotationTool::Mosaic {
                            sample_mosaic_cells(
                                &self.frozen,
                                Point::ZERO,
                                self.last_dpi,
                                10.0,
                                m.position,
                                14.0,
                                self.selection,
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
                    if self.drag_mode != SelectionDragMode::None || self.selecting {
                        let prev_mode = self.drag_mode;
                        self.selecting = false;
                        self.drag_mode = SelectionDragMode::None;
                        self.end_mouse_capture();
                        ctx.push_command(WindowCommand::SetCursor(CursorIcon::Crosshair));
                        if prev_mode == SelectionDragMode::New {
                            if let Some(win_rect) = self.click_candidate_window.take() {
                                // Single click on auto-detected window locks it as the active selection!
                                self.selection = Some(win_rect);
                            } else if let Some(sel) = self.selection {
                                if sel.width < 8.0 || sel.height < 8.0 {
                                    self.selection = None;
                                }
                            }
                        }
                        return EventResponse::HANDLED;
                    }
                    if self.erasing {
                        self.erasing = false;
                        if let Some(before) = self.erase_before.take() {
                            if self.erase_changed {
                                self.annotations.commit_snapshot(before);
                            }
                        }
                        self.erase_changed = false;
                        return EventResponse::HANDLED;
                    }
                    if self.drawing_ann {
                        if let Some(ann) = self.current_preview_annotation() {
                            self.annotations.push(ann);
                        }
                        self.drawing_ann = false;
                        self.pen_points.clear();
                        self.mosaic_cells.clear();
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
        if timer_id != 91 {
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
        self.cleanup_and_cancel();
        false
    }

    fn on_dpi_changed(&mut self, _hwnd: HWND, _dpi_scale: f32, _suggested: RECT) -> Option<RECT> {
        // Lock the fullscreen screenshot overlay strictly 1:1 to the captured virtual screen's
        // physical bounds so mixed-DPI monitors never stretch the frozen bitmap or offset the cursor.
        let left = self.virtual_origin.x.round() as i32;
        let top = self.virtual_origin.y.round() as i32;
        Some(RECT {
            left,
            top,
            right: left + (self.frozen.width as i32).max(1),
            bottom: top + (self.frozen.height as i32).max(1),
        })
    }

    fn on_custom_message(&mut self, hwnd: HWND, msg: u32, _wparam: usize, _lparam: isize) -> bool {
        if msg == WM_CAPTURECHANGED {
            if self.drag_mode != SelectionDragMode::None || self.selecting {
                self.selecting = false;
                self.drag_mode = SelectionDragMode::None;
                return true;
            }
            return false;
        }
        if msg == WM_AITIY_UIA_UPDATED {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return true;
        }
        if msg == WM_AITIY_SCREENSHOT_ESC {
            if self.editing_text.is_some() {
                self.cancel_active_text();
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            } else {
                self.cleanup_and_cancel();
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            return true;
        }
        false
    }
}

impl Drop for ScreenshotOverlayDelegate {
    fn drop(&mut self) {
        self.cleanup_and_cancel();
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

/// Draws a crisp high-contrast crosshair centered directly on `pos` in the same GPU frame
/// as the selection box corner so the crosshair and corner handle are 100% locked (0 px lag).
fn paint_software_crosshair(canvas: &mut D2DCanvas<'_>, pos: Point) {
    let arm = 10.0f32;
    let gap = 3.0f32;
    let outline = Color::rgba(0.0, 0.0, 0.0, 0.85);
    let fg = Color::WHITE;
    let segs = [
        (Point::new(pos.x - arm, pos.y), Point::new(pos.x - gap, pos.y)),
        (Point::new(pos.x + gap, pos.y), Point::new(pos.x + arm, pos.y)),
        (Point::new(pos.x, pos.y - arm), Point::new(pos.x, pos.y - gap)),
        (Point::new(pos.x, pos.y + gap), Point::new(pos.x, pos.y + arm)),
    ];
    for (a, b) in segs {
        canvas.draw_line(a, b, outline, 3.0);
        canvas.draw_line(a, b, fg, 1.4);
    }
}

fn hit_test_resize_handle(sel: Rect, pos: Point) -> Option<ResizeHandle> {
    let r = 8.0f32;
    let mx = sel.x + sel.width * 0.5;
    let my = sel.y + sel.height * 0.5;
    let handles = [
        (ResizeHandle::Nw, sel.x, sel.y),
        (ResizeHandle::Ne, sel.right(), sel.y),
        (ResizeHandle::Se, sel.right(), sel.bottom()),
        (ResizeHandle::Sw, sel.x, sel.bottom()),
        (ResizeHandle::N, mx, sel.y),
        (ResizeHandle::E, sel.right(), my),
        (ResizeHandle::S, mx, sel.bottom()),
        (ResizeHandle::W, sel.x, my),
    ];
    for (kind, hx, hy) in handles {
        if (pos.x - hx).abs() <= r && (pos.y - hy).abs() <= r {
            return Some(kind);
        }
    }
    None
}

fn cursor_for_resize_handle(handle: ResizeHandle) -> CursorIcon {
    match handle {
        ResizeHandle::N | ResizeHandle::S => CursorIcon::ResizeNs,
        ResizeHandle::E | ResizeHandle::W => CursorIcon::ResizeEw,
        ResizeHandle::Nw | ResizeHandle::Ne | ResizeHandle::Se | ResizeHandle::Sw => {
            CursorIcon::Move
        }
    }
}

fn apply_resize_handle(orig: Rect, handle: ResizeHandle, pos: Point, viewport: Size) -> Rect {
    let px = pos.x.clamp(0.0, viewport.width);
    let py = pos.y.clamp(0.0, viewport.height);
    let mut left = orig.x;
    let mut top = orig.y;
    let mut right = orig.right();
    let mut bottom = orig.bottom();
    match handle {
        ResizeHandle::Nw => {
            left = px;
            top = py;
        }
        ResizeHandle::N => {
            top = py;
        }
        ResizeHandle::Ne => {
            right = px;
            top = py;
        }
        ResizeHandle::E => {
            right = px;
        }
        ResizeHandle::Se => {
            right = px;
            bottom = py;
        }
        ResizeHandle::S => {
            bottom = py;
        }
        ResizeHandle::Sw => {
            left = px;
            bottom = py;
        }
        ResizeHandle::W => {
            left = px;
        }
    }
    let x0 = left.min(right);
    let y0 = top.min(bottom);
    let w = (right - left).abs().max(8.0).min(viewport.width - x0);
    let h = (bottom - top).abs().max(8.0).min(viewport.height - y0);
    Rect::new(x0, y0, w, h)
}
