use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aitiy_config::format_vk_short_name;
use aitiy_platform_win32::{
    copy_bgra_to_clipboard, focus_scroll_target_root, post_scroll_step, resolve_scroll_targets,
    HookSharedFlags, ReusableScreenCapture, ScrollTargetChain, WM_AITIY_LONG_CANCEL,
    WM_AITIY_LONG_KEY_REBOUND, WM_AITIY_LONG_TOGGLE,
};
use aitiy_screenshot::{
    quick_frame_hash, HistoryEntry, HistoryKind, HistoryStore, LongStitcher, ScreenshotImage,
    ScrollDirection, StitchOutcome,
};
use tracing::info;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, PostMessageW, SetTimer, WM_APP, WM_CLOSE};
use zui_backend_win32::{D2DCanvas, Win32Window, WindowDelegate};
use zui_core::{
    Color, CornerRadius, Event, EventCtx, EventResponse, MouseButton, MouseEventKind, Rect, Size,
    WindowCommand,
};
use zui_render::{CanvasBackend, FontWeight, TextStyle, WindowConfig};
use zui_widgets::{Button, IconKind};

const TIMER_LONG_TICK: usize = 4;
const WM_AITIY_LONG_REFRESH: u32 = WM_APP + 210;

const FINISH_NONE: u8 = 0;
const FINISH_CANCEL: u8 = 1;
const FINISH_COPY: u8 = 2;
const FINISH_SAVE: u8 = 3;
const FINISH_PIN: u8 = 4;
const FINISH_PREVIEW: u8 = 5;

pub enum LongFinishNotice {
    Cancelled,
    Toast {
        text: String,
        recorded: Option<(HistoryEntry, ScreenshotImage)>,
    },
    Pin {
        image: ScreenshotImage,
        screen_x: i32,
        screen_y: i32,
    },
    Preview {
        image: ScreenshotImage,
        direction: ScrollDirection,
        screen_x: i32,
        screen_y: i32,
    },
}

struct PreviewSnapshot {
    direction: ScrollDirection,
    full_width: u32,
    full_height: u32,
    frame_count: usize,
    status_hint: String,
    thumb: ScreenshotImage,
    showing_tail_only: bool,
    visible_ratio: f32,
}

/// Builds a high-DPI sharp preview matched to the preview box aspect ratio (~1.05:1):
/// - Always keeps the latest stitched edge (bottom for vertical, right for horizontal) anchored
///   in full clarity so it stays 1:1 visually synchronized with what the user is scrolling!
fn make_live_preview(
    src: &ScreenshotImage,
    direction: ScrollDirection,
    max_w: u32,
    max_h: u32,
) -> (ScreenshotImage, bool, f32) {
    let sw = src.width.max(1);
    let sh = src.height.max(1);

    let (crop_x, crop_y, crop_w, crop_h, tail_only, visible_ratio) = match direction {
        ScrollDirection::Vertical => {
            // Show up to 1.15x the capture width vertically so the preview fills the panel width
            // cleanly without shrinking into a narrow unreadable sliver.
            let max_src_h = ((sw as f32) * 1.15).round().max(sh.min(480) as f32) as u32;
            if sh > max_src_h {
                let ratio = (max_src_h as f32 / sh as f32).clamp(0.05, 1.0);
                (0, sh - max_src_h, sw, max_src_h, true, ratio)
            } else {
                (0, 0, sw, sh, false, 1.0)
            }
        }
        ScrollDirection::Horizontal => {
            let max_src_w = ((sh as f32) * 1.15).round().max(sw.min(480) as f32) as u32;
            if sw > max_src_w {
                let ratio = (max_src_w as f32 / sw as f32).clamp(0.05, 1.0);
                (sw - max_src_w, 0, max_src_w, sh, true, ratio)
            } else {
                (0, 0, sw, sh, false, 1.0)
            }
        }
    };

    let scale = (max_w as f32 / crop_w as f32)
        .min(max_h as f32 / crop_h as f32)
        .min(1.0);
    let tw = (crop_w as f32 * scale).round().max(1.0) as u32;
    let th = (crop_h as f32 * scale).round().max(1.0) as u32;

    let mut out = vec![0u8; (tw as usize) * (th as usize) * 4];
    let src_stride = sw as usize;
    for y in 0..(th as usize) {
        let sy = crop_y as usize
            + ((y as f32 / scale).floor() as usize).min((crop_h - 1) as usize);
        for x in 0..(tw as usize) {
            let sx = crop_x as usize
                + ((x as f32 / scale).floor() as usize).min((crop_w - 1) as usize);
            let si = (sy * src_stride + sx) * 4;
            let di = (y * (tw as usize) + x) * 4;
            out[di..di + 4].copy_from_slice(&src.bgra[si..si + 4]);
        }
    }
    (ScreenshotImage::new(tw, th, out), tail_only, visible_ratio)
}

fn push_panel_refresh(panel_hwnd: &AtomicIsize) {
    let raw = panel_hwnd.load(Ordering::Acquire);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(raw as *mut std::ffi::c_void)),
                WM_AITIY_LONG_REFRESH,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Click-through, capture-excluded (`WDA_EXCLUDEFROMCAPTURE`) border frame highlighting the
/// exact live long-screenshot capture region & physical coordinates on screen.
struct LongBorderDelegate {
    direction: ScrollDirection,
    capture_rect: Rect,
    pad_phys: f32,
    top_extra_phys: f32,
}

impl WindowDelegate for LongBorderDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, dpi_scale: f32) {
        canvas.clear(Color::TRANSPARENT);
        let scale = dpi_scale.max(1.0);
        let pad = (self.pad_phys / scale).max(2.0);
        let top_extra = self.top_extra_phys / scale;
        let box_rect = Rect::new(
            pad - 1.5,
            top_extra + pad - 1.5,
            (size.width - (pad - 1.5) * 2.0).max(4.0),
            (size.height - top_extra - (pad - 1.5) * 2.0).max(4.0),
        );
        let accent = match self.direction {
            ScrollDirection::Vertical => Color::from_hex(0x38BDF8),
            ScrollDirection::Horizontal => Color::from_hex(0x34D399),
        };
        canvas.stroke_rect(box_rect, accent.with_alpha(0.95), 2.2);

        // Crisp L-shaped corner brackets so the capture area stands out on any background
        let arm = 14.0f32.min(box_rect.width * 0.25).min(box_rect.height * 0.25);
        let (l, t, r, b) = (box_rect.x, box_rect.y, box_rect.right(), box_rect.bottom());
        for (p1, p2) in [
            (zui_core::Point::new(l, t), zui_core::Point::new(l + arm, t)),
            (zui_core::Point::new(l, t), zui_core::Point::new(l, t + arm)),
            (zui_core::Point::new(r, t), zui_core::Point::new(r - arm, t)),
            (zui_core::Point::new(r, t), zui_core::Point::new(r, t + arm)),
            (zui_core::Point::new(l, b), zui_core::Point::new(l + arm, b)),
            (zui_core::Point::new(l, b), zui_core::Point::new(l, b - arm)),
            (zui_core::Point::new(r, b), zui_core::Point::new(r - arm, b)),
            (zui_core::Point::new(r, b), zui_core::Point::new(r, b - arm)),
        ] {
            canvas.draw_line(p1, p2, Color::WHITE.with_alpha(0.95), 3.0);
        }

        // Floating capture position & size tag (excluded from BitBlt via WDA_EXCLUDEFROMCAPTURE)
        let dir_sym = match self.direction {
            ScrollDirection::Vertical => "↓",
            ScrollDirection::Horizontal => "→",
        };
        let label = format!(
            "{dir_sym} 截图位置 ({}, {}) · {} × {} px",
            self.capture_rect.x.round() as i32,
            self.capture_rect.y.round() as i32,
            self.capture_rect.width.round() as u32,
            self.capture_rect.height.round() as u32
        );
        let pill_w = 236.0f32.min((size.width - 4.0).max(120.0));
        let pill_h = 22.0;
        let pill_y = if top_extra >= pill_h {
            (top_extra - pill_h).max(0.0)
        } else {
            box_rect.y + 4.0
        };
        let pill = Rect::new(box_rect.x.max(2.0), pill_y, pill_w, pill_h);
        canvas.fill_rounded_rect(
            pill,
            CornerRadius::uniform(5.0),
            Color::from_hex(0x0F172A).with_alpha(0.90),
        );
        canvas.stroke_rounded_rect(pill, CornerRadius::uniform(5.0), accent.with_alpha(0.85), 1.0);
        canvas.draw_text(
            &label,
            pill,
            &TextStyle {
                font_family: "Consolas".into(),
                font_size: 11.0,
                weight: FontWeight::SemiBold,
                color: Color::WHITE,
                align: zui_render::TextAlign::Center,
                ..Default::default()
            },
        );
    }

    fn on_event(&mut self, _event: &Event, _size: Size, _ctx: &mut EventCtx) -> EventResponse {
        EventResponse::IGNORED
    }
}

/// Zero-deadlock Long Screenshot panel (`AitiyRS.LongScreenshot`) + capture-excluded border frame:
/// - NEVER calls `NtUserSendInput` (`SendInput`) or `thread::join()` on the UI thread!
/// - Uses `WDA_EXCLUDEFROMCAPTURE` so neither the border frame nor the panel ever contaminates
///   the captured pixels!
/// - Captures at ~22 FPS (45ms) with zero per-frame allocation and pushes immediate
///   `WM_AITIY_LONG_REFRESH` repaints (< 16ms visual sync with mouse scrolling!).
/// - Auto-scroll yields automatically whenever the user grabs the scrollbar with the left button.
pub struct LongScreenshotDelegate {
    capture_rect: Rect,
    scroll_targets: ScrollTargetChain,
    wheel_delta: i16,
    direction: ScrollDirection,
    preview: Arc<Mutex<PreviewSnapshot>>,
    auto_scroll: Arc<AtomicBool>,
    scroll_stage: Arc<AtomicU8>,
    stage_locked: Arc<AtomicBool>,
    finish_mode: Arc<AtomicU8>,
    panel_hwnd: Arc<AtomicIsize>,
    hook_flags: Arc<HookSharedFlags>,
    /// 0 = 慢 (380ms), 1 = 中 (280ms, default), 2 = 快 (180ms)
    speed_level: u8,
    border_win: Option<Win32Window>,
    btn_toggle_scroll: Button,
    btn_speed: Button,
    btn_rebind_key: Button,
    btn_preview: Button,
    btn_pin: Button,
    btn_copy: Button,
    btn_save: Button,
    btn_cancel: Button,
    on_window_closed: Rc<RefCell<Option<Box<dyn FnOnce()>>>>,
}

impl LongScreenshotDelegate {
    pub fn spawn<F>(
        capture_rect: Rect,
        initial: ScreenshotImage,
        direction: ScrollDirection,
        work_area: Rect,
        hook_flags: Arc<HookSharedFlags>,
        on_bg_finish: F,
        on_window_closed: Box<dyn FnOnce()>,
    ) -> Result<Rc<Win32Window>, zui_render::SurfaceError>
    where
        F: FnOnce(LongFinishNotice) + Send + 'static,
    {
        let center_x = (capture_rect.x + capture_rect.width * 0.5).round() as i32;
        let center_y = (capture_rect.y + capture_rect.height * 0.5).round() as i32;
        // Resolve the real scrollable external target chain BEFORE creating our border/panel windows,
        // and restore foreground focus to it (Screenshot overlay had previously taken focus).
        let scroll_targets = resolve_scroll_targets(center_x, center_y);
        focus_scroll_target_root(&scroll_targets);

        // Gentle adaptive scroll step so vertical scrolling stays smooth & easy to follow
        let span = match direction {
            ScrollDirection::Vertical => capture_rect.height,
            ScrollDirection::Horizontal => capture_rect.width,
        };
        let wheel_delta: i16 = if span < 320.0 {
            60
        } else if span > 820.0 {
            120
        } else {
            90
        };

        // 1. Spawn the click-through capture-region border overlay (excluded from BitBlt capture!)
        let pad_phys = 4.0f32;
        let top_extra_phys = if capture_rect.y - work_area.y >= 34.0 {
            30.0f32
        } else {
            0.0f32
        };
        let border_win = Win32Window::create(
            WindowConfig {
                title: "Aitiy LongBorder".into(),
                class_name: "AitiyRS.LongBorder".into(),
                x: Some((capture_rect.x - pad_phys).round() as i32),
                y: Some((capture_rect.y - pad_phys - top_extra_phys).round() as i32),
                width: (capture_rect.width + pad_phys * 2.0).round().max(16.0) as u32,
                height: (capture_rect.height + pad_phys * 2.0 + top_extra_phys)
                    .round()
                    .max(16.0) as u32,
                borderless: true,
                transparent: true,
                topmost: true,
                click_through: true,
                no_activate: true,
                tool_window: true,
                initially_visible: true,
                physical_bounds: true,
            },
            Box::new(LongBorderDelegate {
                direction,
                capture_rect,
                pad_phys,
                top_extra_phys,
            }),
            false,
        )
        .ok();
        if let Some(ref bw) = border_win {
            bw.set_exclude_from_capture(true);
            bw.invalidate();
        }

        // 2. Position the floating preview/control panel next to the capture box in physical coords
        let panel_w = 308u32;
        let panel_h = 526u32;
        let sys_dpi = unsafe { GetDpiForSystem() };
        let dpi_scale = if sys_dpi == 0 {
            1.0
        } else {
            (sys_dpi as f32 / 96.0).clamp(1.0, 3.0)
        };
        let est_phys_w = (panel_w as f32) * dpi_scale;
        let est_phys_h = (panel_h as f32) * dpi_scale;
        let px = if capture_rect.right() + 18.0 + est_phys_w <= work_area.right() {
            (capture_rect.right() + 18.0) as i32
        } else if capture_rect.x - 18.0 - est_phys_w >= work_area.x {
            (capture_rect.x - 18.0 - est_phys_w) as i32
        } else {
            (work_area.right() - est_phys_w - 14.0).max(work_area.x + 8.0) as i32
        };
        let py = capture_rect
            .y
            .clamp(
                work_area.y + 8.0,
                (work_area.bottom() - est_phys_h - 8.0).max(work_area.y + 8.0),
            ) as i32;

        let key_name = format_vk_short_name(hook_flags.long_scroll_toggle_vk.load(Ordering::Acquire));
        let dir_hint = match direction {
            ScrollDirection::Vertical => {
                format!("按 {key_name} 随时暂停/继续 · 也支持手动滚轮")
            }
            ScrollDirection::Horizontal => {
                format!("按 {key_name} 随时暂停/继续 · 也支持拖横向滚动条")
            }
        };

        let init_hash = quick_frame_hash(&initial.bgra);
        let (init_thumb, init_tail, init_ratio) = make_live_preview(&initial, direction, 380, 380);
        let preview = Arc::new(Mutex::new(PreviewSnapshot {
            direction,
            full_width: initial.width,
            full_height: initial.height,
            frame_count: 1,
            status_hint: dir_hint,
            thumb: init_thumb,
            showing_tail_only: init_tail,
            visible_ratio: init_ratio,
        }));
        let auto_scroll = Arc::new(AtomicBool::new(true));
        let scroll_stage = Arc::new(AtomicU8::new(0));
        let stage_locked = Arc::new(AtomicBool::new(false));
        let finish_mode = Arc::new(AtomicU8::new(FINISH_NONE));
        let panel_hwnd = Arc::new(AtomicIsize::new(0));

        let bg_preview = Arc::clone(&preview);
        let bg_auto = Arc::clone(&auto_scroll);
        let bg_stage = Arc::clone(&scroll_stage);
        let bg_locked = Arc::clone(&stage_locked);
        let bg_finish = Arc::clone(&finish_mode);
        let bg_hwnd = Arc::clone(&panel_hwnd);

        // Background worker: zero-alloc ~22 FPS polling + immediate push repaint!
        thread::spawn(move || {
            let mut stitcher = LongStitcher::new(initial, direction);
            let mut screen_cap = ReusableScreenCapture::new();
            let mut capture_frame = ScreenshotImage::new(0, 0, Vec::new());
            let mut last_hash = init_hash;
            let mut no_change_streak = 0u32;
            let mut no_overlap_streak = 0u32;
            let mut last_activity = Instant::now();

            let sleep_check = |ms: u64, flag: &AtomicU8| {
                let mut waited = 0u64;
                while waited < ms && flag.load(Ordering::Relaxed) == FINISH_NONE {
                    thread::sleep(Duration::from_millis(15));
                    waited += 15;
                }
            };

            sleep_check(90, &bg_finish);
            while bg_finish.load(Ordering::Relaxed) == FINISH_NONE {
                // Idle timeout guard (90s without any new stitched frame -> low-power 300ms poll)
                if last_activity.elapsed() > Duration::from_secs(90) {
                    bg_auto.store(false, Ordering::Relaxed);
                    sleep_check(300, &bg_finish);
                    continue;
                }

                if let Ok((w, h)) =
                    screen_cap.capture_rect_bgra(capture_rect, &mut capture_frame.bgra)
                {
                    capture_frame.width = w;
                    capture_frame.height = h;
                    let h_val = quick_frame_hash(&capture_frame.bgra);
                    if h_val == last_hash {
                        if bg_auto.load(Ordering::Relaxed) {
                            no_change_streak += 1;
                            if !bg_locked.load(Ordering::Relaxed) {
                                // Probe fallback scroll targets automatically if stage 0 didn't move
                                if no_change_streak == 12 {
                                    bg_stage.store(1, Ordering::Relaxed);
                                } else if no_change_streak == 24 {
                                    bg_stage.store(2, Ordering::Relaxed);
                                }
                            }
                            if no_change_streak >= 42 {
                                bg_auto.store(false, Ordering::Relaxed);
                                if let Ok(mut p) = bg_preview.lock() {
                                    p.status_hint = if stitcher.frame_count() == 1 {
                                        "请手动滚动滚轮或拖动滚动条（正在实时同步拼接）".into()
                                    } else {
                                        "已到滚动尽头 · 可手动补滚或点复制/保存/贴图".into()
                                    };
                                }
                                push_panel_refresh(&bg_hwnd);
                            }
                        }
                    } else {
                        last_hash = h_val;
                        match stitcher.append_owned(&mut capture_frame) {
                            StitchOutcome::Appended(delta) => {
                                no_change_streak = 0;
                                no_overlap_streak = 0;
                                last_activity = Instant::now();
                                bg_locked.store(true, Ordering::Relaxed);
                                let (thumb, tail_only, vis_ratio) =
                                    make_live_preview(stitcher.image(), direction, 380, 380);
                                if let Ok(mut p) = bg_preview.lock() {
                                    p.full_width = stitcher.image().width;
                                    p.full_height = stitcher.image().height;
                                    p.frame_count = stitcher.frame_count();
                                    p.thumb = thumb;
                                    p.showing_tail_only = tail_only;
                                    p.visible_ratio = vis_ratio;
                                    p.status_hint = if bg_auto.load(Ordering::Relaxed) {
                                        format!("自动同步拼接 (+{delta}px) · 可随时手动滚")
                                    } else {
                                        format!("实时同步拼接 (+{delta}px) · 继续滚动或保存")
                                    };
                                }
                                push_panel_refresh(&bg_hwnd);
                            }
                            StitchOutcome::NoChange => {
                                if bg_auto.load(Ordering::Relaxed) {
                                    no_change_streak += 1;
                                    if !bg_locked.load(Ordering::Relaxed) {
                                        if no_change_streak == 12 {
                                            bg_stage.store(1, Ordering::Relaxed);
                                        } else if no_change_streak == 24 {
                                            bg_stage.store(2, Ordering::Relaxed);
                                        }
                                    }
                                    if no_change_streak >= 42 {
                                        bg_auto.store(false, Ordering::Relaxed);
                                        if let Ok(mut p) = bg_preview.lock() {
                                            p.status_hint =
                                                "已到滚动尽头 · 可手动补滚或点复制/保存/贴图"
                                                    .into();
                                        }
                                        push_panel_refresh(&bg_hwnd);
                                    }
                                }
                            }
                            StitchOutcome::LimitReached => {
                                bg_auto.store(false, Ordering::Relaxed);
                                if let Ok(mut p) = bg_preview.lock() {
                                    p.status_hint = "已达 48MB / 24000px 上限，请复制或保存".into();
                                }
                                push_panel_refresh(&bg_hwnd);
                            }
                            StitchOutcome::NoOverlap => {
                                no_overlap_streak += 1;
                                if no_overlap_streak >= 3 {
                                    if let Ok(mut p) = bg_preview.lock() {
                                        p.status_hint =
                                            "滚动过快超出重叠区 · 请略微回滚一点即可接续".into();
                                    }
                                    push_panel_refresh(&bg_hwnd);
                                }
                            }
                        }
                    }
                }

                // 45ms (~22 FPS) responsive polling while active so fast mouse-wheel & scrollbar
                // drags stay tightly synchronized with zero dropped overlap!
                let interval = if bg_auto.load(Ordering::Relaxed)
                    || last_activity.elapsed() < Duration::from_secs(15)
                {
                    45
                } else {
                    120
                };
                sleep_check(interval, &bg_finish);
            }

            let mode = bg_finish.load(Ordering::Acquire);
            let hist_dir = HistoryStore::default_dir();
            let notice = match mode {
                FINISH_COPY => {
                    let img = stitcher.into_image();
                    let (w, h) = (img.width, img.height);
                    let _ = copy_bgra_to_clipboard(w, h, &img.bgra);
                    let recorded = HistoryStore::write_entry_to_disk(
                        &hist_dir,
                        HistoryKind::LongScreenshot,
                        &img,
                        Some((capture_rect.x as i32, capture_rect.y as i32)),
                    )
                    .ok();
                    LongFinishNotice::Toast {
                        text: format!("长截图已复制 ({w}×{h})"),
                        recorded,
                    }
                }
                FINISH_SAVE => {
                    let img = stitcher.into_image();
                    let path = default_long_save_path();
                    let recorded = HistoryStore::write_entry_to_disk(
                        &hist_dir,
                        HistoryKind::LongScreenshot,
                        &img,
                        Some((capture_rect.x as i32, capture_rect.y as i32)),
                    )
                    .ok();
                    let text = match img.save_png(&path) {
                        Ok(()) => format!(
                            "长截图已保存: {}",
                            path.file_name().unwrap_or_default().to_string_lossy()
                        ),
                        Err(e) => format!("长截图保存失败: {e}"),
                    };
                    LongFinishNotice::Toast { text, recorded }
                }
                FINISH_PIN => LongFinishNotice::Pin {
                    image: stitcher.into_image(),
                    screen_x: capture_rect.x as i32,
                    screen_y: capture_rect.y as i32,
                },
                FINISH_PREVIEW => LongFinishNotice::Preview {
                    image: stitcher.into_image(),
                    direction,
                    screen_x: capture_rect.x as i32,
                    screen_y: capture_rect.y as i32,
                },
                _ => LongFinishNotice::Cancelled,
            };
            on_bg_finish(notice);
        });

        let delegate = Self {
            capture_rect,
            scroll_targets,
            wheel_delta,
            direction,
            preview,
            auto_scroll,
            scroll_stage,
            stage_locked,
            finish_mode,
            panel_hwnd: Arc::clone(&panel_hwnd),
            hook_flags: Arc::clone(&hook_flags),
            speed_level: 1,
            border_win,
            btn_toggle_scroll: Button::new(
                "暂停自动滚",
                Color::from_hex(0xD97706),
                Color::from_hex(0xF59E0B),
                Color::WHITE,
            )
            .with_icon(IconKind::Pause),
            btn_speed: Button::new(
                "中速",
                Color::from_hex(0x334155),
                Color::from_hex(0x475569),
                Color::WHITE,
            )
            .with_icon(IconKind::Speed),
            btn_rebind_key: Button::new(
                "热键: Space",
                Color::from_hex(0x334155),
                Color::from_hex(0x0284C7),
                Color::WHITE,
            )
            .with_icon(IconKind::Code),
            btn_preview: Button::new(
                "完成并预览标注",
                Color::from_hex(0x4F46E5),
                Color::from_hex(0x6366F1),
                Color::WHITE,
            )
            .with_icon(IconKind::Eye),
            btn_pin: Button::new(
                "贴图",
                Color::from_hex(0x0E7490),
                Color::from_hex(0x06B6D4),
                Color::WHITE,
            )
            .with_icon(IconKind::Pin),
            btn_copy: Button::new(
                "复制",
                Color::from_hex(0x2563EB),
                Color::from_hex(0x3B82F6),
                Color::WHITE,
            )
            .with_icon(IconKind::Copy),
            btn_save: Button::new(
                "保存",
                Color::from_hex(0x059669),
                Color::from_hex(0x10B981),
                Color::WHITE,
            )
            .with_icon(IconKind::Save),
            btn_cancel: Button::new(
                "",
                Color::TRANSPARENT,
                Color::from_hex(0xEF4444),
                Color::WHITE,
            )
            .with_icon(IconKind::Close),
            on_window_closed: Rc::new(RefCell::new(Some(on_window_closed))),
        };

        let win = Win32Window::create(
            WindowConfig {
                title: "Aitiy LongScreenshot".into(),
                class_name: "AitiyRS.LongScreenshot".into(),
                x: Some(px),
                y: Some(py),
                width: panel_w,
                height: panel_h,
                borderless: true,
                transparent: true,
                topmost: true,
                click_through: false,
                no_activate: true,
                tool_window: true,
                initially_visible: true,
                physical_bounds: false,
            },
            Box::new(delegate),
            false,
        )?;
        panel_hwnd.store(win.hwnd().0 as isize, Ordering::Release);
        hook_flags
            .long_scroll_hwnd
            .store(win.hwnd().0 as isize, Ordering::Release);
        hook_flags
            .long_scroll_key_held
            .store(false, Ordering::Release);
        hook_flags
            .rebinding_scroll_key
            .store(false, Ordering::Release);
        hook_flags.long_scroll_active.store(true, Ordering::Release);
        win.set_exclude_from_capture(true);
        win.set_timer(TIMER_LONG_TICK, 280);
        info!(
            ?direction,
            w = capture_rect.width,
            h = capture_rect.height,
            "Started 22-FPS synced AitiyRS.LongScreenshot"
        );
        Ok(Rc::new(win))
    }

    fn rects(&self, size: Size) -> LongRects {
        let btn_cancel = Rect::new(size.width - 38.0, 8.0, 28.0, 26.0);
        let preview = Rect::new(12.0, 74.0, size.width - 24.0, size.height - 246.0);
        let btn_toggle = Rect::new(12.0, size.height - 162.0, size.width - 24.0, 30.0);
        let half_w = (size.width - 30.0) * 0.5;
        let btn_speed = Rect::new(12.0, size.height - 124.0, half_w, 30.0);
        let btn_rebind_key = Rect::new(12.0 + half_w + 6.0, size.height - 124.0, half_w, 30.0);
        let btn_preview = Rect::new(12.0, size.height - 86.0, size.width - 24.0, 32.0);
        let bw = (size.width - 36.0) / 3.0;
        let by = size.height - 46.0;
        let btn_pin = Rect::new(12.0, by, bw, 32.0);
        let btn_copy = Rect::new(12.0 + bw + 6.0, by, bw, 32.0);
        let btn_save = Rect::new(12.0 + (bw + 6.0) * 2.0, by, bw, 32.0);
        LongRects {
            btn_cancel,
            preview,
            btn_toggle,
            btn_speed,
            btn_rebind_key,
            btn_preview,
            btn_pin,
            btn_copy,
            btn_save,
        }
    }

    fn current_key_name(&self) -> String {
        format_vk_short_name(self.hook_flags.long_scroll_toggle_vk.load(Ordering::Acquire))
    }

    fn toggle_auto_scroll(&mut self) {
        let next_auto = !self.auto_scroll.load(Ordering::Relaxed);
        if next_auto {
            let cx = (self.capture_rect.x + self.capture_rect.width * 0.5).round() as i32;
            let cy = (self.capture_rect.y + self.capture_rect.height * 0.5).round() as i32;
            self.scroll_targets = resolve_scroll_targets(cx, cy);
            focus_scroll_target_root(&self.scroll_targets);
            self.scroll_stage.store(0, Ordering::Relaxed);
            self.stage_locked.store(false, Ordering::Relaxed);
        }
        self.auto_scroll.store(next_auto, Ordering::Relaxed);
        let key_name = self.current_key_name();
        if let Ok(mut p) = self.preview.try_lock() {
            p.status_hint = if next_auto {
                format!("自动滚动拼接中 · 按 {key_name} 暂停")
            } else {
                format!("已暂停 · 按 {key_name} 继续，或手动滚动")
            };
        }
    }

    fn clear_hook_scroll_state(&self) {
        self.hook_flags
            .long_scroll_active
            .store(false, Ordering::Release);
        self.hook_flags
            .long_scroll_hwnd
            .store(0, Ordering::Release);
        self.hook_flags
            .rebinding_scroll_key
            .store(false, Ordering::Release);
        self.hook_flags
            .long_scroll_key_held
            .store(false, Ordering::Release);
    }

    fn speed_params(&self) -> (u32, i16, &'static str) {
        match self.speed_level {
            0 => (380, (self.wheel_delta * 2 / 3).max(40), "慢速"),
            2 => (180, (self.wheel_delta * 4 / 3).min(120), "快速"),
            _ => (280, self.wheel_delta, "中速"),
        }
    }

    /// Signals background worker to finish with `mode` and closes both border + panel IMMEDIATELY!
    fn request_finish(&mut self, mode: u8, ctx: &mut EventCtx) {
        self.panel_hwnd.store(0, Ordering::Release);
        self.clear_hook_scroll_state();
        self.auto_scroll.store(false, Ordering::Relaxed);
        let _ = self.finish_mode.compare_exchange(
            FINISH_NONE,
            mode,
            Ordering::Release,
            Ordering::Relaxed,
        );
        if let Some(ref bw) = self.border_win {
            bw.hide();
        }
        if let Some(cb) = self.on_window_closed.borrow_mut().take() {
            cb();
        }
        ctx.push_command(WindowCommand::Close);
    }
}

struct LongRects {
    btn_cancel: Rect,
    preview: Rect,
    btn_toggle: Rect,
    btn_speed: Rect,
    btn_rebind_key: Rect,
    btn_preview: Rect,
    btn_pin: Rect,
    btn_copy: Rect,
    btn_save: Rect,
}

impl WindowDelegate for LongScreenshotDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, _dpi_scale: f32) {
        canvas.clear(Color::TRANSPARENT);
        let r = self.rects(size);

        let full = Rect::new(1.0, 1.0, size.width - 2.0, size.height - 2.0);
        canvas.fill_rounded_rect(
            full,
            CornerRadius::uniform(12.0),
            Color::from_hex(0x0F172A).with_alpha(0.95),
        );
        canvas.stroke_rounded_rect(
            full,
            CornerRadius::uniform(12.0),
            Color::from_hex(0x38BDF8).with_alpha(0.8),
            1.2,
        );

        let is_auto = self.auto_scroll.load(Ordering::Relaxed);
        let key_name = self.current_key_name();
        let is_rebinding = self.hook_flags.rebinding_scroll_key.load(Ordering::Acquire);
        self.btn_toggle_scroll.label = if is_auto {
            format!("暂停滚动 ({key_name})")
        } else {
            format!("开始滚动 ({key_name})")
        };
        self.btn_toggle_scroll.icon = Some(if is_auto {
            IconKind::Pause
        } else {
            IconKind::Play
        });
        self.btn_toggle_scroll.bg = if is_auto {
            Color::from_hex(0xD97706)
        } else {
            Color::from_hex(0x0284C7)
        };
        self.btn_toggle_scroll.bg_hover = if is_auto {
            Color::from_hex(0xF59E0B)
        } else {
            Color::from_hex(0x38BDF8)
        };
        self.btn_speed.label = self.speed_params().2.into();
        if is_rebinding {
            self.btn_rebind_key.label = "请按任意键...".into();
            self.btn_rebind_key.bg = Color::from_hex(0xD97706);
        } else {
            self.btn_rebind_key.label = format!("热键: {key_name}");
            self.btn_rebind_key.bg = Color::from_hex(0x334155);
        }

        if let Ok(p) = self.preview.try_lock() {
            let dir_name = match p.direction {
                ScrollDirection::Vertical => "纵向长截图 (↓)",
                ScrollDirection::Horizontal => "横向长截图 (→)",
            };
            let meta = format!(
                "位置 ({},{}) · 已拼 {}×{} px ({}帧)",
                self.capture_rect.x.round() as i32,
                self.capture_rect.y.round() as i32,
                p.full_width,
                p.full_height,
                p.frame_count
            );

            canvas.draw_text(
                dir_name,
                Rect::new(14.0, 8.0, size.width - 56.0, 24.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 13.5,
                    weight: FontWeight::Bold,
                    color: Color::WHITE,
                    ..Default::default()
                },
            );
            canvas.draw_text(
                &meta,
                Rect::new(14.0, 32.0, size.width - 28.0, 18.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.5,
                    weight: FontWeight::SemiBold,
                    color: Color::from_hex(0x38BDF8),
                    ..Default::default()
                },
            );
            canvas.draw_text(
                &p.status_hint,
                Rect::new(14.0, 51.0, size.width - 28.0, 18.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 10.5,
                    color: Color::from_hex(0xCBD5E1),
                    ..Default::default()
                },
            );

            canvas.fill_rounded_rect(
                r.preview,
                CornerRadius::uniform(8.0),
                Color::from_hex(0x020617),
            );
            let img = &p.thumb;
            if img.width > 0 && img.height > 0 {
                let scale = (r.preview.width / img.width as f32)
                    .min(r.preview.height / img.height as f32);
                let dw = (img.width as f32 * scale).max(1.0);
                let dh = (img.height as f32 * scale).max(1.0);
                let dst = Rect::new(
                    r.preview.x + (r.preview.width - dw) * 0.5,
                    r.preview.y + (r.preview.height - dh) * 0.5,
                    dw,
                    dh,
                );
                canvas.draw_image_bgra(&img.bgra, img.width, img.height, dst, 1.0);
            }
            if p.showing_tail_only {
                let badge = Rect::new(r.preview.x + 6.0, r.preview.y + 6.0, 128.0, 20.0);
                canvas.fill_rounded_rect(
                    badge,
                    CornerRadius::uniform(4.0),
                    Color::from_hex(0x0F172A).with_alpha(0.84),
                );
                canvas.draw_text(
                    "实时同步最新拼接区",
                    Rect::new(badge.x + 6.0, badge.y + 2.0, badge.width - 10.0, 16.0),
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 10.0,
                        color: Color::from_hex(0x7DD3FC),
                        ..Default::default()
                    },
                );

                // Mini progress scrollbar showing total stitched span vs live tail
                match p.direction {
                    ScrollDirection::Vertical => {
                        let track_h = (r.preview.height - 16.0).max(16.0);
                        let thumb_h = (track_h * p.visible_ratio).max(14.0).min(track_h);
                        let tx = r.preview.right() - 7.0;
                        let ty = r.preview.y + 8.0 + (track_h - thumb_h);
                        canvas.fill_rounded_rect(
                            Rect::new(tx, r.preview.y + 8.0, 4.0, track_h),
                            CornerRadius::uniform(2.0),
                            Color::rgba(1.0, 1.0, 1.0, 0.14),
                        );
                        canvas.fill_rounded_rect(
                            Rect::new(tx, ty, 4.0, thumb_h),
                            CornerRadius::uniform(2.0),
                            Color::from_hex(0x38BDF8).with_alpha(0.9),
                        );
                    }
                    ScrollDirection::Horizontal => {
                        let track_w = (r.preview.width - 16.0).max(16.0);
                        let thumb_w = (track_w * p.visible_ratio).max(14.0).min(track_w);
                        let ty = r.preview.bottom() - 7.0;
                        let tx = r.preview.x + 8.0 + (track_w - thumb_w);
                        canvas.fill_rounded_rect(
                            Rect::new(r.preview.x + 8.0, ty, track_w, 4.0),
                            CornerRadius::uniform(2.0),
                            Color::rgba(1.0, 1.0, 1.0, 0.14),
                        );
                        canvas.fill_rounded_rect(
                            Rect::new(tx, ty, thumb_w, 4.0),
                            CornerRadius::uniform(2.0),
                            Color::from_hex(0x34D399).with_alpha(0.9),
                        );
                    }
                }
            }
        }

        canvas.stroke_rounded_rect(
            r.preview,
            CornerRadius::uniform(8.0),
            Color::from_hex(0x334155),
            1.0,
        );
        self.btn_cancel.paint_at(canvas, r.btn_cancel);
        self.btn_toggle_scroll.paint_at(canvas, r.btn_toggle);
        self.btn_speed.paint_at(canvas, r.btn_speed);
        self.btn_rebind_key.paint_at(canvas, r.btn_rebind_key);
        self.btn_preview.paint_at(canvas, r.btn_preview);
        self.btn_pin.paint_at(canvas, r.btn_pin);
        self.btn_copy.paint_at(canvas, r.btn_copy);
        self.btn_save.paint_at(canvas, r.btn_save);
    }

    fn on_event(&mut self, event: &Event, size: Size, ctx: &mut EventCtx) -> EventResponse {
        if let Event::Key(k) = event {
            if k.is_down && k.vk_code == 0x1B {
                self.request_finish(FINISH_CANCEL, ctx);
                return EventResponse::HANDLED;
            }
        }

        let r = self.rects(size);
        let mut repaint = false;

        let (c, rp) = self.btn_cancel.handle_event(event, r.btn_cancel, ctx);
        repaint |= rp;
        if c {
            self.request_finish(FINISH_CANCEL, ctx);
            return EventResponse::HANDLED;
        }

        let (c, rp) = self.btn_toggle_scroll.handle_event(event, r.btn_toggle, ctx);
        repaint |= rp;
        if c {
            self.toggle_auto_scroll();
            return EventResponse::HANDLED;
        }

        let (c, rp) = self.btn_speed.handle_event(event, r.btn_speed, ctx);
        repaint |= rp;
        if c {
            // Cycle: 中(1) -> 慢(0) -> 快(2) -> 中(1)
            self.speed_level = match self.speed_level {
                1 => 0,
                0 => 2,
                _ => 1,
            };
            let (interval_ms, _, label) = self.speed_params();
            let raw = self.panel_hwnd.load(Ordering::Acquire);
            if raw != 0 {
                unsafe {
                    let _ = SetTimer(
                        Some(HWND(raw as *mut std::ffi::c_void)),
                        TIMER_LONG_TICK,
                        interval_ms,
                        None,
                    );
                }
            }
            if let Ok(mut p) = self.preview.try_lock() {
                p.status_hint = format!("已切换为{label} ({interval_ms}ms/步)");
            }
            return EventResponse::HANDLED;
        }

        let (c, rp) = self
            .btn_rebind_key
            .handle_event(event, r.btn_rebind_key, ctx);
        repaint |= rp;
        if c {
            let next = !self.hook_flags.rebinding_scroll_key.load(Ordering::Acquire);
            self.hook_flags
                .rebinding_scroll_key
                .store(next, Ordering::Release);
            if let Ok(mut p) = self.preview.try_lock() {
                p.status_hint = if next {
                    "请按下新热键（如 Space / Shift / Ctrl / F2，Esc 取消）".into()
                } else {
                    format!("已取消改键 · 当前热键: {}", self.current_key_name())
                };
            }
            return EventResponse::HANDLED;
        }

        let (c, rp) = self.btn_preview.handle_event(event, r.btn_preview, ctx);
        repaint |= rp;
        if c {
            self.request_finish(FINISH_PREVIEW, ctx);
            return EventResponse::HANDLED;
        }

        let (c, rp) = self.btn_pin.handle_event(event, r.btn_pin, ctx);
        repaint |= rp;
        if c {
            self.request_finish(FINISH_PIN, ctx);
            return EventResponse::HANDLED;
        }

        let (c, rp) = self.btn_copy.handle_event(event, r.btn_copy, ctx);
        repaint |= rp;
        if c {
            self.request_finish(FINISH_COPY, ctx);
            return EventResponse::HANDLED;
        }

        let (c, rp) = self.btn_save.handle_event(event, r.btn_save, ctx);
        repaint |= rp;
        if c {
            self.request_finish(FINISH_SAVE, ctx);
            return EventResponse::HANDLED;
        }

        if let Event::Mouse(m) = event {
            if let MouseEventKind::Down(MouseButton::Left) = m.kind {
                if m.position.y <= 36.0 && !r.btn_cancel.contains(m.position) {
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

    fn on_timer(&mut self, hwnd: HWND, timer_id: usize) -> bool {
        if timer_id != TIMER_LONG_TICK {
            return false;
        }
        if self.finish_mode.load(Ordering::Relaxed) != FINISH_NONE {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_LONG_TICK);
            }
            return false;
        }

        if self.auto_scroll.load(Ordering::Relaxed) {
            // If user is holding Left Mouse Button (e.g. dragging scrollbar thumb), immediately
            // yield to manual control so auto-scroll never fights the user's mouse!
            let lbutton_down =
                unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 };
            if lbutton_down {
                self.auto_scroll.store(false, Ordering::Relaxed);
                if let Ok(mut p) = self.preview.try_lock() {
                    p.status_hint = "检测到手动拖拽 · 已切换为跟随鼠标实时拼接".into();
                }
                return true;
            }

            let cx = (self.capture_rect.x + self.capture_rect.width * 0.5).round() as i32;
            let cy = (self.capture_rect.y + self.capture_rect.height * 0.5).round() as i32;
            let stage = self.scroll_stage.load(Ordering::Relaxed);
            let (_, step_delta, _) = self.speed_params();
            post_scroll_step(
                &self.scroll_targets,
                cx,
                cy,
                self.direction == ScrollDirection::Horizontal,
                stage,
                step_delta,
            );
        }
        false
    }

    fn on_custom_message(&mut self, hwnd: HWND, msg: u32, _wparam: usize, _lparam: isize) -> bool {
        if msg == WM_AITIY_LONG_REFRESH {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return true;
        }
        if msg == WM_AITIY_LONG_TOGGLE {
            self.toggle_auto_scroll();
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return true;
        }
        if msg == WM_AITIY_LONG_KEY_REBOUND {
            let key_name = self.current_key_name();
            if let Ok(mut p) = self.preview.try_lock() {
                p.status_hint = format!("已将启停热键设为 {key_name} · 按 {key_name} 启停");
            }
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return true;
        }
        if msg == WM_AITIY_LONG_CANCEL {
            self.panel_hwnd.store(0, Ordering::Release);
            self.clear_hook_scroll_state();
            self.auto_scroll.store(false, Ordering::Relaxed);
            let _ = self.finish_mode.compare_exchange(
                FINISH_NONE,
                FINISH_CANCEL,
                Ordering::Release,
                Ordering::Relaxed,
            );
            if let Some(ref bw) = self.border_win {
                bw.hide();
            }
            if let Some(cb) = self.on_window_closed.borrow_mut().take() {
                cb();
            }
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return true;
        }
        false
    }

    fn on_close_requested(&mut self) -> bool {
        self.panel_hwnd.store(0, Ordering::Release);
        self.clear_hook_scroll_state();
        self.auto_scroll.store(false, Ordering::Relaxed);
        let _ = self.finish_mode.compare_exchange(
            FINISH_NONE,
            FINISH_CANCEL,
            Ordering::Release,
            Ordering::Relaxed,
        );
        if let Some(ref bw) = self.border_win {
            bw.hide();
        }
        if let Some(cb) = self.on_window_closed.borrow_mut().take() {
            cb();
        }
        false
    }
}

impl Drop for LongScreenshotDelegate {
    fn drop(&mut self) {
        self.panel_hwnd.store(0, Ordering::Release);
        self.clear_hook_scroll_state();
        self.auto_scroll.store(false, Ordering::Relaxed);
        let _ = self.finish_mode.compare_exchange(
            FINISH_NONE,
            FINISH_CANCEL,
            Ordering::Release,
            Ordering::Relaxed,
        );
        self.border_win.take();
        if let Some(cb) = self.on_window_closed.borrow_mut().take() {
            cb();
        }
    }
}

fn default_long_save_path() -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let base = std::env::var_os("USERPROFILE")
        .map(|p| PathBuf::from(p).join("Pictures").join("Aitiy-RS"))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join(format!("Aitiy_Long_{ts}.png"))
}
