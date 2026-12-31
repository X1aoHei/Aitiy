#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod gesture_ui;
mod history_ui;
mod long_preview_ui;
mod long_screenshot_ui;
mod monitor_ui;
mod pin_ui;
mod quick_fill_ui;
mod rack_ui;
mod remote_ui;
mod ruler_ui;
mod screenshot_ui;
mod selection_ui;
mod text_tool_ui;
mod theme;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aitiy_actions::execute_action;
use aitiy_config::{
    format_vk_short_name, normalize_toggle_vk, ActionId, AppConfig, KeyEchoPosition, OcrEngineMode,
};
use aitiy_gesture::GestureRecognizer;
use aitiy_hud::{format_vk_label, FindMouseState, KeyEchoState};
use aitiy_lua::{run_lua_script, LuaHost, ScriptManager};
use aitiy_ocr::OcrModelStore;
use aitiy_platform::{ActionExecutor, ScreenCapture, WindowManager};
use aitiy_platform_win32::{
    add_clipboard_listener, clipboard_sequence_number, copy_bgra_to_clipboard,
    download_ppocr_models, enumerate_target_apps, enumerate_visible_windows, evict_ppocr_if_idle,
    execute_quick_fill_async, focus_window_at_point, format_gb_pair, format_net_speed,
    get_clipboard_bgra, get_clipboard_text, is_autostart_enabled, pick_folder_dialog,
    recognize_with_mode, remove_clipboard_listener, replay_right_click_at, set_autostart_enabled,
    set_clipboard_text, shell_open, show_tray_context_menu, trim_process_working_set,
    DedicatedHookThread, HardwareSnapshot, HookInputMessage, HookSharedFlags,
    QuickFillFallbackReason, QuickFillOutcome, QuickFillRequest, ReusableScreenCapture,
    SingleInstanceGuard, SystemMonitorSampler, TrayCommand, Win32ActionExecutor,
    Win32ScreenCapture, Win32TrayIcon, Win32WindowManager, WM_AITIY_TRAY, WM_CLIPBOARDUPDATE,
};
use aitiy_qr::{decode_qr_from_bgra, generate_qr_bgra};
use aitiy_remote_screen::{RemoteScreenServer, DEFAULT_PORT};
use aitiy_screenshot::{
    ClipboardEntry, ClipboardEntryKind, ClipboardHistoryStore, HistoryEntry, HistoryKind,
    HistoryStore, RackItem, RackStore, ScreenshotImage, ScrollDirection,
};
use gesture_ui::{
    cursor_for_gestures_tab, handle_gestures_tab_event, paint_gestures_tab, GestureTabOutcome,
    GestureTabState,
};
use history_ui::{
    build_unified_layout, collect_unified_items, hit_test_unified_history,
    hover_signature_unified_history, paint_unified_history, HistoryCategory, HistoryClickAction,
    HistoryItemSource, UnifiedItem,
};
use long_preview_ui::{LongPreviewAction, LongPreviewDelegate};
use long_screenshot_ui::{LongFinishNotice, LongScreenshotDelegate};
use monitor_ui::{
    format_temp_short, load_color, paint_sparkline, reset_monitor_position, sync_monitor_window,
    temp_color, MonitorHostAction, MonitorSharedState, MonitorWindowDelegate,
};
use pin_ui::PinWindowDelegate;
use quick_fill_ui::{QuickFillPickerDelegate, QuickFillPickerResult};
use theme::{paint_focus_ring, paint_tooltip, ThemeFonts, ThemeRadii, ThemeTokens, TypeScale};
use rack_ui::{resize_rack_window_height, RackController, RackHostAction, RackWindowDelegate};
use remote_ui::RemoteViewerDelegate;
use ruler_ui::{
    handle_ruler_settings_click, handle_ruler_settings_wheel, paint_ruler_settings,
    ruler_settings_hover_id, sync_active_ruler_window, RulerHostAction, RulerSettingsClickOutcome,
    RulerSharedState, RulerWindowDelegate,
};
use screenshot_ui::{ScreenshotOverlayDelegate, ScreenshotResult};
use selection_ui::{SelectionToolbarDelegate, SelectionToolbarResult};
use tracing::{info, warn};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForSystem, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    IsWindowVisible, KillTimer, PostMessageW, SetForegroundWindow, SetTimer, SetWindowPos,
    ShowWindow, SWP_NOACTIVATE, SWP_NOZORDER, SW_RESTORE, WM_APP, WM_HOTKEY, WM_LBUTTONUP,
    WM_RBUTTONUP,
};
use zui_backend_win32::{
    post_quit, run_win32_message_loop, trim_shared_gpu_memory, D2DCanvas, Win32Window,
    WindowDelegate,
};
use zui_core::{
    Color, CornerRadius, Event, EventCtx, EventResponse, MouseButton, MouseEventKind, Point, Rect,
    Size, WindowCommand,
};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextOutline, TextStyle, WindowConfig};
use zui_widgets::{Button, IconKind, Switch};

const REPO_URL: &str = "https://github.com/X1aoHei/Aitiy";
const TIMER_KEY_ECHO: usize = 1;
const TIMER_FIND_MOUSE: usize = 2;
const TIMER_RACK_EDGE: usize = 5;
const TIMER_CONFIG_SAVE: usize = 6;
const TIMER_IDLE_TRIM: usize = 7;
const TIMER_UI_ANIM: usize = 8;
const TIMER_CLEAR_CONFIRM: usize = 9;
const TIMER_DOUBLE_COPY_POPUP: usize = 10;
const HOTKEY_SCREENSHOT: i32 = 1;
const HOTKEY_SELECTION: i32 = 2;
const HOTKEY_CLIPBOARD: i32 = 3;
const HOTKEY_RACK: i32 = 4;
const HOTKEY_MONITOR: i32 = 5;
const HOTKEY_RULER: i32 = 6;
const WM_AITIY_GC: u32 = WM_APP + 202;
const WM_AITIY_DRAIN_TASKS: u32 = WM_APP + 203;
const WM_AITIY_HOOK_MSG: u32 = WM_APP + 204;
const WM_AITIY_BG_DONE: u32 = WM_APP + 205;

enum AsyncUiTask {
    ShowKeyEcho,
    HideKeyEcho,
    HideFindMouse,
    HideGestureOverlay,
    HideRack,
    ResizeRackHeight(bool),
    SyncMonitorWindow,
    InvalidateSettings,
    OpenHistoryGallery,
    OpenMonitorTab,
    OpenRulerTab,
    SpawnPin {
        image: ScreenshotImage,
        screen_x: i32,
        screen_y: i32,
        record_history: bool,
    },
    StartLongScreenshot {
        capture_rect: Rect,
        initial: ScreenshotImage,
        direction: ScrollDirection,
    },
}

enum BgCompletion {
    Toast(String),
    Pin {
        image: ScreenshotImage,
        screen_x: i32,
        screen_y: i32,
        record_history: bool,
    },
    LongPreview {
        image: ScreenshotImage,
        direction: ScrollDirection,
        screen_x: i32,
        screen_y: i32,
    },
    HistoryRecorded {
        entry: HistoryEntry,
        thumb: ScreenshotImage,
    },
    ClipboardImageRecorded {
        entry: ClipboardEntry,
        thumb: ScreenshotImage,
    },
    RackImageReady {
        item: RackItem,
        thumb: ScreenshotImage,
        force_enable: bool,
        toast: Option<String>,
    },
    HardwareSample(HardwareSnapshot),
    OcrDownloadFinished {
        ready: bool,
        toast: String,
    },
    DataDirSize(u64),
}

fn post_app_msg(settings_hwnd: HWND, msg: u32) {
    if !settings_hwnd.0.is_null() {
        unsafe {
            let _ = PostMessageW(Some(settings_hwnd), msg, WPARAM(0), LPARAM(0));
        }
    }
}

fn schedule_gc(settings_hwnd: HWND) {
    post_app_msg(settings_hwnd, WM_AITIY_GC);
}

fn schedule_config_save(settings_hwnd: HWND) {
    if !settings_hwnd.0.is_null() {
        unsafe {
            let _ = SetTimer(Some(settings_hwnd), TIMER_CONFIG_SAVE, 500, None);
        }
    }
}

struct SharedAppState {
    config: AppConfig,
    config_path: PathBuf,
    hook_flags: Arc<HookSharedFlags>,
    bg_tx: mpsc::Sender<BgCompletion>,
    recognizer: GestureRecognizer,
    gesture_start_pt: Option<Point>,
    key_echo: KeyEchoState,
    find_mouse: FindMouseState,
    virtual_rect: Rect,
    last_status: String,
    tray: Option<Win32TrayIcon>,
    active_screenshot: Option<Rc<Win32Window>>,
    active_long_screenshot: Option<Rc<Win32Window>>,
    active_long_preview: Option<Rc<Win32Window>>,
    active_selection: Option<Rc<Win32Window>>,
    active_quick_fill: Option<Rc<Win32Window>>,
    remote_server: Option<RemoteScreenServer>,
    remote_viewer: Option<Rc<Win32Window>>,
    scripts: ScriptManager,
    screenshot_active: bool,
    gc_screenshot: bool,
    gc_long_screenshot: bool,
    gc_long_preview: bool,
    gc_selection: bool,
    gc_quick_fill: bool,
    gc_remote_viewer: bool,
    gc_ruler: bool,
    config_dirty: bool,
    pending_tasks: VecDeque<AsyncUiTask>,
    pins: Vec<(u64, Rc<Win32Window>)>,
    closed_pin_ids: Vec<u64>,
    next_pin_id: u64,
    history: HistoryStore,
    clipboard_history: ClipboardHistoryStore,
    last_clip_seq: u32,
    rack_ctrl: Rc<RefCell<RackController>>,
    rack_win: Option<Rc<Win32Window>>,
    monitor_state: Rc<RefCell<MonitorSharedState>>,
    monitor_win: Option<Rc<Win32Window>>,
    monitor_wake: Arc<(Mutex<bool>, Condvar)>,
    ruler_state: Rc<RefCell<RulerSharedState>>,
    ruler_win: Option<Rc<Win32Window>>,
    ocr_store: OcrModelStore,
    ocr_model_ready: bool,
    ocr_downloading: bool,
}

impl SharedAppState {
    fn sync_hook_flags(&self) {
        self.hook_flags
            .paused
            .store(self.config.paused, Ordering::Relaxed);
        self.hook_flags
            .gesture_enabled
            .store(self.config.gesture.enabled, Ordering::Relaxed);
        self.hook_flags
            .key_echo_enabled
            .store(self.config.key_echo_enabled, Ordering::Relaxed);
        self.hook_flags
            .find_mouse_enabled
            .store(self.config.find_mouse_enabled, Ordering::Relaxed);
        self.hook_flags
            .quick_fill_enabled
            .store(self.config.quick_fill.enabled, Ordering::Relaxed);
        self.hook_flags.quick_fill_window_ms.store(
            self.config.quick_fill.double_copy_window_ms,
            Ordering::Relaxed,
        );
        self.hook_flags.long_scroll_toggle_vk.store(
            normalize_toggle_vk(self.config.long_scroll_toggle_vk),
            Ordering::Release,
        );
        let busy = self.screenshot_active || self.active_long_screenshot.is_some();
        self.hook_flags.overlay_busy.store(busy, Ordering::Relaxed);
        if !self.screenshot_active {
            self.hook_flags.screenshot_hwnd.store(0, Ordering::Release);
        }
        let rack_edge_on = !self.config.paused
            && self.config.rack.enabled
            && self.config.rack.display_mode == 0;
        self.hook_flags
            .rack_edge_enabled
            .store(rack_edge_on, Ordering::Relaxed);
        if let Ok(rc) = self.rack_ctrl.try_borrow() {
            let wa = rc.work_area;
            self.hook_flags
                .rack_edge_left_x
                .store(wa.x as i32, Ordering::Relaxed);
            self.hook_flags
                .rack_edge_right_x
                .store(wa.right() as i32, Ordering::Relaxed);
            self.hook_flags
                .rack_edge_top_y
                .store(wa.y as i32 + 4, Ordering::Relaxed);
        }
    }

    fn save_config(&self) {
        self.sync_hook_flags();
        if let Err(e) = self.config.save(&self.config_path) {
            warn!(error = %e, "Failed to save config");
        }
    }

    /// Marks config dirty and schedules a debounced 500ms disk write on `settings_hwnd`
    /// so high-frequency wheel/key-repeat adjustments never stall the UI thread with NTFS writes.
    fn mark_config_dirty(&mut self, settings_hwnd: HWND) {
        self.sync_hook_flags();
        self.config_dirty = true;
        schedule_config_save(settings_hwnd);
    }

    fn flush_config_if_dirty(&mut self) {
        if self.config_dirty {
            self.config_dirty = false;
            self.save_config();
        }
    }

    /// Updates the background hardware monitor sampler gate: parks the thread with 0 wakeups/sec
    /// when both the floating Hardware Monitor overlay and Control Center window are hidden.
    fn sync_monitor_sampler_gate(&self, settings_hwnd: HWND) {
        let want_active = self.config.monitor.enabled
            || (!settings_hwnd.0.is_null() && unsafe { IsWindowVisible(settings_hwnd).as_bool() });
        let (lock, cvar) = &*self.monitor_wake;
        if let Ok(mut active) = lock.lock() {
            if *active != want_active {
                *active = want_active;
                cvar.notify_all();
            }
        }
    }

    /// Syncs hook flags for event-driven Rack edge-reveal and stops the Settings caret timer
    /// whenever the Control Center window is hidden.
    fn sync_rack_edge_timer(&self, settings_hwnd: HWND) {
        self.sync_hook_flags();
        if settings_hwnd.0.is_null() {
            return;
        }
        let settings_visible = unsafe { IsWindowVisible(settings_hwnd).as_bool() };
        if !settings_visible {
            unsafe {
                let _ = KillTimer(Some(settings_hwnd), TIMER_RACK_EDGE);
            }
        }
    }

    fn update_tray_tooltip(&self) {
        if let Some(tray) = self.tray.as_ref() {
            let tip = if self.config.paused {
                "Aitiy-RS (已暂停)"
            } else {
                "Aitiy-RS (运行中 · 手势 / 截图贴图 / 按键回显)"
            };
            tray.update_tooltip(tip);
        }
    }

    fn abort_active_gesture(&mut self, settings_hwnd: HWND) {
        self.hook_flags
            .right_button_captured
            .store(false, Ordering::Relaxed);
        self.gesture_start_pt = None;
        if self.recognizer.is_active() {
            self.recognizer.cancel();
            self.pending_tasks.push_back(AsyncUiTask::HideGestureOverlay);
            post_app_msg(settings_hwnd, WM_AITIY_DRAIN_TASKS);
        }
    }

    /// Collects all closed child windows for dropping OUTSIDE any `RefCell<SharedAppState>` borrow,
    /// structurally preventing re-entrant `BorrowMutError` if a window's `Drop` invokes a callback.
    fn take_closed_windows(&mut self) -> Vec<Rc<Win32Window>> {
        let mut to_drop = Vec::new();
        let mut hooks_changed = false;
        if self.gc_screenshot {
            if let Some(w) = self.active_screenshot.take() {
                to_drop.push(w);
            }
            self.gc_screenshot = false;
            hooks_changed = true;
        }
        if self.gc_long_screenshot {
            if let Some(w) = self.active_long_screenshot.take() {
                to_drop.push(w);
            }
            self.gc_long_screenshot = false;
            hooks_changed = true;
        }
        if self.gc_long_preview {
            if let Some(w) = self.active_long_preview.take() {
                to_drop.push(w);
            }
            self.gc_long_preview = false;
        }
        if hooks_changed {
            self.sync_hook_flags();
        }
        if self.gc_selection {
            if let Some(w) = self.active_selection.take() {
                to_drop.push(w);
            }
            self.gc_selection = false;
        }
        if self.gc_quick_fill {
            if let Some(w) = self.active_quick_fill.take() {
                to_drop.push(w);
            }
            self.hook_flags.quick_fill_hwnd.store(0, Ordering::Release);
            self.gc_quick_fill = false;
        }
        if self.gc_remote_viewer {
            if let Some(w) = self.remote_viewer.take() {
                to_drop.push(w);
            }
            self.gc_remote_viewer = false;
        }
        if self.gc_ruler && !self.ruler_state.borrow().menu_open {
            if let Some(w) = self.ruler_win.take() {
                to_drop.push(w);
            }
            self.gc_ruler = false;
        }
        if !self.closed_pin_ids.is_empty() {
            let closed = std::mem::take(&mut self.closed_pin_ids);
            let mut remaining = Vec::with_capacity(self.pins.len());
            for (id, win) in self.pins.drain(..) {
                if closed.contains(&id) {
                    to_drop.push(win);
                } else {
                    remaining.push((id, win));
                }
            }
            self.pins = remaining;
        }
        self.sync_hook_flags();
        to_drop
    }
}

fn gc_shared_windows(shared: &Rc<RefCell<SharedAppState>>) {
    let to_drop = shared.borrow_mut().take_closed_windows();
    drop(to_drop);
}

fn primary_work_area_or_default() -> Rect {
    Win32WindowManager
        .primary_work_area()
        .unwrap_or_else(|_| Rect::new(0.0, 0.0, 1920.0, 1040.0))
}

fn apply_ruler_window_sync(
    shared: &Rc<RefCell<SharedAppState>>,
    settings_hwnd: HWND,
    win: &Win32Window,
    rstate: &Rc<RefCell<RulerSharedState>>,
    cfg: &aitiy_config::RulerConfig,
    work_area: Rect,
) {
    if let Some((nx, ny, applied_len)) = sync_active_ruler_window(win, rstate, cfg, work_area) {
        let mut s = shared.borrow_mut();
        s.config.ruler.pos_x = Some(nx);
        s.config.ruler.pos_y = Some(ny);
        s.config.ruler.length_px = applied_len;
        {
            let mut rs = s.ruler_state.borrow_mut();
            rs.config.pos_x = Some(nx);
            rs.config.pos_y = Some(ny);
            rs.config.length_px = applied_len;
        }
        s.mark_config_dirty(settings_hwnd);
    }
}

/// Lazily spawns the Screen Ruler overlay when `want_open == true`, or destroys its window
/// and reclaims GPU/working-set memory immediately when `want_open == false`.
fn set_ruler_enabled(
    shared: &Rc<RefCell<SharedAppState>>,
    settings_hwnd: HWND,
    want_open: bool,
) {
    if want_open {
        gc_shared_windows(shared);
        let work_area = primary_work_area_or_default();
        let (existing, cfg, rstate, hook_flags) = {
            let mut s = shared.borrow_mut();
            s.gc_ruler = false;
            s.config.ruler.enabled = true;
            {
                let mut rs = s.ruler_state.borrow_mut();
                rs.config = s.config.ruler.clone();
                rs.dark_mode = s.config.dark_mode;
            }
            s.last_status = "屏幕标尺已打开（Esc 或 × 关闭释放内存）".into();
            (
                s.ruler_win.clone(),
                s.config.ruler.clone(),
                Rc::clone(&s.ruler_state),
                Arc::clone(&s.hook_flags),
            )
        };
        if let Some(w) = existing {
            apply_ruler_window_sync(shared, settings_hwnd, &w, &rstate, &cfg, work_area);
        } else {
            // Use Weak to avoid a strong Rc cycle: SharedAppState -> ruler_win -> on_action -> SharedAppState.
            let shared_cb = Rc::downgrade(shared);
            let shwnd = settings_hwnd;
            match RulerWindowDelegate::spawn(
                rstate,
                work_area,
                hook_flags,
                Box::new(move |action| {
                    let Some(shared_rc) = shared_cb.upgrade() else {
                        return;
                    };
                    match action {
                        RulerHostAction::ConfigChanged(new_cfg) => {
                            if let Ok(mut s) = shared_rc.try_borrow_mut() {
                                s.config.ruler = new_cfg;
                                s.mark_config_dirty(shwnd);
                                s.pending_tasks.push_back(AsyncUiTask::InvalidateSettings);
                            }
                            post_app_msg(shwnd, WM_AITIY_DRAIN_TASKS);
                        }
                        RulerHostAction::OpenSettingsTab => {
                            if let Ok(mut s) = shared_rc.try_borrow_mut() {
                                s.pending_tasks.push_back(AsyncUiTask::OpenRulerTab);
                            }
                            post_app_msg(shwnd, WM_AITIY_DRAIN_TASKS);
                        }
                        RulerHostAction::CloseRequested => {
                            if let Ok(mut s) = shared_rc.try_borrow_mut() {
                                s.config.ruler.enabled = false;
                                s.ruler_state.borrow_mut().config.enabled = false;
                                s.gc_ruler = true;
                                s.last_status = "已关闭屏幕标尺并释放窗口内存".into();
                                s.pending_tasks.push_back(AsyncUiTask::InvalidateSettings);
                            }
                            schedule_gc(shwnd);
                            post_app_msg(shwnd, WM_AITIY_DRAIN_TASKS);
                        }
                        RulerHostAction::MenuClosed => {
                            let need_gc = shared_rc
                                .try_borrow()
                                .map(|s| s.gc_ruler)
                                .unwrap_or(false);
                            if need_gc {
                                schedule_gc(shwnd);
                            }
                        }
                    }
                }),
            ) {
                Ok(win) => {
                    shared.borrow_mut().ruler_win = Some(win);
                }
                Err(e) => {
                    warn!(error = %e, "Failed to spawn Screen Ruler window");
                    let mut s = shared.borrow_mut();
                    s.config.ruler.enabled = false;
                    s.ruler_state.borrow_mut().config.enabled = false;
                    s.last_status = format!("屏幕标尺创建失败: {e}");
                }
            }
        }
    } else {
        {
            let mut s = shared.borrow_mut();
            s.config.ruler.enabled = false;
            s.ruler_state.borrow_mut().config.enabled = false;
            s.gc_ruler = true;
            s.last_status = "已关闭屏幕标尺并释放窗口内存".into();
        }
        schedule_gc(settings_hwnd);
    }
    unsafe {
        let _ = InvalidateRect(Some(settings_hwnd), None, false);
    }
}

/// Applies ruler config changes to an open ruler window if currently active.
fn sync_ruler_if_open(shared: &Rc<RefCell<SharedAppState>>, settings_hwnd: HWND) {
    let work_area = primary_work_area_or_default();
    let (win_opt, rstate, cfg) = {
        let s = shared.borrow();
        {
            let mut rs = s.ruler_state.borrow_mut();
            rs.config = s.config.ruler.clone();
            rs.dark_mode = s.config.dark_mode;
        }
        (
            s.ruler_win.clone(),
            Rc::clone(&s.ruler_state),
            s.config.ruler.clone(),
        )
    };
    if let Some(w) = win_opt {
        apply_ruler_window_sync(shared, settings_hwnd, &w, &rstate, &cfg, work_area);
    }
}

fn show_toast(
    shared: &Rc<RefCell<SharedAppState>>,
    settings_hwnd: HWND,
    msg: impl Into<String>,
) {
    let text = msg.into();
    if let Ok(mut s) = shared.try_borrow_mut() {
        s.last_status = text.clone();
        s.key_echo.push_key(text, Instant::now());
        s.pending_tasks.push_back(AsyncUiTask::ShowKeyEcho);
        s.pending_tasks.push_back(AsyncUiTask::InvalidateSettings);
    }
    post_app_msg(settings_hwnd, WM_AITIY_DRAIN_TASKS);
}

fn send_bg_completion(tx: &mpsc::Sender<BgCompletion>, hwnd_raw: isize, item: BgCompletion) {
    let _ = tx.send(item);
    if hwnd_raw != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd_raw as *mut std::ffi::c_void)),
                WM_AITIY_BG_DONE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

fn record_history_async(
    tx: mpsc::Sender<BgCompletion>,
    hwnd_raw: isize,
    base_dir: PathBuf,
    kind: HistoryKind,
    image: ScreenshotImage,
    screen_pos: Option<(i32, i32)>,
) {
    thread::spawn(move || {
        if let Ok((entry, thumb)) =
            HistoryStore::write_entry_to_disk(&base_dir, kind, &image, screen_pos)
        {
            send_bg_completion(
                &tx,
                hwnd_raw,
                BgCompletion::HistoryRecorded { entry, thumb },
            );
        }
    });
}

fn hang_image_to_rack_async(
    tx: mpsc::Sender<BgCompletion>,
    hwnd_raw: isize,
    rack_dir: PathBuf,
    rack_id: u64,
    image: ScreenshotImage,
) {
    thread::spawn(move || {
        if let Ok((item, thumb)) =
            RackStore::write_image_files(&rack_dir, rack_id, &image, String::new())
        {
            send_bg_completion(
                &tx,
                hwnd_raw,
                BgCompletion::RackImageReady {
                    item,
                    thumb,
                    force_enable: false,
                    toast: None,
                },
            );
        }
    });
}

fn maybe_auto_hang_image(shared: &Rc<RefCell<SharedAppState>>, hwnd: HWND, image: ScreenshotImage) {
    let job = {
        let s = shared.borrow();
        if s.config.rack.enabled && s.config.rack.auto_capture {
            let mut rc = s.rack_ctrl.borrow_mut();
            let rack_dir = rc.store.base_dir().to_path_buf();
            let rack_id = rc.store.alloc_id();
            Some((s.bg_tx.clone(), rack_dir, rack_id))
        } else {
            None
        }
    };
    if let Some((tx, rack_dir, rack_id)) = job {
        hang_image_to_rack_async(tx, hwnd.0 as isize, rack_dir, rack_id, image);
    }
}

fn spawn_image_pin(
    shared: Rc<RefCell<SharedAppState>>,
    settings_hwnd: HWND,
    image: ScreenshotImage,
    screen_x: i32,
    screen_y: i32,
    record_history: bool,
) {
    let (w, h) = (image.width, image.height);
    if record_history {
        let (tx, hist_dir) = {
            let s = shared.borrow();
            (s.bg_tx.clone(), s.history.base_dir().to_path_buf())
        };
        record_history_async(
            tx,
            settings_hwnd.0 as isize,
            hist_dir,
            HistoryKind::Pin,
            image.clone(),
            Some((screen_x, screen_y)),
        );
    }
    gc_shared_windows(&shared);
    let pin_id = {
        let mut s = shared.borrow_mut();
        let id = s.next_pin_id;
        s.next_pin_id += 1;
        id
    };
    let close_shared = Rc::downgrade(&shared);
    if let Ok(pin_win) = PinWindowDelegate::spawn(
        image,
        screen_x,
        screen_y,
        Box::new(move || {
            if let Some(rc) = close_shared.upgrade() {
                if let Ok(mut st) = rc.try_borrow_mut() {
                    st.closed_pin_ids.push(pin_id);
                    st.hook_flags.arm_right_click_cooldown(300);
                }
            }
            schedule_gc(settings_hwnd);
        }),
    ) {
        let count = {
            let mut s = shared.borrow_mut();
            s.pins.push((pin_id, pin_win));
            s.pins.len()
        };
        show_toast(
            &shared,
            settings_hwnd,
            format!("已贴图 ({w}×{h}) · 当前 {count} 张"),
        );
    }
}

fn launch_long_screenshot(
    shared: Rc<RefCell<SharedAppState>>,
    settings_hwnd: HWND,
    capture_rect: Rect,
    initial: ScreenshotImage,
    direction: ScrollDirection,
) {
    let work_area = Win32WindowManager
        .primary_work_area()
        .unwrap_or_else(|_| Rect::new(0.0, 0.0, 1920.0, 1040.0));
    let (bg_tx, hook_flags) = {
        let s = shared.borrow();
        (s.bg_tx.clone(), Arc::clone(&s.hook_flags))
    };
    let hwnd_raw = settings_hwnd.0 as isize;
    let close_shared = Rc::downgrade(&shared);

    match LongScreenshotDelegate::spawn(
        capture_rect,
        initial,
        direction,
        work_area,
        hook_flags,
        move |notice| match notice {
            LongFinishNotice::Cancelled => {
                send_bg_completion(&bg_tx, hwnd_raw, BgCompletion::Toast("已退出长截图".into()));
            }
            LongFinishNotice::Toast { text, recorded } => {
                if let Some((entry, thumb)) = recorded {
                    send_bg_completion(
                        &bg_tx,
                        hwnd_raw,
                        BgCompletion::HistoryRecorded { entry, thumb },
                    );
                }
                send_bg_completion(&bg_tx, hwnd_raw, BgCompletion::Toast(text));
            }
            LongFinishNotice::Pin {
                image,
                screen_x,
                screen_y,
            } => {
                send_bg_completion(
                    &bg_tx,
                    hwnd_raw,
                    BgCompletion::Pin {
                        image,
                        screen_x,
                        screen_y,
                        record_history: true,
                    },
                );
            }
            LongFinishNotice::Preview {
                image,
                direction,
                screen_x,
                screen_y,
            } => {
                send_bg_completion(
                    &bg_tx,
                    hwnd_raw,
                    BgCompletion::LongPreview {
                        image,
                        direction,
                        screen_x,
                        screen_y,
                    },
                );
            }
        },
        Box::new(move || {
            if let Some(rc) = close_shared.upgrade() {
                if let Ok(mut s) = rc.try_borrow_mut() {
                    s.gc_long_screenshot = true;
                    s.hook_flags.arm_right_click_cooldown(350);
                }
            }
            schedule_gc(settings_hwnd);
        }),
    ) {
        Ok(win) => {
            let mut s = shared.borrow_mut();
            s.active_long_screenshot = Some(win);
            s.sync_hook_flags();
        }
        Err(e) => {
            warn!(error = %e, "Failed to start LongScreenshot panel");
        }
    }
}

fn launch_long_preview(
    shared: Rc<RefCell<SharedAppState>>,
    settings_hwnd: HWND,
    image: ScreenshotImage,
    direction: ScrollDirection,
    screen_x: i32,
    screen_y: i32,
) {
    let work_area = Win32WindowManager
        .primary_work_area()
        .unwrap_or_else(|_| Rect::new(0.0, 0.0, 1920.0, 1040.0));
    gc_shared_windows(&shared);
    let (bg_tx, hist_dir, prev_preview) = {
        let mut s = shared.borrow_mut();
        let prev = s.active_long_preview.take();
        (s.bg_tx.clone(), s.history.base_dir().to_path_buf(), prev)
    };
    drop(prev_preview);
    let hwnd_raw = settings_hwnd.0 as isize;
    let action_shared = Rc::downgrade(&shared);
    let close_shared = Rc::downgrade(&shared);

    match LongPreviewDelegate::spawn(
        image,
        direction,
        screen_x,
        screen_y,
        work_area,
        Box::new(move |act| {
            let Some(action_shared) = action_shared.upgrade() else {
                return;
            };
            match act {
                LongPreviewAction::Copied(img) => {
                    let (w, h) = (img.width, img.height);
                    maybe_auto_hang_image(&action_shared, settings_hwnd, img.clone());
                    record_history_async(
                        bg_tx.clone(),
                        hwnd_raw,
                        hist_dir.clone(),
                        HistoryKind::LongScreenshot,
                        img,
                        Some((screen_x, screen_y)),
                    );
                    show_toast(&action_shared, settings_hwnd, format!("长截图已复制 ({w}×{h})"));
                }
                LongPreviewAction::SavePng(img) => {
                    maybe_auto_hang_image(&action_shared, settings_hwnd, img.clone());
                    let tx = bg_tx.clone();
                    let hd = hist_dir.clone();
                    thread::spawn(move || {
                        if let Ok((entry, thumb)) = HistoryStore::write_entry_to_disk(
                            &hd,
                            HistoryKind::LongScreenshot,
                            &img,
                            Some((screen_x, screen_y)),
                        ) {
                            send_bg_completion(
                                &tx,
                                hwnd_raw,
                                BgCompletion::HistoryRecorded { entry, thumb },
                            );
                        }
                        let ts = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or(0);
                        let path = std::env::var_os("USERPROFILE")
                            .map(|p| PathBuf::from(p).join("Pictures").join("Aitiy-RS"))
                            .unwrap_or_else(|| PathBuf::from("."))
                            .join(format!("Aitiy_Long_{ts}.png"));
                        let msg = match img.save_png(&path) {
                            Ok(()) => format!(
                                "长截图已保存: {}",
                                path.file_name().unwrap_or_default().to_string_lossy()
                            ),
                            Err(e) => format!("长截图保存失败: {e}"),
                        };
                        send_bg_completion(&tx, hwnd_raw, BgCompletion::Toast(msg));
                    });
                }
                LongPreviewAction::Pinned {
                    image,
                    screen_x,
                    screen_y,
                } => {
                    maybe_auto_hang_image(&action_shared, settings_hwnd, image.clone());
                    {
                        let mut s = action_shared.borrow_mut();
                        s.pending_tasks.push_back(AsyncUiTask::SpawnPin {
                            image,
                            screen_x,
                            screen_y,
                            record_history: true,
                        });
                    }
                    post_app_msg(settings_hwnd, WM_AITIY_DRAIN_TASKS);
                }
            }
        }),
        Box::new(move || {
            if let Some(rc) = close_shared.upgrade() {
                if let Ok(mut s) = rc.try_borrow_mut() {
                    s.gc_long_preview = true;
                }
            }
            schedule_gc(settings_hwnd);
        }),
    ) {
        Ok(win) => {
            shared.borrow_mut().active_long_preview = Some(win);
        }
        Err(e) => {
            warn!(error = %e, "Failed to open LongPreview window");
        }
    }
}

fn launch_screenshot(shared: Rc<RefCell<SharedAppState>>, settings_hwnd: HWND) {
    gc_shared_windows(&shared);
    let prev_shot = {
        let mut s = shared.borrow_mut();
        if s.screenshot_active || s.active_long_screenshot.is_some() {
            return;
        }
        s.abort_active_gesture(settings_hwnd);
        s.active_screenshot.take()
    };
    drop(prev_shot);

    let vr = Win32WindowManager
        .virtual_screen_rect()
        .unwrap_or_else(|_| shared.borrow().virtual_rect);

    // Snapshot all visible windows in front-to-back Z-order BEFORE showing the overlay
    // so hovering immediately auto-detects and highlights the exact window under cursor.
    let detected_windows = enumerate_visible_windows(vr);
    let initial_cursor_phys = Win32WindowManager.cursor_position().ok();

    let capture = match Win32ScreenCapture.capture_rect_bgra(vr) {
        Ok((w, h, bgra)) => ScreenshotImage::new(w, h, bgra),
        Err(e) => {
            warn!(error = %e, "Screen capture failed");
            show_toast(&shared, settings_hwnd, format!("截图失败: {e}"));
            return;
        }
    };

    let finish_shared = Rc::downgrade(&shared);
    let bg_tx = shared.borrow().bg_tx.clone();
    let hwnd_raw = settings_hwnd.0 as isize;
    let uia_notify_hwnd = Arc::new(AtomicIsize::new(0));

    let delegate = ScreenshotOverlayDelegate::new(
        capture,
        Point::new(vr.x, vr.y),
        detected_windows,
        initial_cursor_phys,
        Arc::clone(&uia_notify_hwnd),
        Box::new(move |res| {
            let Some(finish_shared) = finish_shared.upgrade() else {
                return;
            };
            let mut pin_req: Option<(ScreenshotImage, i32, i32)> = None;
            let mut toast_msg: Option<String> = None;
            if let Ok(mut s) = finish_shared.try_borrow_mut() {
                s.screenshot_active = false;
                s.gc_screenshot = true;
                s.hook_flags.arm_right_click_cooldown(350);
                s.sync_hook_flags();

                match res {
                    ScreenshotResult::Cancelled => {
                        s.last_status = "已取消截图".into();
                    }
                    ScreenshotResult::Copied(img) => {
                        let (w, h) = (img.width, img.height);
                        let hist_dir = s.history.base_dir().to_path_buf();
                        if s.config.rack.enabled && s.config.rack.auto_capture {
                            let mut rc = s.rack_ctrl.borrow_mut();
                            let rack_dir = rc.store.base_dir().to_path_buf();
                            let rack_id = rc.store.alloc_id();
                            hang_image_to_rack_async(
                                bg_tx.clone(),
                                hwnd_raw,
                                rack_dir,
                                rack_id,
                                img.clone(),
                            );
                        }
                        record_history_async(
                            bg_tx.clone(),
                            hwnd_raw,
                            hist_dir,
                            HistoryKind::Screenshot,
                            img,
                            None,
                        );
                        toast_msg = Some(format!("截图已复制 ({w}×{h})"));
                    }
                    ScreenshotResult::SavePng(img) => {
                        let tx = bg_tx.clone();
                        let hist_dir = s.history.base_dir().to_path_buf();
                        if s.config.rack.enabled && s.config.rack.auto_capture {
                            let mut rc = s.rack_ctrl.borrow_mut();
                            let rack_dir = rc.store.base_dir().to_path_buf();
                            let rack_id = rc.store.alloc_id();
                            hang_image_to_rack_async(
                                bg_tx.clone(),
                                hwnd_raw,
                                rack_dir,
                                rack_id,
                                img.clone(),
                            );
                        }
                        thread::spawn(move || {
                            if let Ok((entry, thumb)) = HistoryStore::write_entry_to_disk(
                                &hist_dir,
                                HistoryKind::Screenshot,
                                &img,
                                None,
                            ) {
                                send_bg_completion(
                                    &tx,
                                    hwnd_raw,
                                    BgCompletion::HistoryRecorded { entry, thumb },
                                );
                            }
                            let ts = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .map(|d| d.as_secs())
                                .unwrap_or(0);
                            let path = std::env::var_os("USERPROFILE")
                                .map(|p| PathBuf::from(p).join("Pictures").join("Aitiy-RS"))
                                .unwrap_or_else(|| PathBuf::from("."))
                                .join(format!("Aitiy_{ts}.png"));
                            let msg = match img.save_png(&path) {
                                Ok(()) => format!(
                                    "已保存 PNG: {}",
                                    path.file_name().unwrap_or_default().to_string_lossy()
                                ),
                                Err(e) => format!("保存 PNG 失败: {e}"),
                            };
                            send_bg_completion(&tx, hwnd_raw, BgCompletion::Toast(msg));
                        });
                    }
                    ScreenshotResult::RunOcr(img) => {
                        let tx = bg_tx.clone();
                        let mode = s.config.ocr_engine;
                        let store = s.ocr_store.clone();
                        toast_msg = Some(format!("正在识别文字 ({})...", mode.label()));
                        thread::spawn(move || {
                            let msg = match recognize_with_mode(&img, mode, &store) {
                                Ok(r) if !r.text.trim().is_empty() => {
                                    let _ = set_clipboard_text(&r.text);
                                    let single_line: String = r
                                        .text
                                        .replace(['\r', '\n'], " ")
                                        .chars()
                                        .take(22)
                                        .collect();
                                    let tag = if r.engine_name.contains("PP-OCR") {
                                        "PP-OCRv4"
                                    } else {
                                        "原生增强"
                                    };
                                    format!("OCR[{tag}] 已复制: {single_line}")
                                }
                                Ok(_) => "OCR: 未识别到文字".into(),
                                Err(e) => format!("OCR 失败: {e}"),
                            };
                            send_bg_completion(&tx, hwnd_raw, BgCompletion::Toast(msg));
                        });
                    }
                    ScreenshotResult::RunQr(img) => {
                        let tx = bg_tx.clone();
                        thread::spawn(move || {
                            let msg = match decode_qr_from_bgra(&img) {
                                Ok(list) => {
                                    let joined = list.join("\n");
                                    let _ = set_clipboard_text(&joined);
                                    let preview: String = joined.chars().take(24).collect();
                                    format!("扫码已复制: {preview}")
                                }
                                Err(_) => "未检测到二维码".into(),
                            };
                            send_bg_completion(&tx, hwnd_raw, BgCompletion::Toast(msg));
                        });
                    }
                    ScreenshotResult::LongScreenshot {
                        capture_rect,
                        initial,
                        direction,
                    } => {
                        s.pending_tasks.push_back(AsyncUiTask::StartLongScreenshot {
                            capture_rect,
                            initial,
                            direction,
                        });
                        post_app_msg(settings_hwnd, WM_AITIY_DRAIN_TASKS);
                    }
                    ScreenshotResult::Pinned {
                        image,
                        screen_x,
                        screen_y,
                    } => {
                        pin_req = Some((image, screen_x, screen_y));
                    }
                }
            }
            if let Some((image, screen_x, screen_y)) = pin_req {
                maybe_auto_hang_image(&finish_shared, settings_hwnd, image.clone());
                {
                    let mut s = finish_shared.borrow_mut();
                    s.pending_tasks.push_back(AsyncUiTask::SpawnPin {
                        image,
                        screen_x,
                        screen_y,
                        record_history: true,
                    });
                }
                post_app_msg(settings_hwnd, WM_AITIY_DRAIN_TASKS);
            }
            if let Some(msg) = toast_msg {
                show_toast(&finish_shared, settings_hwnd, msg);
            } else {
                unsafe {
                    let _ = InvalidateRect(Some(settings_hwnd), None, false);
                }
            }
            schedule_gc(settings_hwnd);
        }),
    );

    let cfg = WindowConfig {
        title: "Aitiy Screenshot".into(),
        class_name: "AitiyRS.Screenshot".into(),
        x: Some(vr.x as i32),
        y: Some(vr.y as i32),
        width: vr.width as u32,
        height: vr.height as u32,
        borderless: true,
        transparent: true,
        topmost: true,
        click_through: false,
        no_activate: false,
        tool_window: true,
        initially_visible: true,
        physical_bounds: true,
    };

    match Win32Window::create(cfg, Box::new(delegate), false) {
        Ok(win) => {
            let shot_raw = win.hwnd().0 as isize;
            uia_notify_hwnd.store(shot_raw, Ordering::Release);
            win.set_timer(91, 260);
            win.show();
            let mut s = shared.borrow_mut();
            s.virtual_rect = vr;
            s.screenshot_active = true;
            s.hook_flags.screenshot_hwnd.store(shot_raw, Ordering::Release);
            s.active_screenshot = Some(Rc::new(win));
            s.sync_hook_flags();
        }
        Err(e) => {
            warn!(error = %e, "Failed to create Screenshot overlay");
        }
    }
}

fn spawn_qr_popup(shared: Rc<RefCell<SharedAppState>>, settings_hwnd: HWND, text: &str) {
    let Ok(img) = generate_qr_bgra(text, 7) else {
        return;
    };
    let cursor = Win32WindowManager
        .cursor_position()
        .unwrap_or(Point::new(600.0, 360.0));
    spawn_image_pin(
        shared,
        settings_hwnd,
        img,
        (cursor.x - 100.0).round() as i32,
        (cursor.y - 100.0).round() as i32,
        true,
    );
}

fn launch_selection_toolbar(shared: Rc<RefCell<SharedAppState>>, settings_hwnd: HWND) {
    let text = get_clipboard_text()
        .ok()
        .flatten()
        .unwrap_or_default()
        .trim()
        .to_string();
    if text.is_empty() {
        show_toast(
            &shared,
            settings_hwnd,
            "剪贴板为空，先复制文本再按 Ctrl+Alt+S",
        );
        return;
    }
    let anchor = Win32WindowManager
        .cursor_position()
        .unwrap_or(Point::new(700.0, 400.0));
    let prev_sel = shared.borrow_mut().active_selection.take();
    drop(prev_sel);

    let done_shared = Rc::clone(&shared);
    if let Ok(win) = SelectionToolbarDelegate::spawn(
        text,
        anchor,
        Box::new(move |res| {
            if let Ok(mut s) = done_shared.try_borrow_mut() {
                s.gc_selection = true;
            }
            match res {
                SelectionToolbarResult::Dismissed => {}
                SelectionToolbarResult::Copied => {
                    show_toast(&done_shared, settings_hwnd, "划词工具栏: 已复制文本");
                }
                SelectionToolbarResult::Searched => {
                    show_toast(&done_shared, settings_hwnd, "划词工具栏: 已在浏览器搜索");
                }
                SelectionToolbarResult::ShowQr(t) => {
                    spawn_qr_popup(Rc::clone(&done_shared), settings_hwnd, &t);
                }
                SelectionToolbarResult::Base64Copied => {
                    show_toast(&done_shared, settings_hwnd, "划词工具栏: Base64 已复制");
                }
            }
            schedule_gc(settings_hwnd);
        }),
    ) {
        shared.borrow_mut().active_selection = Some(win);
    }
}

fn open_quick_fill_picker(shared: Rc<RefCell<SharedAppState>>, settings_hwnd: HWND) {
    let text_opt = get_clipboard_text().ok().flatten();
    let clip_seq = clipboard_sequence_number();
    let Some(text) = text_opt else {
        show_toast(&shared, settings_hwnd, "剪贴板当前不是纯文本，无法快速填入");
        return;
    };
    if text.trim().is_empty() {
        show_toast(&shared, settings_hwnd, "剪贴板为空，无法快速填入");
        return;
    }

    // Take previous picker out of `shared` and drop it OUTSIDE the borrow so window destroy
    // callbacks cannot re-enter `shared.borrow_mut()`, and before enumerating windows so
    // `GetForegroundWindow()` reflects the user's app.
    let (prev_picker, dark_mode, default_mode, fallback_to_paste, bg_tx) = {
        let mut s = shared.borrow_mut();
        s.hook_flags.quick_fill_hwnd.store(0, Ordering::Release);
        (
            s.active_quick_fill.take(),
            s.config.dark_mode,
            s.config.quick_fill.default_mode,
            s.config.quick_fill.fallback_to_paste,
            s.bg_tx.clone(),
        )
    };
    drop(prev_picker);

    let apps = enumerate_target_apps();
    if apps.is_empty() {
        show_toast(&shared, settings_hwnd, "未检测到已打开的桌面应用");
        return;
    }

    let anchor = Win32WindowManager
        .cursor_position()
        .unwrap_or(Point::new(700.0, 400.0));
    let hwnd_raw = settings_hwnd.0 as isize;
    let done_shared = Rc::clone(&shared);

    let (clip_preview, clip_char_count) = QuickFillPickerDelegate::build_preview(&text);
    if let Ok(win) = QuickFillPickerDelegate::spawn(
        dark_mode,
        clip_preview,
        clip_char_count,
        apps,
        default_mode,
        anchor,
        Box::new(move |res| {
            if let Ok(mut s) = done_shared.try_borrow_mut() {
                s.hook_flags.quick_fill_hwnd.store(0, Ordering::Release);
                s.gc_quick_fill = true;
            }
            if let QuickFillPickerResult::Selected { target, mode } = res {
                let app_label = target.display_app_label();
                let req = QuickFillRequest {
                    hwnd: target.hwnd,
                    pid: target.pid,
                    app_label,
                    text,
                    clip_seq,
                    mode,
                    fallback_to_paste,
                };
                execute_quick_fill_async(req, move |outcome| {
                    let msg = match outcome {
                        QuickFillOutcome::SilentSuccess { app_label } => {
                            format!("已静默填入 {app_label}")
                        }
                        QuickFillOutcome::PastedSuccess {
                            app_label,
                            fallback: Some(QuickFillFallbackReason::Minimized),
                        } => format!("已还原 {app_label} 并粘贴"),
                        QuickFillOutcome::PastedSuccess {
                            app_label,
                            fallback: Some(QuickFillFallbackReason::HasExistingText),
                        } => format!("已切前台安全粘贴到 {app_label}（避免覆盖原内容）"),
                        QuickFillOutcome::PastedSuccess {
                            app_label,
                            fallback: Some(QuickFillFallbackReason::Unsupported),
                        } => format!("{app_label} 不支持后台写入，已切前台粘贴"),
                        QuickFillOutcome::PastedSuccess {
                            app_label,
                            fallback: None,
                        } => format!("已切前台粘贴到 {app_label}"),
                        QuickFillOutcome::ElevatedDenied { app_label } => {
                            format!("{app_label} 权限更高，请以管理员身份运行 Aitiy")
                        }
                        QuickFillOutcome::WindowClosed { app_label } => {
                            format!("{app_label} 窗口已关闭")
                        }
                        QuickFillOutcome::Failed { app_label, reason } => {
                            format!("填入 {app_label} 失败: {reason}")
                        }
                    };
                    send_bg_completion(&bg_tx, hwnd_raw, BgCompletion::Toast(msg));
                });
            }
            schedule_gc(settings_hwnd);
        }),
    ) {
        let mut s = shared.borrow_mut();
        s.gc_quick_fill = false;
        s.hook_flags
            .quick_fill_hwnd
            .store(win.hwnd().0 as isize, Ordering::Release);
        s.active_quick_fill = Some(win);
    }
}

struct AppLuaHost {
    shared: Rc<RefCell<SharedAppState>>,
    settings_hwnd: HWND,
}

impl LuaHost for AppLuaHost {
    fn notify(&mut self, msg: &str) {
        show_toast(&self.shared, self.settings_hwnd, format!("[Lua] {msg}"));
    }
    fn show_qrcode(&mut self, text: &str) {
        spawn_qr_popup(Rc::clone(&self.shared), self.settings_hwnd, text);
    }
    fn clipboard_get_text(&mut self) -> Option<String> {
        get_clipboard_text().ok().flatten()
    }
    fn clipboard_set_text(&mut self, text: &str) {
        let _ = set_clipboard_text(text);
    }
    fn shell_open(&mut self, target: &str) {
        shell_open(target);
    }
    fn window_minimize(&mut self) {
        let _ = Win32ActionExecutor.minimize_foreground_window();
    }
    fn window_toggle_maximized(&mut self) {
        let _ = Win32ActionExecutor.toggle_maximize_foreground_window();
    }
    fn window_toggle_topmost(&mut self) {
        let _ = Win32ActionExecutor.toggle_topmost_foreground_window();
    }
    fn window_close(&mut self) {
        let _ = Win32ActionExecutor.close_foreground_window();
    }
    fn app_toggle_paused(&mut self) {
        let mut s = self.shared.borrow_mut();
        s.config.paused = !s.config.paused;
        if s.config.paused {
            s.abort_active_gesture(self.settings_hwnd);
        }
        s.sync_hook_flags();
        s.update_tray_tooltip();
        s.save_config();
    }
}

struct GestureOverlayDelegate {
    shared: Rc<RefCell<SharedAppState>>,
}

impl WindowDelegate for GestureOverlayDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, dpi_scale: f32) {
        canvas.clear(Color::TRANSPARENT);

        let state = self.shared.borrow();
        if !state.recognizer.is_triggered() {
            return;
        }

        let origin = state.virtual_rect.origin();
        let pts: Vec<Point> = state
            .recognizer
            .points()
            .iter()
            .map(|p| Point::new((p.x - origin.x) / dpi_scale, (p.y - origin.y) / dpi_scale))
            .collect();

        if pts.len() >= 2 {
            let trail_color = Color::from_hex(state.config.gesture.trail_color_hex);
            let width = state.config.gesture.trail_width.max(1.5);
            canvas.draw_polyline(&pts, trail_color.with_alpha(0.32), width * 2.8);
            canvas.draw_polyline(&pts, trail_color, width);
            if let Some(&last) = pts.last() {
                canvas.fill_circle(last, width * 1.4, Color::WHITE);
            }
        }

        if state.config.gesture.show_hud {
            let arrows = state.recognizer.arrow_display();
            if !arrows.is_empty() {
                let matched = state.recognizer.match_binding(&state.config.gesture.bindings);
                let hud_text = match matched {
                    Some(b) => format!("{arrows}   {}", b.label),
                    None => format!("{arrows}   (未绑定动作)"),
                };
                let hud_style = TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 18.0,
                    weight: FontWeight::SemiBold,
                    color: Color::WHITE,
                    align: TextAlign::Center,
                    outline: Some(TextOutline {
                        color: Color::rgba(0.0, 0.0, 0.0, 0.7),
                        width: 1.0,
                    }),
                    ..Default::default()
                };
                let measured = canvas.measure_text(&hud_text, 640.0, &hud_style).width;
                let pill_w = (measured + 52.0).clamp(260.0, (size.width - 40.0).max(260.0));
                let pill_h = 54.0;
                let pill = Rect::new(
                    (size.width - pill_w) * 0.5,
                    (size.height - pill_h) * 0.5 - 40.0,
                    pill_w,
                    pill_h,
                );
                canvas.fill_rounded_rect(
                    pill,
                    CornerRadius::uniform(14.0),
                    Color::from_hex(0x0F172A).with_alpha(0.86),
                );
                canvas.stroke_rounded_rect(
                    pill,
                    CornerRadius::uniform(14.0),
                    Color::from_hex(state.config.gesture.trail_color_hex).with_alpha(0.85),
                    1.5,
                );
                canvas.draw_text(&hud_text, pill, &hud_style);
            }
        }
    }

    fn on_event(&mut self, _event: &Event, _size: Size, _ctx: &mut EventCtx) -> EventResponse {
        EventResponse::IGNORED
    }
}

const KEY_ECHO_W: u32 = 580;
const KEY_ECHO_H: u32 = 72;

fn keyecho_window_pos(work_area: Rect, dpi_scale: f32, pos: KeyEchoPosition) -> (i32, i32) {
    let ke_phys_w = (KEY_ECHO_W as f32) * dpi_scale;
    let ke_phys_h = (KEY_ECHO_H as f32) * dpi_scale;
    let margin_x = 24.0 * dpi_scale;
    let margin_y = 36.0 * dpi_scale;
    let min_x = work_area.x + 8.0;
    let max_x = (work_area.right() - ke_phys_w - 8.0).max(min_x);
    let ke_x = match pos {
        KeyEchoPosition::BottomLeft => (work_area.x + margin_x).clamp(min_x, max_x),
        KeyEchoPosition::BottomCenter => {
            (work_area.x + (work_area.width - ke_phys_w) * 0.5).clamp(min_x, max_x)
        }
        KeyEchoPosition::BottomRight => (work_area.right() - ke_phys_w - margin_x).clamp(min_x, max_x),
    };
    let ke_y = (work_area.bottom() - ke_phys_h - margin_y).max(work_area.y + 8.0);
    (ke_x.round() as i32, ke_y.round() as i32)
}

fn reposition_keyecho_window(win: &Win32Window, pos: KeyEchoPosition) {
    let work_area = Win32WindowManager
        .primary_work_area()
        .unwrap_or_else(|_| Rect::new(0.0, 0.0, 1920.0, 1080.0));
    let win_dpi = unsafe { GetDpiForWindow(win.hwnd()) };
    let dpi = if win_dpi != 0 {
        win_dpi
    } else {
        unsafe { GetDpiForSystem() }
    };
    let dpi_scale = if dpi == 0 {
        1.0
    } else {
        (dpi as f32 / 96.0).clamp(1.0, 3.0)
    };
    let (ke_x, ke_y) = keyecho_window_pos(work_area, dpi_scale, pos);
    let ke_phys_w = ((KEY_ECHO_W as f32) * dpi_scale).round() as i32;
    let ke_phys_h = ((KEY_ECHO_H as f32) * dpi_scale).round() as i32;
    unsafe {
        let _ = SetWindowPos(
            win.hwnd(),
            None,
            ke_x,
            ke_y,
            ke_phys_w,
            ke_phys_h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

struct KeyEchoOverlayDelegate {
    shared: Rc<RefCell<SharedAppState>>,
    settings_hwnd: Rc<RefCell<HWND>>,
}

impl WindowDelegate for KeyEchoOverlayDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, _dpi_scale: f32) {
        canvas.clear(Color::TRANSPARENT);

        let now = Instant::now();
        let (items, position) = {
            let s = self.shared.borrow();
            (s.key_echo.visible_items(now), s.config.key_echo_position)
        };
        if items.is_empty() {
            return;
        }

        let style_base = TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 16.0,
            weight: FontWeight::SemiBold,
            color: Color::WHITE,
            align: TextAlign::Center,
            outline: Some(TextOutline {
                color: Color::rgba(0.0, 0.0, 0.0, 0.8),
                width: 1.2,
            }),
            ..Default::default()
        };

        let gap = 10.0;
        let pad_x = 18.0;
        let pill_h = 46.0;

        let widths: Vec<f32> = items
            .iter()
            .map(|(text, _)| {
                let m = canvas.measure_text(text, 340.0, &style_base);
                (m.width + pad_x * 2.0).max(58.0)
            })
            .collect();
        let max_w = (size.width - 16.0).max(58.0);
        let mut start = 0usize;
        let mut total_w: f32 =
            widths.iter().sum::<f32>() + gap * (items.len().saturating_sub(1) as f32);
        while start + 1 < items.len() && total_w > max_w {
            total_w -= widths[start] + gap;
            start += 1;
        }
        let visible_items = &items[start..];
        let visible_widths = &widths[start..];
        let mut x = match position {
            KeyEchoPosition::BottomLeft => 8.0,
            KeyEchoPosition::BottomCenter => ((size.width - total_w) * 0.5).max(8.0),
            KeyEchoPosition::BottomRight => (size.width - total_w - 8.0).max(8.0),
        };
        let y = (size.height - pill_h) * 0.5;

        for ((text, alpha), w) in visible_items.iter().zip(visible_widths.iter()) {
            let rect = Rect::new(x, y, *w, pill_h);
            canvas.fill_rounded_rect(
                rect,
                CornerRadius::uniform(12.0),
                Color::from_hex(0x0F172A).with_alpha(0.86 * alpha),
            );
            canvas.stroke_rounded_rect(
                rect,
                CornerRadius::uniform(12.0),
                Color::from_hex(0x38BDF8).with_alpha(0.75 * alpha),
                1.4,
            );
            let mut st = style_base.clone();
            st.color = Color::WHITE.with_alpha(*alpha);
            if let Some(ref mut out) = st.outline {
                out.color = out.color.with_alpha(0.8 * alpha);
            }
            canvas.draw_text(text, rect, &st);
            x += *w + gap;
        }
    }

    fn on_event(&mut self, _event: &Event, _size: Size, _ctx: &mut EventCtx) -> EventResponse {
        EventResponse::IGNORED
    }

    fn on_timer(&mut self, hwnd: HWND, timer_id: usize) -> bool {
        if timer_id != TIMER_KEY_ECHO {
            return false;
        }
        let (alive, needs_repaint) = self
            .shared
            .borrow_mut()
            .key_echo
            .tick_with_change(Instant::now());
        if !alive {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_KEY_ECHO);
            }
            let sh = *self.settings_hwnd.borrow();
            if let Ok(mut s) = self.shared.try_borrow_mut() {
                s.pending_tasks.push_back(AsyncUiTask::HideKeyEcho);
            }
            post_app_msg(sh, WM_AITIY_DRAIN_TASKS);
            return false;
        }
        needs_repaint
    }
}

/// Logical size of the cursor-centered FindMouse spotlight window (~0.8 MB VRAM vs 32-64 MB full-screen).
const FIND_MOUSE_BOX_LOGICAL: u32 = 320;

/// Moves and sizes the local FindMouse spotlight window for the destination monitor's DPI
/// so its center tracks `cursor` accurately even across mixed-DPI multi-monitor setups.
fn reposition_find_mouse_win(win: &Win32Window, cursor: Point) {
    let hwnd = win.hwnd();
    if hwnd.0.is_null() {
        return;
    }
    let scale = unsafe {
        let hmon = MonitorFromPoint(
            POINT {
                x: cursor.x.round() as i32,
                y: cursor.y.round() as i32,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        let mut dpi_x = 0u32;
        let mut dpi_y = 0u32;
        if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok() && dpi_x > 0 {
            dpi_x as f32 / 96.0
        } else {
            let dpi = GetDpiForWindow(hwnd);
            if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 }
        }
    };
    let side = (FIND_MOUSE_BOX_LOGICAL as f32 * scale).round().max(1.0) as i32;
    let x = cursor.x.round() as i32 - side / 2;
    let y = cursor.y.round() as i32 - side / 2;
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            x,
            y,
            side,
            side,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

struct FindMouseOverlayDelegate {
    shared: Rc<RefCell<SharedAppState>>,
    settings_hwnd: Rc<RefCell<HWND>>,
}

impl WindowDelegate for FindMouseOverlayDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, _dpi_scale: f32) {
        canvas.clear(Color::TRANSPARENT);

        let now = Instant::now();
        let progress_opt = self.shared.borrow_mut().find_mouse.progress(now);

        let Some((_cursor, p)) = progress_opt else {
            return;
        };

        let center = Point::new(size.width * 0.5, size.height * 0.5);

        let ease = 1.0 - (1.0 - p).powi(3);
        let fade = if p < 0.7 {
            1.0
        } else {
            ((1.0 - p) / 0.3).clamp(0.0, 1.0)
        };

        let outer_r = 24.0 + ease * 115.0;
        let inner_r = 92.0 - ease * 64.0;
        let accent = Color::from_hex(0x38BDF8);

        canvas.fill_circle(center, inner_r.max(18.0), accent.with_alpha(0.14 * fade));
        canvas.stroke_circle(center, outer_r, accent.with_alpha(0.65 * fade), 3.5);
        canvas.stroke_circle(
            center,
            inner_r.max(18.0),
            Color::WHITE.with_alpha(0.92 * fade),
            2.6,
        );
        let tick = 10.0;
        let gap = 6.0;
        let c = Color::from_hex(0xFACC15).with_alpha(0.95 * fade);
        canvas.draw_line(
            Point::new(center.x - gap - tick, center.y),
            Point::new(center.x - gap, center.y),
            c,
            2.0,
        );
        canvas.draw_line(
            Point::new(center.x + gap, center.y),
            Point::new(center.x + gap + tick, center.y),
            c,
            2.0,
        );
        canvas.draw_line(
            Point::new(center.x, center.y - gap - tick),
            Point::new(center.x, center.y - gap),
            c,
            2.0,
        );
        canvas.draw_line(
            Point::new(center.x, center.y + gap),
            Point::new(center.x, center.y + gap + tick),
            c,
            2.0,
        );
    }

    fn on_event(&mut self, _event: &Event, _size: Size, _ctx: &mut EventCtx) -> EventResponse {
        EventResponse::IGNORED
    }

    fn on_dpi_changed(&mut self, _hwnd: HWND, dpi_scale: f32, suggested: RECT) -> Option<RECT> {
        let side = (FIND_MOUSE_BOX_LOGICAL as f32 * dpi_scale).round().max(1.0) as i32;
        if let Ok(mut s) = self.shared.try_borrow_mut() {
            if let Some((cursor, _)) = s.find_mouse.progress(Instant::now()) {
                let left = cursor.x.round() as i32 - side / 2;
                let top = cursor.y.round() as i32 - side / 2;
                return Some(RECT {
                    left,
                    top,
                    right: left + side,
                    bottom: top + side,
                });
            }
        }
        Some(RECT {
            left: suggested.left,
            top: suggested.top,
            right: suggested.left + side,
            bottom: suggested.top + side,
        })
    }

    fn on_timer(&mut self, hwnd: HWND, timer_id: usize) -> bool {
        if timer_id != TIMER_FIND_MOUSE {
            return false;
        }
        let active = self
            .shared
            .borrow_mut()
            .find_mouse
            .progress(Instant::now())
            .is_some();
        if !active {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_FIND_MOUSE);
            }
            let sh = *self.settings_hwnd.borrow();
            if let Ok(mut s) = self.shared.try_borrow_mut() {
                s.hook_flags.find_mouse_active.store(false, Ordering::Release);
                s.pending_tasks.push_back(AsyncUiTask::HideFindMouse);
            }
            post_app_msg(sh, WM_AITIY_DRAIN_TASKS);
            return false;
        }
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RightTab {
    Gestures,
    History,
    Rack,
    Monitor,
    Ruler,
}

struct MonitorTabRects {
    btn_toggle: Rect,
    btn_layout: Rect,
    metric_pills: [Rect; 6],
    cards: [Rect; 4],
    opts: [Rect; 4],
}

fn build_monitor_tab_rects(area: Rect) -> MonitorTabRects {
    let x = area.x + 20.0;
    let w = area.width - 40.0;
    let hero_y = area.y + 60.0;
    let btn_toggle = Rect::new(x, hero_y, (w - 156.0).max(200.0), 40.0);
    let btn_layout = Rect::new(btn_toggle.right() + 12.0, hero_y, 144.0, 40.0);

    // 6-pill customizable metric visibility bar
    let pill_y = hero_y + 52.0;
    let pill_h = 30.0;
    let label_w = 88.0;
    let pill_gap = 8.0;
    let pills_x = x + label_w;
    let pill_w = ((w - label_w - pill_gap * 5.0) / 6.0).max(60.0);
    let metric_pills = [
        Rect::new(pills_x, pill_y, pill_w, pill_h),
        Rect::new(pills_x + (pill_w + pill_gap), pill_y, pill_w, pill_h),
        Rect::new(pills_x + (pill_w + pill_gap) * 2.0, pill_y, pill_w, pill_h),
        Rect::new(pills_x + (pill_w + pill_gap) * 3.0, pill_y, pill_w, pill_h),
        Rect::new(pills_x + (pill_w + pill_gap) * 4.0, pill_y, pill_w, pill_h),
        Rect::new(pills_x + (pill_w + pill_gap) * 5.0, pill_y, pill_w, pill_h),
    ];

    let grid_y = pill_y + pill_h + 12.0;
    let gap = 12.0;
    let cw = (w - gap) * 0.5;
    let ch = 196.0;
    let cards = [
        Rect::new(x, grid_y, cw, ch),
        Rect::new(x + cw + gap, grid_y, cw, ch),
        Rect::new(x, grid_y + ch + gap, cw, ch),
        Rect::new(x + cw + gap, grid_y + ch + gap, cw, ch),
    ];

    let opt_y = grid_y + ch * 2.0 + gap + 14.0;
    let opt_gap = 12.0;
    let ow = (w - opt_gap * 3.0) / 4.0;
    let oh = 54.0;
    let opts = [
        Rect::new(x, opt_y, ow, oh),
        Rect::new(x + ow + opt_gap, opt_y, ow, oh),
        Rect::new(x + (ow + opt_gap) * 2.0, opt_y, ow, oh),
        Rect::new(x + (ow + opt_gap) * 3.0, opt_y, ow, oh),
    ];

    MonitorTabRects {
        btn_toggle,
        btn_layout,
        metric_pills,
        cards,
        opts,
    }
}

fn paint_chart_backdrop(
    canvas: &mut D2DCanvas<'_>,
    chart_r: Rect,
    chart_bg: Color,
    grid_col: Color,
    top_label: &str,
    legend_right: &str,
    text_muted: Color,
) {
    canvas.fill_rounded_rect(chart_r, CornerRadius::uniform(7.0), chart_bg);
    let mid_y = chart_r.y + chart_r.height * 0.5;
    canvas.draw_line(
        Point::new(chart_r.x + 6.0, mid_y),
        Point::new(chart_r.right() - 6.0, mid_y),
        grid_col,
        0.8,
    );
    canvas.draw_text(
        top_label,
        Rect::new(chart_r.x + 6.0, chart_r.y + 3.0, 90.0, 14.0),
        &TextStyle {
            font_family: "Consolas".into(),
            font_size: 9.2,
            color: text_muted.with_alpha(0.75),
            ..Default::default()
        },
    );
    if !legend_right.is_empty() {
        canvas.draw_text(
            legend_right,
            Rect::new(chart_r.right() - 140.0, chart_r.y + 3.0, 134.0, 14.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 9.2,
                color: text_muted.with_alpha(0.80),
                align: TextAlign::Trailing,
                ..Default::default()
            },
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_monitor_settings(
    canvas: &mut D2DCanvas<'_>,
    area: Rect,
    st: &MonitorSharedState,
    cursor_pos: Option<Point>,
    dark: bool,
    row_bg: Color,
    border: Color,
    text_primary: Color,
    text_muted: Color,
) {
    let mr = build_monitor_tab_rects(area);
    let t = ThemeTokens::for_mode(dark);
    let snap = &st.latest;

    // 1. Hero Toggle + Layout Switch Row
    let tog_hov = cursor_pos.is_some_and(|p| mr.btn_toggle.contains(p));
    canvas.fill_rounded_rect(
        mr.btn_toggle,
        CornerRadius::uniform(ThemeRadii::CONTROL),
        if st.config.enabled {
            if tog_hov {
                Color::from_hex(0x047857)
            } else {
                Color::from_hex(0x059669)
            }
        } else if tog_hov {
            t.accent_fill_hover
        } else {
            t.accent_fill
        },
    );
    canvas.draw_text(
        if st.config.enabled {
            "悬浮硬件监控运行中 · 点击隐藏 (Ctrl+Alt+M)"
        } else {
            "立即显示桌面硬件监控悬浮窗 (Ctrl+Alt+M)"
        },
        mr.btn_toggle,
        &TextStyle {
            font_family: ThemeFonts::UI.into(),
            font_size: TypeScale::BODY,
            weight: FontWeight::Regular,
            color: Color::WHITE,
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    let lay_hov = cursor_pos.is_some_and(|p| mr.btn_layout.contains(p));
    canvas.fill_rounded_rect(
        mr.btn_layout,
        CornerRadius::uniform(ThemeRadii::CONTROL),
        if lay_hov { t.accent_tint } else { row_bg },
    );
    canvas.stroke_rounded_rect(
        mr.btn_layout,
        CornerRadius::uniform(ThemeRadii::CONTROL),
        t.accent_border,
        1.0,
    );
    canvas.draw_text(
        if st.config.compact_mode {
            "切换：精致仪表卡"
        } else {
            "切换：紧凑悬浮条"
        },
        mr.btn_layout,
        &TextStyle {
            font_family: ThemeFonts::UI.into(),
            font_size: TypeScale::LABEL,
            weight: FontWeight::Regular,
            color: t.accent_text,
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    // 1.5. Customizable display metrics toggle pills
    canvas.draw_text(
        "显示指标",
        Rect::new(area.x + 20.0, mr.metric_pills[0].y, 82.0, mr.metric_pills[0].height),
        &TextStyle {
            font_family: ThemeFonts::UI.into(),
            font_size: TypeScale::LABEL,
            weight: FontWeight::Regular,
            color: text_muted,
            ..Default::default()
        },
    );
    let metric_meta = [
        ("CPU 利用率", st.config.show_cpu_usage),
        ("内存", st.config.show_ram),
        ("显存", st.config.show_vram),
        ("网速", st.config.show_net),
        ("CPU 温度", st.config.show_cpu_temp),
        ("GPU 温度", st.config.show_gpu_temp),
    ];
    for (idx, (label, on)) in metric_meta.iter().enumerate() {
        let pr = mr.metric_pills[idx];
        let hov = cursor_pos.is_some_and(|p| pr.contains(p));
        let fill = if *on {
            if hov { t.accent_fill_hover } else { t.accent_fill }
        } else if hov {
            t.accent_tint
        } else {
            row_bg
        };
        let stroke = if *on || hov { t.accent_border } else { border };
        canvas.fill_rounded_rect(pr, CornerRadius::uniform(ThemeRadii::CONTROL), fill);
        canvas.stroke_rounded_rect(pr, CornerRadius::uniform(ThemeRadii::CONTROL), stroke, 0.9);
        canvas.draw_text(
            label,
            pr,
            &TextStyle {
                font_family: ThemeFonts::UI.into(),
                font_size: TypeScale::LABEL,
                weight: if *on {
                    FontWeight::SemiBold
                } else {
                    FontWeight::Regular
                },
                color: if *on { Color::WHITE } else { text_muted },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    let chart_bg = if dark {
        Color::from_hex(0x020617).with_alpha(0.55)
    } else {
        Color::from_hex(0xE2E8F0).with_alpha(0.65)
    };

    // Card 0: RAM Usage + Sparkline
    {
        let rc = mr.cards[0];
        let col = load_color(snap.ram_usage_pct);
        canvas.fill_rounded_rect(rc, CornerRadius::uniform(11.0), row_bg);
        canvas.stroke_rounded_rect(rc, CornerRadius::uniform(11.0), border.with_alpha(0.65), 1.0);
        canvas.draw_text(
            "内存占用 (RAM)",
            Rect::new(rc.x + 14.0, rc.y + 10.0, 150.0, 20.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 12.0,
                weight: FontWeight::Regular,
                color: text_muted,
                ..Default::default()
            },
        );
        canvas.draw_text(
            &if snap.ram_total_bytes > 0 {
                format_gb_pair(snap.ram_used_bytes, snap.ram_total_bytes)
            } else {
                "--".into()
            },
            Rect::new(rc.right() - 146.0, rc.y + 9.0, 132.0, 24.0),
            &TextStyle {
                font_family: "Consolas".into(),
                font_size: 15.5,
                weight: FontWeight::Regular,
                color: col,
                align: TextAlign::Trailing,
                ..Default::default()
            },
        );
        canvas.draw_text(
            &format!("使用 / 总计  ·  当前占用率 {:.1}%", snap.ram_usage_pct),
            Rect::new(rc.x + 14.0, rc.y + 34.0, rc.width - 28.0, 18.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 10.8,
                color: text_primary,
                ..Default::default()
            },
        );
        let chart_r = Rect::new(rc.x + 12.0, rc.y + 60.0, rc.width - 24.0, rc.height - 72.0);
        paint_chart_backdrop(
            canvas,
            chart_r,
            chart_bg,
            border.with_alpha(0.35),
            "100%",
            "60s 内存趋势",
            text_muted,
        );
        paint_sparkline(canvas, chart_r.inset(zui_core::EdgeInsets::all(6.0)), &st.history_ram, 100.0, col);
    }

    // Card 1: GPU VRAM Usage + Sparkline
    {
        let rc = mr.cards[1];
        let col = if snap.vram_usage_pct >= 85.0 {
            Color::from_hex(0xEF4444)
        } else if snap.vram_usage_pct >= 70.0 {
            Color::from_hex(0xF59E0B)
        } else {
            Color::from_hex(0xA855F7)
        };
        canvas.fill_rounded_rect(rc, CornerRadius::uniform(11.0), row_bg);
        canvas.stroke_rounded_rect(rc, CornerRadius::uniform(11.0), border.with_alpha(0.65), 1.0);
        canvas.draw_text(
            "显存占用 (VRAM)",
            Rect::new(rc.x + 14.0, rc.y + 10.0, 150.0, 20.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 12.0,
                weight: FontWeight::Regular,
                color: text_muted,
                ..Default::default()
            },
        );
        canvas.draw_text(
            &if snap.vram_total_bytes > 0 {
                format_gb_pair(snap.vram_used_bytes, snap.vram_total_bytes)
            } else {
                "--".into()
            },
            Rect::new(rc.right() - 146.0, rc.y + 9.0, 132.0, 24.0),
            &TextStyle {
                font_family: "Consolas".into(),
                font_size: 15.5,
                weight: FontWeight::Regular,
                color: col,
                align: TextAlign::Trailing,
                ..Default::default()
            },
        );
        let gpu_line = if snap.vram_total_bytes > 0 {
            format!(
                "{} · 占用率 {:.1}%",
                if snap.gpu_name.is_empty() {
                    "GPU"
                } else {
                    &snap.gpu_name
                },
                snap.vram_usage_pct
            )
        } else {
            "未检测到独立显存传感器".into()
        };
        canvas.draw_text(
            &gpu_line,
            Rect::new(rc.x + 14.0, rc.y + 34.0, rc.width - 28.0, 18.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 10.8,
                color: text_primary,
                ..Default::default()
            },
        );
        let chart_r = Rect::new(rc.x + 12.0, rc.y + 60.0, rc.width - 24.0, rc.height - 72.0);
        paint_chart_backdrop(
            canvas,
            chart_r,
            chart_bg,
            border.with_alpha(0.35),
            "100%",
            "60s 显存趋势",
            text_muted,
        );
        paint_sparkline(canvas, chart_r.inset(zui_core::EdgeInsets::all(6.0)), &st.history_vram, 100.0, col);
    }

    // Card 2: Network Download & Upload Speed + Dual Sparkline
    {
        let rc = mr.cards[2];
        canvas.fill_rounded_rect(rc, CornerRadius::uniform(11.0), row_bg);
        canvas.stroke_rounded_rect(rc, CornerRadius::uniform(11.0), border.with_alpha(0.65), 1.0);
        canvas.draw_text(
            "网络实时速度",
            Rect::new(rc.x + 14.0, rc.y + 10.0, 150.0, 20.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 12.0,
                weight: FontWeight::Regular,
                color: text_muted,
                ..Default::default()
            },
        );
        canvas.draw_text(
            &format!("↓ 下载  {}", format_net_speed(snap.net_down_bps)),
            Rect::new(rc.x + 14.0, rc.y + 34.0, rc.width * 0.5, 20.0),
            &TextStyle {
                font_family: "Consolas".into(),
                font_size: 12.2,
                weight: FontWeight::Regular,
                color: Color::from_hex(0x10B981),
                ..Default::default()
            },
        );
        canvas.draw_text(
            &format!("↑ 上传  {}", format_net_speed(snap.net_up_bps)),
            Rect::new(rc.x + rc.width * 0.48, rc.y + 34.0, rc.width * 0.5 - 12.0, 20.0),
            &TextStyle {
                font_family: "Consolas".into(),
                font_size: 12.2,
                weight: FontWeight::Regular,
                color: Color::from_hex(0x38BDF8),
                align: TextAlign::Trailing,
                ..Default::default()
            },
        );
        let chart_r = Rect::new(rc.x + 12.0, rc.y + 60.0, rc.width - 24.0, rc.height - 72.0);
        let max_net = st
            .history_down_kbs
            .iter()
            .chain(st.history_up_kbs.iter())
            .copied()
            .fold(64.0_f32, f32::max);
        paint_chart_backdrop(
            canvas,
            chart_r,
            chart_bg,
            border.with_alpha(0.35),
            &format_net_speed(max_net as f64 * 1024.0),
            "绿:下载  蓝:上传",
            text_muted,
        );
        paint_sparkline(
            canvas,
            chart_r.inset(zui_core::EdgeInsets::all(6.0)),
            &st.history_down_kbs,
            max_net,
            Color::from_hex(0x10B981),
        );
        paint_sparkline(
            canvas,
            chart_r.inset(zui_core::EdgeInsets::all(6.0)),
            &st.history_up_kbs,
            max_net,
            Color::from_hex(0x38BDF8),
        );
    }

    // Card 3: CPU Utilization & CPU/GPU Temperatures + Sparklines
    {
        let rc = mr.cards[3];
        let cpu_load_col = load_color(snap.cpu_usage_pct);
        let cpu_col = temp_color(snap.cpu_temp_c);
        let gpu_col = temp_color(snap.gpu_temp_c);
        canvas.fill_rounded_rect(rc, CornerRadius::uniform(11.0), row_bg);
        canvas.stroke_rounded_rect(rc, CornerRadius::uniform(11.0), border.with_alpha(0.65), 1.0);
        canvas.draw_text(
            "CPU 利用率 & 温度",
            Rect::new(rc.x + 14.0, rc.y + 10.0, 150.0, 20.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 12.0,
                weight: FontWeight::Regular,
                color: text_muted,
                ..Default::default()
            },
        );
        canvas.draw_text(
            &format!("CPU {:.1}%", snap.cpu_usage_pct),
            Rect::new(rc.right() - 146.0, rc.y + 9.0, 132.0, 24.0),
            &TextStyle {
                font_family: "Consolas".into(),
                font_size: 15.5,
                weight: FontWeight::Regular,
                color: cpu_load_col,
                align: TextAlign::Trailing,
                ..Default::default()
            },
        );
        let cpu_tag = if snap.cpu_temp_source.is_empty() {
            format!("CPU 温度 {}", format_temp_short(snap.cpu_temp_c))
        } else {
            format!(
                "CPU {} ({})",
                format_temp_short(snap.cpu_temp_c),
                snap.cpu_temp_source
            )
        };
        let gpu_tag = match snap.gpu_usage_pct {
            Some(u) => format!("GPU {} ({u:.0}%)", format_temp_short(snap.gpu_temp_c)),
            None => format!("GPU {}", format_temp_short(snap.gpu_temp_c)),
        };
        canvas.draw_text(
            &cpu_tag,
            Rect::new(rc.x + 14.0, rc.y + 34.0, rc.width * 0.52, 20.0),
            &TextStyle {
                font_family: "Consolas".into(),
                font_size: 12.0,
                weight: FontWeight::Regular,
                color: cpu_col,
                ..Default::default()
            },
        );
        canvas.draw_text(
            &gpu_tag,
            Rect::new(rc.x + rc.width * 0.50, rc.y + 34.0, rc.width * 0.50 - 12.0, 20.0),
            &TextStyle {
                font_family: "Consolas".into(),
                font_size: 12.0,
                weight: FontWeight::Regular,
                color: gpu_col,
                align: TextAlign::Trailing,
                ..Default::default()
            },
        );
        let chart_r = Rect::new(rc.x + 12.0, rc.y + 60.0, rc.width - 24.0, rc.height - 72.0);
        paint_chart_backdrop(
            canvas,
            chart_r,
            chart_bg,
            border.with_alpha(0.35),
            "100% / °C",
            "蓝:CPU%  橙:CPU°C  青:GPU°C",
            text_muted,
        );
        paint_sparkline(
            canvas,
            chart_r.inset(zui_core::EdgeInsets::all(6.0)),
            &st.history_cpu_usage,
            100.0,
            Color::from_hex(0x2563EB),
        );
        paint_sparkline(
            canvas,
            chart_r.inset(zui_core::EdgeInsets::all(6.0)),
            &st.history_cpu_temp,
            105.0,
            Color::from_hex(0xF59E0B),
        );
        paint_sparkline(
            canvas,
            chart_r.inset(zui_core::EdgeInsets::all(6.0)),
            &st.history_gpu_temp,
            105.0,
            Color::from_hex(0x38BDF8),
        );
    }

    // Bottom 4 quick option cards: Click-through, Exclude from capture, Opacity, Reset Position
    let op_label = format!("透明度 {:.0}%", st.config.opacity * 100.0);
    let opts_meta: [(&str, &str, bool); 4] = [
        (
            "鼠标穿透",
            if st.config.click_through { "已开启" } else { "关闭 · 可拖拽" },
            st.config.click_through,
        ),
        (
            "截图隐藏",
            if st.config.exclude_from_capture { "截屏不入画" } else { "截屏时可见" },
            st.config.exclude_from_capture,
        ),
        (
            &op_label,
            "点击或滚轮调节",
            false,
        ),
        (
            "重置位置",
            "归位至右下角",
            false,
        ),
    ];
    for (i, (title, sub, active)) in opts_meta.iter().enumerate() {
        let rc = mr.opts[i];
        let hov = cursor_pos.is_some_and(|p| rc.contains(p));
        canvas.fill_rounded_rect(rc, CornerRadius::uniform(9.0), row_bg);
        canvas.stroke_rounded_rect(
            rc,
            CornerRadius::uniform(9.0),
            if hov {
                t.accent_border
            } else if *active && i < 2 {
                t.status_ok_dot.with_alpha(0.6)
            } else {
                border.with_alpha(0.6)
            },
            1.0,
        );
        canvas.draw_text(
            title,
            Rect::new(rc.x + 12.0, rc.y + 9.0, rc.width - 24.0, 18.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 12.0,
                weight: FontWeight::Regular,
                color: text_primary,
                ..Default::default()
            },
        );
        canvas.draw_text(
            sub,
            Rect::new(rc.x + 12.0, rc.y + 29.0, rc.width - 24.0, 16.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 10.2,
                color: if *active && i < 2 {
                    t.status_ok_text
                } else {
                    text_muted
                },
                ..Default::default()
            },
        );
    }
}

struct RackTabRects {
    btn_toggle: Rect,
    btn_clear: Rect,
    toggles: [Rect; 4],
    themes: [Rect; 4],
    sizes: [Rect; 3],
    modes: [Rect; 3],
}

fn build_rack_tab_rects(area: Rect) -> RackTabRects {
    let x = area.x + 20.0;
    let w = area.width - 40.0;

    let hero_y = area.y + 60.0;
    let btn_toggle = Rect::new(x, hero_y, (w - 130.0).max(200.0), 40.0);
    let btn_clear = Rect::new(btn_toggle.right() + 12.0, hero_y, 118.0, 40.0);

    let tg_y = hero_y + 56.0;
    let tg_gap = 12.0;
    let tg_w = (w - tg_gap) * 0.5;
    let tg_h = 50.0;
    let toggles = [
        Rect::new(x, tg_y, tg_w, tg_h),
        Rect::new(x + tg_w + tg_gap, tg_y, tg_w, tg_h),
        Rect::new(x, tg_y + tg_h + 12.0, tg_w, tg_h),
        Rect::new(x + tg_w + tg_gap, tg_y + tg_h + 12.0, tg_w, tg_h),
    ];

    let th_y = tg_y + tg_h * 2.0 + 12.0 + 42.0;
    let th_gap = 12.0;
    let th_w = (w - th_gap * 3.0) / 4.0;
    let th_h = 92.0;
    let themes = [
        Rect::new(x, th_y, th_w, th_h),
        Rect::new(x + (th_w + th_gap), th_y, th_w, th_h),
        Rect::new(x + (th_w + th_gap) * 2.0, th_y, th_w, th_h),
        Rect::new(x + (th_w + th_gap) * 3.0, th_y, th_w, th_h),
    ];

    let sz_y = th_y + th_h + 40.0;
    let sz_gap = 12.0;
    let sz_w = (w - sz_gap * 2.0) / 3.0;
    let sz_h = 38.0;
    let sizes = [
        Rect::new(x, sz_y, sz_w, sz_h),
        Rect::new(x + sz_w + sz_gap, sz_y, sz_w, sz_h),
        Rect::new(x + (sz_w + sz_gap) * 2.0, sz_y, sz_w, sz_h),
    ];

    let md_y = sz_y + sz_h + 40.0;
    let modes = [
        Rect::new(x, md_y, sz_w, sz_h),
        Rect::new(x + sz_w + sz_gap, md_y, sz_w, sz_h),
        Rect::new(x + (sz_w + sz_gap) * 2.0, md_y, sz_w, sz_h),
    ];

    RackTabRects {
        btn_toggle,
        btn_clear,
        toggles,
        themes,
        sizes,
        modes,
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_rack_settings(
    canvas: &mut D2DCanvas<'_>,
    area: Rect,
    cfg: &aitiy_config::RackConfig,
    expanded: bool,
    item_count: usize,
    cursor_pos: Option<Point>,
    dark: bool,
    row_bg: Color,
    border: Color,
    text_primary: Color,
    text_muted: Color,
) {
    let rr = build_rack_tab_rects(area);
    let accent = Color::from_hex(0x0284C7);
    let accent_hi = Color::from_hex(0x38BDF8);

    // 1. Hero action row: Toggle Rack + Clear Rack
    let tog_hov = cursor_pos.is_some_and(|p| rr.btn_toggle.contains(p));
    canvas.fill_rounded_rect(
        rr.btn_toggle,
        CornerRadius::uniform(10.0),
        if tog_hov {
            Color::from_hex(0x0369A1)
        } else {
            accent
        },
    );
    canvas.draw_text(
        &format!(
            "{}悬浮晾衣架 (Ctrl+Alt+R)  ·  当前挂有 {} 张卡片",
            if expanded { "收起" } else { "立即展开" },
            item_count
        ),
        rr.btn_toggle,
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 13.0,
            weight: FontWeight::Regular,
            color: Color::WHITE,
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    let clr_hov = cursor_pos.is_some_and(|p| rr.btn_clear.contains(p));
    canvas.fill_rounded_rect(
        rr.btn_clear,
        CornerRadius::uniform(10.0),
        if clr_hov {
            Color::from_hex(0xDC2626)
        } else {
            Color::from_hex(0xEF4444).with_alpha(if dark { 0.24 } else { 0.14 })
        },
    );
    canvas.stroke_rounded_rect(
        rr.btn_clear,
        CornerRadius::uniform(10.0),
        Color::from_hex(0xEF4444).with_alpha(0.55),
        1.0,
    );
    canvas.draw_text(
        "清空绳上卡片",
        rr.btn_clear,
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 12.0,
            weight: FontWeight::Regular,
            color: if clr_hov {
                Color::WHITE
            } else {
                Color::from_hex(0xEF4444)
            },
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    // 2. 2x2 Switch cards
    let toggle_items = [
        ("启用悬浮晾衣架", "按住 Ctrl + 鼠标移至屏幕顶部或热键呼出", cfg.enabled),
        ("截图完成后自动上绳", "截图 / 长图 / 贴图自动夹上晾衣绳", cfg.auto_capture),
        ("显示左侧信封", "点击信封快速写彩色便利贴上绳", !cfg.hide_envelope),
        ("显示右侧收纳篮", "点击收纳篮打开历史与剪贴板画廊", !cfg.hide_basket),
    ];
    for (idx, (title, sub, on)) in toggle_items.iter().enumerate() {
        let rc = rr.toggles[idx];
        let hov = cursor_pos.is_some_and(|p| rc.contains(p));
        canvas.fill_rounded_rect(rc, CornerRadius::uniform(9.0), row_bg);
        canvas.stroke_rounded_rect(
            rc,
            CornerRadius::uniform(9.0),
            if hov { accent_hi } else { border.with_alpha(0.6) },
            1.0,
        );
        canvas.draw_text(
            title,
            Rect::new(rc.x + 14.0, rc.y + 8.0, rc.width - 68.0, 18.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 12.2,
                weight: FontWeight::Regular,
                color: text_primary,
                ..Default::default()
            },
        );
        canvas.draw_text(
            sub,
            Rect::new(rc.x + 14.0, rc.y + 27.0, rc.width - 68.0, 16.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 10.2,
                color: text_muted,
                ..Default::default()
            },
        );
        let pill = Rect::new(rc.right() - 48.0, rc.y + 15.0, 36.0, 20.0);
        canvas.fill_rounded_rect(
            pill,
            CornerRadius::uniform(10.0),
            if *on {
                Color::from_hex(0x10B981)
            } else {
                Color::from_hex(0x64748B).with_alpha(0.55)
            },
        );
        let kx = if *on { pill.right() - 10.0 } else { pill.x + 10.0 };
        canvas.fill_circle(Point::new(kx, pill.y + 10.0), 7.5, Color::WHITE);
    }

    // 3. 4 Curated Material Themes with live miniature clothesline swatches
    canvas.draw_text(
        "外观主题 (4 套精选材质配色)",
        Rect::new(area.x + 20.0, rr.themes[0].y - 24.0, 320.0, 18.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.8,
            weight: FontWeight::Regular,
            color: text_muted,
            ..Default::default()
        },
    );
    let themes_meta: [(&str, &str, u32, u32, u32, u32); 4] = [
        ("银灰", "金属丝网", 0xE2E8F0, 0xAEB8C4, 0xF7F1E8, 0x94A3B8),
        ("奶白", "温润奶油", 0xFAF7F2, 0xE8E1D5, 0xFBF8F3, 0xEFE9DF),
        ("木棉", "暖木藤编", 0xF5EFE6, 0xD6B083, 0xECD4B4, 0xDDA96F),
        ("深沉", "暗夜磨砂", 0x1E293B, 0x64748B, 0x475569, 0x374151),
    ];
    for (i, (name, desc, bg_hex, rope_hex, card_hex, bsk_hex)) in themes_meta.iter().enumerate() {
        let rc = rr.themes[i];
        let active = cfg.theme == i as u8;
        let hov = cursor_pos.is_some_and(|p| rc.contains(p));
        canvas.fill_rounded_rect(rc, CornerRadius::uniform(10.0), row_bg);
        canvas.stroke_rounded_rect(
            rc,
            CornerRadius::uniform(10.0),
            if active {
                accent_hi
            } else if hov {
                accent_hi.with_alpha(0.55)
            } else {
                border.with_alpha(0.6)
            },
            if active { 1.6 } else { 1.0 },
        );
        // Miniature clothesline preview banner
        let prev = Rect::new(rc.x + 8.0, rc.y + 8.0, rc.width - 16.0, 38.0);
        canvas.fill_rounded_rect(prev, CornerRadius::uniform(6.0), Color::from_hex(*bg_hex));
        canvas.draw_line(
            Point::new(prev.x + 4.0, prev.y + 10.0),
            Point::new(prev.right() - 4.0, prev.y + 10.0),
            Color::from_hex(*rope_hex),
            2.2,
        );
        // Mini envelope + card + basket
        canvas.fill_rounded_rect(
            Rect::new(prev.x + 8.0, prev.y + 13.0, 16.0, 16.0),
            CornerRadius::uniform(2.0),
            Color::from_hex(*card_hex),
        );
        canvas.fill_rounded_rect(
            Rect::new(prev.x + prev.width * 0.5 - 12.0, prev.y + 12.0, 24.0, 18.0),
            CornerRadius::uniform(2.5),
            Color::from_hex(*card_hex),
        );
        canvas.fill_rounded_rect(
            Rect::new(prev.right() - 24.0, prev.y + 13.0, 16.0, 16.0),
            CornerRadius::uniform(3.0),
            Color::from_hex(*bsk_hex),
        );
        canvas.draw_text(
            name,
            Rect::new(rc.x + 8.0, rc.y + 51.0, rc.width - 16.0, 17.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 12.2,
                weight: FontWeight::Regular,
                color: if active { accent_hi } else { text_primary },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        canvas.draw_text(
            desc,
            Rect::new(rc.x + 8.0, rc.y + 68.0, rc.width - 16.0, 15.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 10.0,
                color: text_muted,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    // 4. Size selector
    canvas.draw_text(
        "晾衣架尺寸",
        Rect::new(area.x + 20.0, rr.sizes[0].y - 23.0, 200.0, 18.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.8,
            weight: FontWeight::Regular,
            color: text_muted,
            ..Default::default()
        },
    );
    for (i, lbl) in ["小 (80%)", "中 (100% 推荐)", "大 (118%)"].iter().enumerate() {
        let rc = rr.sizes[i];
        let active = cfg.size == i as u8;
        let hov = cursor_pos.is_some_and(|p| rc.contains(p));
        canvas.fill_rounded_rect(
            rc,
            CornerRadius::uniform(8.0),
            if active {
                accent
            } else if hov {
                accent.with_alpha(0.18)
            } else {
                row_bg
            },
        );
        canvas.stroke_rounded_rect(
            rc,
            CornerRadius::uniform(8.0),
            if active { accent_hi } else { border.with_alpha(0.6) },
            1.0,
        );
        canvas.draw_text(
            lbl,
            rc,
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 12.0,
                weight: FontWeight::Regular,
                color: if active { Color::WHITE } else { text_primary },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    // 5. Display mode selector
    canvas.draw_text(
        "呼出与显示方式",
        Rect::new(area.x + 20.0, rr.modes[0].y - 23.0, 240.0, 18.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.8,
            weight: FontWeight::Regular,
            color: text_muted,
            ..Default::default()
        },
    );
    for (i, lbl) in [
        "按住 Ctrl + 屏幕顶部触发",
        "常驻屏幕顶部显示",
        "仅快捷键 Ctrl+Alt+R",
    ]
    .iter()
    .enumerate()
    {
        let rc = rr.modes[i];
        let active = cfg.display_mode == i as u8;
        let hov = cursor_pos.is_some_and(|p| rc.contains(p));
        canvas.fill_rounded_rect(
            rc,
            CornerRadius::uniform(8.0),
            if active {
                accent
            } else if hov {
                accent.with_alpha(0.18)
            } else {
                row_bg
            },
        );
        canvas.stroke_rounded_rect(
            rc,
            CornerRadius::uniform(8.0),
            if active { accent_hi } else { border.with_alpha(0.6) },
            1.0,
        );
        canvas.draw_text(
            lbl,
            rc,
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 11.6,
                weight: FontWeight::Regular,
                color: if active { Color::WHITE } else { text_primary },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    // 6. Compact interaction guide footer
    let foot = Rect::new(
        area.x + 20.0,
        rr.modes[0].bottom() + 20.0,
        area.width - 40.0,
        (area.bottom() - rr.modes[0].bottom() - 40.0).max(58.0),
    );
    canvas.fill_rounded_rect(foot, CornerRadius::uniform(9.0), row_bg);
    canvas.stroke_rounded_rect(foot, CornerRadius::uniform(9.0), border.with_alpha(0.55), 1.0);
    canvas.draw_text(
        "交互说明：  单击卡片即刻复制并弹出「复制成功」  ·  双击截图置顶贴图 / 双击便签编辑\n横向拖拽卡片让位排序  ·  向下拖出晾衣绳直接贴图  ·  滚轮横向滚动  ·  右键更多批量取下与主题切换",
        Rect::new(foot.x + 14.0, foot.y + 12.0, foot.width - 28.0, foot.height - 18.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.2,
            color: text_muted,
            top_aligned: true,
            ..Default::default()
        },
    );
}

struct SettingsWindowDelegate {
    shared: Rc<RefCell<SharedAppState>>,
    hook_rx: mpsc::Receiver<HookInputMessage>,
    bg_rx: mpsc::Receiver<BgCompletion>,
    gesture_win: Rc<Win32Window>,
    keyecho_win: Rc<Win32Window>,
    find_mouse_win: Rc<Win32Window>,
    self_hwnd: Rc<RefCell<HWND>>,
    right_tab: RightTab,
    drawer_open: bool,
    drawer_progress: f32,
    ui_anim_timer_armed: bool,
    ui_anim_last_tick: Instant,
    kbd_focus: Option<usize>,
    clear_confirm_until: Option<Instant>,
    /// `(seq_before_first_copy, remaining_polls)` waiting for the source app to commit clipboard data.
    pending_double_copy: Option<(u32, u8)>,
    gesture_tab: GestureTabState,
    last_caret_phase: bool,
    caret_timer_armed: bool,
    last_title_mon_summary: String,
    data_dir_size_bytes: Option<u64>,
    idle_trimmed: bool,
    last_hover_sig: u64,
    cached_history_key: Option<(u64, u64, HistoryCategory, bool)>,
    cached_history_items: Vec<UnifiedItem>,
    history_category: HistoryCategory,
    history_only_pinned: bool,
    history_page: usize,
    cursor_pos: Option<Point>,
    sw_gesture: Switch,
    sw_keyecho: Switch,
    sw_findmouse: Switch,
    sw_paused: Switch,
    sw_autostart: Switch,
    btn_screenshot: Button,
    btn_lua_demo: Button,
    btn_remote_host: Button,
    btn_test_find: Button,
    btn_theme: Button,
    btn_quit: Button,
    btn_min: Button,
    btn_close: Button,
}

impl SettingsWindowDelegate {
    #[allow(clippy::too_many_arguments)]
    fn new(
        shared: Rc<RefCell<SharedAppState>>,
        hook_rx: mpsc::Receiver<HookInputMessage>,
        bg_rx: mpsc::Receiver<BgCompletion>,
        gesture_win: Rc<Win32Window>,
        keyecho_win: Rc<Win32Window>,
        find_mouse_win: Rc<Win32Window>,
        self_hwnd: Rc<RefCell<HWND>>,
    ) -> Self {
        let (gesture_on, keyecho_on, findmouse_on, paused) = {
            let s = shared.borrow();
            (
                s.config.gesture.enabled,
                s.config.key_echo_enabled,
                s.config.find_mouse_enabled,
                s.config.paused,
            )
        };
        let accent = Color::from_hex(0x2563EB);
        let amber = Color::from_hex(0xD97706);
        let muted = Color::from_hex(0x475569);
        Self {
            shared,
            hook_rx,
            bg_rx,
            gesture_win,
            keyecho_win,
            find_mouse_win,
            self_hwnd,
            right_tab: RightTab::Gestures,
            drawer_open: false,
            drawer_progress: 0.0,
            ui_anim_timer_armed: false,
            ui_anim_last_tick: Instant::now(),
            kbd_focus: None,
            clear_confirm_until: None,
            pending_double_copy: None,
            gesture_tab: GestureTabState::new(),
            last_caret_phase: false,
            caret_timer_armed: false,
            last_title_mon_summary: String::new(),
            data_dir_size_bytes: None,
            idle_trimmed: false,
            last_hover_sig: 0,
            cached_history_key: None,
            cached_history_items: Vec::new(),
            history_category: HistoryCategory::All,
            history_only_pinned: false,
            history_page: 0,
            cursor_pos: None,
            sw_gesture: Switch::new(gesture_on, accent, muted),
            sw_keyecho: Switch::new(keyecho_on, accent, muted),
            sw_findmouse: Switch::new(findmouse_on, accent, muted),
            sw_paused: Switch::new(paused, amber, muted),
            sw_autostart: Switch::new(is_autostart_enabled(), accent, muted),
            btn_screenshot: Button::new(
                "屏幕截图",
                Color::from_hex(0x0F172A),
                Color::from_hex(0x1E293B),
                Color::WHITE,
            )
            .with_icon(IconKind::Camera)
            .with_icon_badge(Color::from_hex(0x2563EB))
            .with_subtitle("Ctrl+Alt+A")
            .with_radius(10.0),
            btn_lua_demo: Button::new(
                "Lua 脚本",
                Color::from_hex(0x0F172A),
                Color::from_hex(0x1E293B),
                Color::WHITE,
            )
            .with_icon(IconKind::Code)
            .with_icon_badge(Color::from_hex(0x475569))
            .with_subtitle("运行扩展")
            .with_radius(10.0),
            btn_remote_host: Button::new(
                "远程屏幕",
                Color::from_hex(0x0F172A),
                Color::from_hex(0x1E293B),
                Color::WHITE,
            )
            .with_icon(IconKind::ScreenShare)
            .with_icon_badge(Color::from_hex(0x2563EB))
            .with_subtitle("局域网共享")
            .with_radius(10.0),
            btn_test_find: Button::new(
                "查找鼠标",
                Color::from_hex(0x0F172A),
                Color::from_hex(0x1E293B),
                Color::WHITE,
            )
            .with_icon(IconKind::Spotlight)
            .with_icon_badge(Color::from_hex(0x475569))
            .with_subtitle("聚光灯高亮")
            .with_radius(10.0),
            btn_theme: Button::new(
                "深浅主题",
                Color::from_hex(0x1E293B),
                Color::from_hex(0x2563EB),
                Color::WHITE,
            )
            .with_icon(IconKind::Theme)
            .with_radius(9.0),
            btn_quit: Button::new(
                "退出程序",
                Color::from_hex(0x1E293B),
                Color::from_hex(0xDC2626),
                Color::WHITE,
            )
            .with_icon(IconKind::Power)
            .with_radius(9.0),
            btn_min: Button::new(
                "",
                Color::TRANSPARENT,
                Color::rgba(1.0, 1.0, 1.0, 0.12),
                Color::from_hex(0xCBD5E1),
            )
            .with_icon(IconKind::Minimize)
            .with_radius(7.0),
            btn_close: Button::new(
                "",
                Color::TRANSPARENT,
                Color::from_hex(0xEF4444),
                Color::from_hex(0xCBD5E1),
            )
            .with_icon(IconKind::Close)
            .with_radius(7.0),
        }
    }

    fn layout_rects(&self, size: Size) -> SettingsRects {
        let titlebar = Rect::new(0.0, 0.0, size.width, 54.0);
        // Every titlebar control shares the exact vertical centerline y = 27.0
        let btn_close = Rect::new(size.width - 48.0, 13.0, 32.0, 28.0);
        let btn_min = Rect::new(size.width - 86.0, 13.0, 32.0, 28.0);
        let title_mon_pill = Rect::new(btn_min.x - 318.0, 15.0, 304.0, 24.0);

        // Unified Desktop App Shell: 244 DIP Left Navigation Rail + Clean Right Workspace Canvas
        let sidebar_w = 244.0;
        let left_card = Rect::new(1.0, 1.0, sidebar_w, (size.height - 2.0).max(560.0));
        let right_card = Rect::new(
            left_card.right(),
            0.0,
            (size.width - left_card.right() - 1.0).max(320.0),
            (size.height - 28.0).max(540.0),
        );

        let inner_pad = 18.0;
        let btn_x = left_card.x + inner_pad;
        let btn_w = left_card.width - inner_pad * 2.0;

        // Single unmistakable Primary Hero CTA at the top of the rail
        let btn_screenshot = Rect::new(btn_x, 56.0, btn_w, 42.0);

        // Vertical 5-item Primary Navigation Rail (replaces cramped top horizontal segmented bar)
        let nav_x = left_card.x + 12.0;
        let nav_w = left_card.width - 24.0;
        let nav_h = 36.0;
        let nav_step = 40.0;
        let nav_y0 = 136.0;
        let tab_gestures = Rect::new(nav_x, nav_y0, nav_w, nav_h);
        let tab_rack = Rect::new(nav_x, nav_y0 + nav_step, nav_w, nav_h);
        let tab_monitor = Rect::new(nav_x, nav_y0 + nav_step * 2.0, nav_w, nav_h);
        let tab_ruler = Rect::new(nav_x, nav_y0 + nav_step * 3.0, nav_w, nav_h);
        let tab_history = Rect::new(nav_x, nav_y0 + nav_step * 4.0, nav_w, nav_h);

        // 4 compact single-line core service toggle rows (36px tall, 4px gap) — zero redundant subtitles
        let sw_w = 38.0;
        let sw_h = 20.0;
        let sw_x = left_card.right() - inner_pad - sw_w;
        let row_h = 36.0;
        let row_step = 40.0;
        let row_y0 = 382.0;
        let sw_rows = [
            Rect::new(nav_x, row_y0, nav_w, row_h),
            Rect::new(nav_x, row_y0 + row_step, nav_w, row_h),
            Rect::new(nav_x, row_y0 + row_step * 2.0, nav_w, row_h),
            Rect::new(nav_x, row_y0 + row_step * 3.0, nav_w, row_h),
        ];
        let sw_gesture = Rect::new(sw_x, sw_rows[0].y + 8.0, sw_w, sw_h);
        let sw_keyecho = Rect::new(sw_x, sw_rows[1].y + 8.0, sw_w, sw_h);
        let sw_findmouse = Rect::new(sw_x, sw_rows[2].y + 8.0, sw_w, sw_h);
        let sw_paused = Rect::new(sw_x, sw_rows[3].y + 8.0, sw_w, sw_h);

        // Bottom pinned utility controls: Drawer trigger + Theme/Quit footer
        let bottom_row_h = 34.0;
        let bottom_y = left_card.bottom() - bottom_row_h - 16.0;
        let quit_w = 68.0;
        let theme_w = btn_w - quit_w - 8.0;
        let btn_theme = Rect::new(btn_x, bottom_y, theme_w, bottom_row_h);
        let btn_quit = Rect::new(btn_x + theme_w + 8.0, bottom_y, quit_w, bottom_row_h);
        let btn_drawer_toggle = Rect::new(btn_x, bottom_y - 10.0 - 38.0, btn_w, 38.0);

        // Right-side Slide-Over Drawer for secondary preferences & extended tools (slides smoothly with drawer_progress)
        let drawer_w = 388.0;
        let dp = self.drawer_progress.clamp(0.0, 1.0);
        let drawer_ease = 1.0 - (1.0 - dp).powi(3);
        let drawer_slide_dx = (1.0 - drawer_ease) * drawer_w;
        let drawer_panel = Rect::new(
            size.width - drawer_w - 1.0 + drawer_slide_dx,
            1.0,
            drawer_w,
            (size.height - 2.0).max(560.0),
        );
        let dx = drawer_panel.x + 24.0;
        let dw = drawer_panel.width - 48.0;
        let btn_drawer_close = Rect::new(drawer_panel.right() - 24.0 - 28.0, 15.0, 28.0, 28.0);
        let drawer_repo_pill = Rect::new(btn_drawer_close.x - 10.0 - 88.0, 17.0, 88.0, 24.0);

        let drawer_pref_card = Rect::new(dx, 100.0, dw, 168.0);
        let autostart_row = Rect::new(dx + 6.0, 106.0, dw - 12.0, 48.0);
        let sw_autostart = Rect::new(dx + dw - 14.0 - 42.0, 119.0, 42.0, 22.0);

        let pill_gap = 8.0;
        let pill_w = (dw - 28.0 - pill_gap * 2.0) / 3.0;
        let keyecho_pos_pills = [
            Rect::new(dx + 14.0, 192.0, pill_w, 28.0),
            Rect::new(dx + 14.0 + pill_w + pill_gap, 192.0, pill_w, 28.0),
            Rect::new(dx + 14.0 + (pill_w + pill_gap) * 2.0, 192.0, pill_w, 28.0),
        ];
        let btn_scroll_key = Rect::new(dx + dw - 14.0 - 116.0, 235.0, 116.0, 26.0);

        let ocr_card = Rect::new(dx, 314.0, dw, 96.0);
        let ocr_mode_pills = [
            Rect::new(dx + 14.0, 326.0, pill_w, 28.0),
            Rect::new(dx + 14.0 + pill_w + pill_gap, 326.0, pill_w, 28.0),
            Rect::new(dx + 14.0 + (pill_w + pill_gap) * 2.0, 326.0, pill_w, 28.0),
        ];
        let btn_ocr_model = Rect::new(dx + dw - 14.0 - 96.0, 374.0, 96.0, 26.0);

        let tool_h = 48.0;
        let tool_gap = 10.0;
        let btn_test_find = Rect::new(dx, 448.0, dw, tool_h);
        let btn_remote_host = Rect::new(dx, 448.0 + tool_h + tool_gap, dw, tool_h);
        let btn_lua_demo = Rect::new(dx, 448.0 + (tool_h + tool_gap) * 2.0, dw, tool_h);

        // Section 4: Compact single-row Data Storage Directory card (click path = open; 2 icon buttons = pick / reset)
        let data_dir_card = Rect::new(dx, 648.0, dw, 48.0);
        let icon_sz = 28.0;
        let icon_y = data_dir_card.y + (data_dir_card.height - icon_sz) * 0.5;
        let btn_dir_reset = Rect::new(data_dir_card.right() - 10.0 - icon_sz, icon_y, icon_sz, icon_sz);
        let btn_dir_pick = Rect::new(btn_dir_reset.x - 6.0 - icon_sz, icon_y, icon_sz, icon_sz);
        let btn_dir_open = Rect::new(
            data_dir_card.x + 8.0,
            data_dir_card.y + 6.0,
            (btn_dir_pick.x - data_dir_card.x - 16.0).max(60.0),
            data_dir_card.height - 12.0,
        );

        SettingsRects {
            titlebar,
            drawer_repo_pill,
            title_mon_pill,
            btn_min,
            btn_close,
            left_card,
            right_card,
            sw_gesture,
            sw_keyecho,
            sw_findmouse,
            sw_paused,
            sw_rows,
            btn_screenshot,
            btn_drawer_toggle,
            btn_theme,
            btn_quit,
            drawer_panel,
            btn_drawer_close,
            drawer_pref_card,
            autostart_row,
            sw_autostart,
            keyecho_pos_pills,
            btn_scroll_key,
            ocr_card,
            ocr_mode_pills,
            btn_ocr_model,
            btn_test_find,
            btn_remote_host,
            btn_lua_demo,
            data_dir_card,
            btn_dir_pick,
            btn_dir_open,
            btn_dir_reset,
            tab_gestures,
            tab_history,
            tab_rack,
            tab_monitor,
            tab_ruler,
        }
    }

    /// Arms the 60 Hz `TIMER_UI_ANIM` ONLY while the Slide-Over Drawer or a `Switch` thumb
    /// is actively animating, and immediately kills it on settlement to preserve 0 Hz idle CPU.
    fn sync_ui_anim_timer(&mut self, hwnd: HWND) {
        if hwnd.0.is_null() {
            return;
        }
        let drawer_target = if self.drawer_open { 1.0 } else { 0.0 };
        let animating = (drawer_target - self.drawer_progress).abs() >= 0.005
            || self.sw_gesture.is_animating()
            || self.sw_keyecho.is_animating()
            || self.sw_findmouse.is_animating()
            || self.sw_paused.is_animating()
            || self.sw_autostart.is_animating();
        if animating && !self.ui_anim_timer_armed {
            self.ui_anim_timer_armed = true;
            self.ui_anim_last_tick = Instant::now();
            unsafe {
                let _ = SetTimer(Some(hwnd), TIMER_UI_ANIM, 16, None);
            }
        } else if !animating && self.ui_anim_timer_armed {
            self.ui_anim_timer_armed = false;
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_UI_ANIM);
            }
        }
    }

    /// Arms the 530 ms caret-blink timer ONLY while the Gesture Editor text input is actively focused,
    /// keeping Control Center at 0 Hz timer wakeups during normal idle display.
    fn sync_caret_timer(&mut self, hwnd: HWND) {
        if hwnd.0.is_null() {
            return;
        }
        let want = unsafe { IsWindowVisible(hwnd).as_bool() }
            && self.right_tab == RightTab::Gestures
            && self.gesture_tab.needs_caret_blink();
        if want != self.caret_timer_armed {
            self.caret_timer_armed = want;
            unsafe {
                if want {
                    let _ = SetTimer(Some(hwnd), TIMER_RACK_EDGE, 530, None);
                } else {
                    let _ = KillTimer(Some(hwnd), TIMER_RACK_EDGE);
                }
            }
        }
    }

    /// Migrates existing `history`, `clipboard`, and `rack` data to `new_dir` (or default when `None`),
    /// saves `config.json`, and hot-reloads all in-memory stores without restarting.
    fn apply_data_dir_change(&mut self, hwnd: HWND, new_dir: Option<PathBuf>) {
        let old_root = self.shared.borrow().config.resolved_data_dir();
        let target_root = new_dir
            .clone()
            .unwrap_or_else(AppConfig::default_data_dir);
        if old_root == target_root {
            show_toast(&self.shared, hwnd, "当前已是该存储目录");
            return;
        }
        if let Err(e) = std::fs::create_dir_all(&target_root) {
            show_toast(&self.shared, hwnd, format!("无法创建目录: {e}"));
            return;
        }
        let mut copied = 0usize;
        for sub in ["history", "clipboard", "rack"] {
            copied += migrate_data_subdir(&old_root.join(sub), &target_root.join(sub));
        }

        let rack_win_opt = {
            let mut s = self.shared.borrow_mut();
            s.config.data_dir = new_dir.map(|p| p.to_string_lossy().into_owned());
            s.save_config();
            s.history = HistoryStore::load_or_new(s.config.history_dir());
            s.clipboard_history = ClipboardHistoryStore::load_or_new(s.config.clipboard_dir());
            let new_rack_dir = s.config.rack_dir();
            s.rack_ctrl.borrow_mut().store = RackStore::load_or_new(new_rack_dir);
            s.rack_win.clone()
        };
        self.cached_history_key = None;
        self.cached_history_items.clear();
        self.history_page = 0;
        if let Some(rw) = rack_win_opt {
            rw.invalidate();
        }
        let msg = if copied > 0 {
            format!("存储目录已切换并迁移 {copied} 个文件: {}", target_root.display())
        } else {
            format!("存储目录已切换至: {}", target_root.display())
        };
        show_toast(&self.shared, hwnd, msg);
        self.refresh_data_dir_size(hwnd);
    }

    /// Computes total disk usage of `history`, `clipboard`, and `rack` in a background thread
    /// so opening the settings drawer never blocks the UI thread on NTFS metadata walks.
    fn refresh_data_dir_size(&mut self, hwnd: HWND) {
        self.data_dir_size_bytes = None;
        let (root, tx) = {
            let s = self.shared.borrow();
            (s.config.resolved_data_dir(), s.bg_tx.clone())
        };
        let hwnd_raw = hwnd.0 as isize;
        thread::spawn(move || {
            let mut total = 0u64;
            for sub in ["history", "clipboard", "rack"] {
                total = total.saturating_add(dir_total_bytes(&root.join(sub)));
            }
            send_bg_completion(&tx, hwnd_raw, BgCompletion::DataDirSize(total));
        });
    }

    /// Restores and brings the Control Center window to foreground while re-arming
    /// the edge-reveal timer and hardware monitor sampler gate.
    fn show_settings_window(&mut self, hwnd: HWND) {
        self.idle_trimmed = false;
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        self.sync_caret_timer(hwnd);
        let s = self.shared.borrow();
        s.sync_rack_edge_timer(hwnd);
        s.sync_monitor_sampler_gate(hwnd);
    }

    fn toggle_rack_and_sync(&self, hwnd: HWND) {
        let (ctrl, win_opt) = {
            let s = self.shared.borrow();
            (Rc::clone(&s.rack_ctrl), s.rack_win.clone())
        };
        if let Some(win) = win_opt {
            let now_enabled = {
                let mut rc = ctrl.borrow_mut();
                rc.toggle(&win);
                rc.config.enabled
            };
            let mut s = self.shared.borrow_mut();
            if s.config.rack.enabled != now_enabled {
                s.config.rack.enabled = now_enabled;
                s.mark_config_dirty(hwnd);
            }
            s.sync_rack_edge_timer(hwnd);
            drop(s);
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    fn drain_hook_messages(&mut self, hwnd: HWND) {
        self.shared
            .borrow()
            .hook_flags
            .notify_pending
            .store(false, Ordering::Release);

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum GestureOverlayOp {
            None,
            Show,
            Paint,
            Hide,
        }
        let mut gesture_op = GestureOverlayOp::None;
        let mut replay_rclicks: Vec<Point> = Vec::new();
        let mut actions_to_run: Vec<(Option<Point>, ActionId)> = Vec::new();
        let mut need_find_show = false;
        let mut need_find_paint = false;
        let mut need_keyecho_show = false;
        let mut need_settings_paint = false;
        let mut need_rack_expand = false;

        while let Ok(msg) = self.hook_rx.try_recv() {
            let mut s = self.shared.borrow_mut();
            match msg {
                HookInputMessage::RightDown(pt) => {
                    s.gesture_start_pt = Some(pt);
                    s.recognizer.begin(pt);
                }
                HookInputMessage::FindMouseTriggered(pt) => {
                    if s.config.find_mouse_enabled && !s.recognizer.is_active() {
                        s.find_mouse.trigger(pt, Instant::now());
                        s.hook_flags.find_mouse_active.store(true, Ordering::Release);
                        s.last_status = "晃动触发查找鼠标聚光灯".into();
                        need_find_show = true;
                    }
                }
                HookInputMessage::MouseMove(pt) => {
                    let now = Instant::now();
                    if s.config.find_mouse_enabled && !s.recognizer.is_active() && s.find_mouse.is_active() {
                        let _ = s.find_mouse.on_mouse_move(pt, now);
                        need_find_paint = true;
                    }
                    if s.recognizer.is_active() {
                        let was_triggered = s.recognizer.is_triggered();
                        let state = &mut *s;
                        if state.recognizer.push_point(pt, &state.config.gesture) {
                            if !was_triggered {
                                gesture_op = GestureOverlayOp::Show;
                            } else if gesture_op != GestureOverlayOp::Show {
                                gesture_op = GestureOverlayOp::Paint;
                            }
                        }
                    }
                }
                HookInputMessage::RightUp(pt) => {
                    if s.recognizer.is_active() {
                        let start_pt = s.gesture_start_pt.take().or(Some(pt));
                        let was_triggered = s.recognizer.finish();
                        let seq_empty = s.recognizer.sequence_code().is_empty();
                        if !was_triggered || seq_empty {
                            if was_triggered {
                                gesture_op = GestureOverlayOp::Hide;
                            }
                            replay_rclicks.push(pt);
                        } else {
                            gesture_op = GestureOverlayOp::Hide;
                            let matched = s
                                .recognizer
                                .match_binding(&s.config.gesture.bindings)
                                .cloned();
                            let arrows = s.recognizer.arrow_display();
                            if let Some(binding) = matched {
                                s.last_status = format!("执行 {arrows} → {}", binding.label);
                                actions_to_run.push((start_pt, binding.action));
                            } else {
                                s.last_status = format!("未绑定手势: {arrows}");
                            }
                            need_settings_paint = true;
                        }
                    }
                }
                HookInputMessage::KeyDown {
                    vk_code,
                    ctrl,
                    alt,
                    shift,
                    win,
                } => {
                    if let Some(label) = format_vk_label(vk_code, ctrl, alt, shift, win) {
                        s.key_echo.push_key(label, Instant::now());
                        need_keyecho_show = true;
                    }
                }
                HookInputMessage::ScrollKeyRebound(vk) => {
                    if vk != 0 {
                        let norm = normalize_toggle_vk(vk);
                        s.config.long_scroll_toggle_vk = norm;
                        s.save_config();
                        let name = format_vk_short_name(norm);
                        s.last_status = format!("长图启停热键已改为: {name}");
                        s.key_echo.push_key(format!("长图热键: {name}"), Instant::now());
                        need_keyecho_show = true;
                    } else {
                        s.last_status = "已取消修改长图启停热键".into();
                    }
                    need_settings_paint = true;
                }
                HookInputMessage::RackEdgeReveal => {
                    need_rack_expand = true;
                }
                HookInputMessage::DoubleCopy { seq_before } => {
                    let shwnd = *self.self_hwnd.borrow();
                    if !shwnd.0.is_null() {
                        // Up to 8 * 35ms = 280ms to accommodate delayed-render apps (Excel/RDP/large web pages)
                        self.pending_double_copy = Some((seq_before, 8));
                        unsafe {
                            let _ = SetTimer(Some(shwnd), TIMER_DOUBLE_COPY_POPUP, 35, None);
                        }
                    }
                }
            }
        }

        if need_rack_expand {
            let target = {
                let s = self.shared.borrow();
                let busy = s.screenshot_active
                    || s.active_long_screenshot.is_some()
                    || s.active_long_preview.is_some();
                if !s.config.paused
                    && s.config.rack.enabled
                    && s.config.rack.display_mode == 0
                    && !busy
                {
                    s.rack_win.clone().map(|w| (Rc::clone(&s.rack_ctrl), w))
                } else {
                    None
                }
            };
            if let Some((ctrl, win)) = target {
                let mut rc = ctrl.borrow_mut();
                if !rc.expanded {
                    rc.expand_now(&win);
                }
            }
        }

        // Execute all UI & OS actions cleanly OUTSIDE any `shared` borrow!
        match gesture_op {
            GestureOverlayOp::Hide => self.gesture_win.hide(),
            GestureOverlayOp::Show => {
                self.gesture_win.show();
                self.gesture_win.paint_now();
            }
            GestureOverlayOp::Paint => self.gesture_win.paint_now(),
            GestureOverlayOp::None => {}
        }
        for pt in replay_rclicks {
            replay_right_click_at(pt);
        }
        for (start_pt, act) in actions_to_run {
            match act {
                ActionId::OpenSettings => {
                    if self.right_tab == RightTab::History {
                        self.right_tab = RightTab::Gestures;
                    }
                    self.show_settings_window(hwnd);
                }
                ActionId::TogglePaused => {
                    let mut s = self.shared.borrow_mut();
                    s.config.paused = !s.config.paused;
                    if s.config.paused {
                        s.abort_active_gesture(hwnd);
                    }
                    s.sync_hook_flags();
                    s.sync_rack_edge_timer(hwnd);
                    s.update_tray_tooltip();
                    s.save_config();
                }
                ActionId::Screenshot => {
                    // Let DWM finish clearing the gesture overlay before freezing the screen
                    thread::sleep(Duration::from_millis(40));
                    launch_screenshot(Rc::clone(&self.shared), hwnd);
                }
                ActionId::ToggleRack => {
                    self.toggle_rack_and_sync(hwnd);
                }
                ActionId::ToggleMonitor => {
                    let mut s = self.shared.borrow_mut();
                    s.config.monitor.enabled = !s.config.monitor.enabled;
                    let cfg = s.config.monitor.clone();
                    s.monitor_state.borrow_mut().config = cfg.clone();
                    s.mark_config_dirty(hwnd);
                    s.sync_monitor_sampler_gate(hwnd);
                    if let Some(ref mwin) = s.monitor_win {
                        sync_monitor_window(mwin, &cfg);
                    }
                    need_settings_paint = true;
                }
                ActionId::ToggleRuler => {
                    let next = !self.shared.borrow().config.ruler.enabled;
                    set_ruler_enabled(&self.shared, hwnd, next);
                    need_settings_paint = true;
                }
                ActionId::OpenHistory => {
                    self.right_tab = RightTab::History;
                    self.history_category = HistoryCategory::All;
                    self.history_page = 0;
                    self.show_settings_window(hwnd);
                }
                ActionId::LaunchCommand { command } => {
                    let target = command.trim();
                    if !target.is_empty() {
                        shell_open(target);
                    }
                }
                other => {
                    if let Some(pt) = start_pt {
                        focus_window_at_point(pt.x as i32, pt.y as i32);
                    }
                    let _ = execute_action(&other, &Win32ActionExecutor);
                }
            }
        }
        if need_find_show {
            if let Some((cursor, _)) = self
                .shared
                .borrow_mut()
                .find_mouse
                .progress(Instant::now())
            {
                reposition_find_mouse_win(&self.find_mouse_win, cursor);
            }
            self.find_mouse_win.show();
            self.find_mouse_win.set_timer(TIMER_FIND_MOUSE, 16);
            self.find_mouse_win.paint_now();
        } else if need_find_paint {
            if let Some((cursor, _)) = self
                .shared
                .borrow_mut()
                .find_mouse
                .progress(Instant::now())
            {
                reposition_find_mouse_win(&self.find_mouse_win, cursor);
            }
            self.find_mouse_win.paint_now();
        }
        if need_keyecho_show {
            self.keyecho_win.show();
            self.keyecho_win.set_timer(TIMER_KEY_ECHO, 30);
            self.keyecho_win.paint_now();
        }
        if need_settings_paint {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }
}

/// Formats the Control Center title-bar hardware mini-pill string (shared between paint and dirty-check).
fn format_title_mon_pill(sn: &HardwareSnapshot, cfg: &aitiy_config::MonitorConfig) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(3);
    if cfg.show_cpu_usage {
        parts.push(format!("CPU {:.0}%", sn.cpu_usage_pct));
    }
    if cfg.show_ram {
        let ram_s = if sn.ram_total_bytes > 0 {
            format_gb_pair(sn.ram_used_bytes, sn.ram_total_bytes)
        } else {
            "--".into()
        };
        parts.push(format!("内存 {ram_s}"));
    }
    if cfg.show_vram && parts.len() < 3 {
        let vram_s = if sn.vram_total_bytes > 0 {
            format_gb_pair(sn.vram_used_bytes, sn.vram_total_bytes)
        } else {
            "--".into()
        };
        parts.push(format!("显存 {vram_s}"));
    }
    if cfg.show_net && parts.len() < 3 {
        parts.push(format!("↓{}", format_net_speed(sn.net_down_bps)));
    }
    if cfg.show_cpu_temp && parts.len() < 3 {
        parts.push(format!("CPU {}", format_temp_short(sn.cpu_temp_c)));
    }
    if cfg.show_gpu_temp && parts.len() < 3 {
        parts.push(format!("GPU {}", format_temp_short(sn.gpu_temp_c)));
    }
    if parts.is_empty() {
        format!("CPU {:.0}%", sn.cpu_usage_pct)
    } else {
        parts.join(" · ")
    }
}

/// Draws a crisp Direct2D vector folder icon (`with_plus = true` adds a small `+` badge for changing folder).
fn paint_folder_vector_icon(canvas: &mut D2DCanvas<'_>, r: Rect, color: Color, with_plus: bool) {
    let x = r.x;
    let y = r.y;
    let w = r.width;
    let h = r.height;
    // Folder body
    let body = Rect::new(x + 1.5, y + h * 0.28, w - 3.0, h * 0.56);
    canvas.stroke_rounded_rect(body, CornerRadius::uniform(2.2), color, 1.4);
    // Folder top tab
    canvas.draw_line(
        Point::new(x + 2.0, y + h * 0.28),
        Point::new(x + 3.2, y + h * 0.16),
        color,
        1.4,
    );
    canvas.draw_line(
        Point::new(x + 3.2, y + h * 0.16),
        Point::new(x + w * 0.44, y + h * 0.16),
        color,
        1.4,
    );
    canvas.draw_line(
        Point::new(x + w * 0.44, y + h * 0.16),
        Point::new(x + w * 0.54, y + h * 0.28),
        color,
        1.4,
    );
    if with_plus {
        let cx = x + w * 0.5;
        let cy = y + h * 0.56;
        let arm = 2.6;
        canvas.draw_line(Point::new(cx - arm, cy), Point::new(cx + arm, cy), color, 1.4);
        canvas.draw_line(Point::new(cx, cy - arm), Point::new(cx, cy + arm), color, 1.4);
    }
}

/// Draws a crisp Direct2D vector circular reset arrow (`↺`).
fn paint_reset_vector_icon(canvas: &mut D2DCanvas<'_>, r: Rect, color: Color) {
    let cx = r.x + r.width * 0.5;
    let cy = r.y + r.height * 0.5;
    let rad = (r.width.min(r.height) * 0.36).max(3.5);
    // Open counter-clockwise arc approximated by 10 smooth segments
    let mut pts = Vec::with_capacity(11);
    for i in 0..=10 {
        let t = i as f32 / 10.0;
        let ang = -2.35 + t * 4.85;
        pts.push(Point::new(cx + rad * ang.cos(), cy + rad * ang.sin()));
    }
    canvas.draw_polyline(&pts, color, 1.45);
    // Arrowhead at the start of the arc
    let tip = pts[0];
    canvas.draw_line(tip, Point::new(tip.x + 3.6, tip.y - 0.6), color, 1.45);
    canvas.draw_line(tip, Point::new(tip.x + 0.6, tip.y + 3.6), color, 1.45);
}

/// Recursively sums file sizes under `dir` (best-effort, skips unreadable entries).
fn dir_total_bytes(dir: &std::path::Path) -> u64 {
    let mut sum = 0u64;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_file() {
            sum = sum.saturating_add(meta.len());
        } else if meta.is_dir() {
            sum = sum.saturating_add(dir_total_bytes(&entry.path()));
        }
    }
    sum
}

/// Formats a byte count into a compact human-readable storage size label.
fn format_storage_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Copies files from `src` to `dst` without clobbering existing files in `dst`.
fn migrate_data_subdir(src: &std::path::Path, dst: &std::path::Path) -> usize {
    if !src.is_dir() {
        return 0;
    }
    if std::fs::create_dir_all(dst).is_err() {
        return 0;
    }
    let mut copied = 0usize;
    if let Ok(entries) = std::fs::read_dir(src) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let target = dst.join(entry.file_name());
            if !target.exists() && std::fs::copy(&path, &target).is_ok() {
                copied += 1;
            }
        }
    }
    copied
}

/// Truncates a long filesystem path in the middle safely on UTF-8 char boundaries.
fn truncate_middle_path(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars || max_chars < 10 {
        return s.to_string();
    }
    let head = max_chars / 2 - 2;
    let tail = max_chars - head - 3;
    let mut out = String::with_capacity(s.len());
    for &c in &chars[..head] {
        out.push(c);
    }
    out.push_str("...");
    for &c in &chars[chars.len() - tail..] {
        out.push(c);
    }
    out
}

struct SettingsRects {
    titlebar: Rect,
    drawer_repo_pill: Rect,
    title_mon_pill: Rect,
    btn_min: Rect,
    btn_close: Rect,
    left_card: Rect,
    right_card: Rect,
    sw_gesture: Rect,
    sw_keyecho: Rect,
    sw_findmouse: Rect,
    sw_paused: Rect,
    sw_rows: [Rect; 4],
    btn_screenshot: Rect,
    btn_drawer_toggle: Rect,
    btn_theme: Rect,
    btn_quit: Rect,
    drawer_panel: Rect,
    btn_drawer_close: Rect,
    drawer_pref_card: Rect,
    autostart_row: Rect,
    sw_autostart: Rect,
    keyecho_pos_pills: [Rect; 3],
    btn_scroll_key: Rect,
    ocr_card: Rect,
    ocr_mode_pills: [Rect; 3],
    btn_ocr_model: Rect,
    btn_test_find: Rect,
    btn_remote_host: Rect,
    btn_lua_demo: Rect,
    data_dir_card: Rect,
    btn_dir_pick: Rect,
    btn_dir_open: Rect,
    btn_dir_reset: Rect,
    tab_gestures: Rect,
    tab_history: Rect,
    tab_rack: Rect,
    tab_monitor: Rect,
    tab_ruler: Rect,
}

impl WindowDelegate for SettingsWindowDelegate {
    fn on_paint(&mut self, canvas: &mut D2DCanvas<'_>, size: Size, _dpi_scale: f32) {
        let r = self.layout_rects(size);
        let mut state = self.shared.borrow_mut();
        let dark = state.config.dark_mode;

        self.sw_gesture.checked = state.config.gesture.enabled;
        self.sw_keyecho.checked = state.config.key_echo_enabled;
        self.sw_findmouse.checked = state.config.find_mouse_enabled;
        self.sw_paused.checked = state.config.paused;

        canvas.clear(Color::TRANSPARENT);

        let t = ThemeTokens::for_mode(dark);
        let (bg, card_bg, row_bg, border, text_primary, text_muted) = (
            t.canvas,
            t.surface,
            t.surface_subtle,
            t.border,
            t.text_primary,
            t.text_muted,
        );
        let (accent_fill, accent_fill_hover, accent_text, accent_tint, accent_border) = (
            t.accent_fill,
            t.accent_fill_hover,
            t.accent_text,
            t.accent_tint,
            t.accent_border,
        );
        // Keep inactive switch tracks high-contrast in both light & dark modes
        for sw in [
            &mut self.sw_gesture,
            &mut self.sw_keyecho,
            &mut self.sw_findmouse,
            &mut self.sw_autostart,
        ] {
            sw.active_color = accent_fill;
            sw.inactive_color = t.border_strong;
        }
        self.sw_paused.inactive_color = t.border_strong;

        let window_rect = Rect::new(1.0, 1.0, size.width - 2.0, size.height - 2.0);
        // Clean right workspace surface as window base + subtly tinted full-height left navigation rail
        canvas.fill_rounded_rect(window_rect, CornerRadius::uniform(ThemeRadii::SURFACE), card_bg);
        canvas.fill_rounded_rect(
            r.left_card,
            CornerRadius::uniform(ThemeRadii::SURFACE),
            bg,
        );
        // Square off the inner seam on the right edge of the navigation rail
        canvas.fill_rect(
            Rect::new(
                r.left_card.right() - ThemeRadii::SURFACE,
                r.left_card.y,
                ThemeRadii::SURFACE,
                r.left_card.height,
            ),
            bg,
        );
        // Single crisp vertical separator between Navigation Rail and Workspace Canvas
        canvas.draw_line(
            Point::new(r.left_card.right(), 1.0),
            Point::new(r.left_card.right(), size.height - 1.0),
            border,
            1.0,
        );
        // Top workspace header hairline & bottom status bar hairline
        canvas.draw_line(
            Point::new(r.left_card.right(), 54.0),
            Point::new(size.width - 1.0, 54.0),
            border.with_alpha(0.65),
            1.0,
        );
        canvas.draw_line(
            Point::new(r.left_card.right(), size.height - 28.0),
            Point::new(size.width - 1.0, size.height - 28.0),
            border.with_alpha(0.65),
            1.0,
        );
        canvas.stroke_rounded_rect(window_rect, CornerRadius::uniform(ThemeRadii::SURFACE), border, 1.0);

        // Native vector Bean-RS brand emblem in the left rail top bar
        let logo_rect = Rect::new(18.0, 14.0, 26.0, 26.0);
        canvas.fill_rounded_rect(logo_rect, CornerRadius::uniform(ThemeRadii::CONTROL), accent_fill);
        canvas.stroke_rounded_rect(logo_rect, CornerRadius::uniform(ThemeRadii::CONTROL), accent_border, 1.0);
        canvas.draw_text(
            "B",
            logo_rect,
            &TextStyle {
                font_family: ThemeFonts::MONO.into(),
                font_size: TypeScale::TITLE,
                weight: FontWeight::SemiBold,
                color: Color::WHITE,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        let (status_dot, status_text_col) = if state.config.paused {
            (t.status_warn_dot, t.status_warn_text)
        } else {
            (t.status_ok_dot, t.status_ok_text)
        };

        canvas.draw_text(
            "Bean-RS",
            Rect::new(52.0, 11.0, 74.0, 32.0),
            &TextStyle {
                font_family: ThemeFonts::UI.into(),
                font_size: TypeScale::TITLE,
                weight: FontWeight::SemiBold,
                color: text_primary,
                ..Default::default()
            },
        );
        // Single accessible service state pill beside brand name (aligned on y = 27.0)
        let st_pill = Rect::new(130.0, 16.0, 56.0, 22.0);
        canvas.fill_rounded_rect(st_pill, CornerRadius::uniform(11.0), status_dot.with_alpha(0.15));
        canvas.stroke_rounded_rect(st_pill, CornerRadius::uniform(11.0), status_dot.with_alpha(0.45), 0.9);
        canvas.draw_text(
            if state.config.paused { "已暂停" } else { "运行中" },
            st_pill,
            &TextStyle {
                font_family: ThemeFonts::UI.into(),
                font_size: TypeScale::CAPTION,
                weight: FontWeight::SemiBold,
                color: status_text_col,
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        // Active workspace section title on the left of the workspace header bar (immediate orientation)
        let active_title = match self.right_tab {
            RightTab::Gestures => "手势配置",
            RightTab::Rack => "悬浮晾衣架",
            RightTab::Monitor => "硬件监控",
            RightTab::Ruler => "屏幕标尺",
            RightTab::History => "历史记录",
        };
        canvas.draw_text(
            active_title,
            Rect::new(r.left_card.right() + 20.0, 11.0, 180.0, 32.0),
            &TextStyle {
                font_family: ThemeFonts::UI.into(),
                font_size: TypeScale::TITLE,
                weight: FontWeight::SemiBold,
                color: text_primary,
                ..Default::default()
            },
        );

        // Clickable live hardware mini-pill in the title bar (jumps straight to 硬件监控 tab!)
        let mon_pill_hov = self.cursor_pos.is_some_and(|p| r.title_mon_pill.contains(p));
        let (mon_summary, mon_cpu_col) = {
            let ms = state.monitor_state.borrow();
            let sn = &ms.latest;
            (format_title_mon_pill(sn, &state.config.monitor), temp_color(sn.cpu_temp_c))
        };
        self.last_title_mon_summary.clone_from(&mon_summary);
        canvas.fill_rounded_rect(
            r.title_mon_pill,
            CornerRadius::uniform(13.0),
            if mon_pill_hov { accent_tint } else { row_bg },
        );
        canvas.stroke_rounded_rect(
            r.title_mon_pill,
            CornerRadius::uniform(13.0),
            if mon_pill_hov {
                accent_border
            } else {
                border.with_alpha(0.65)
            },
            1.0,
        );
        canvas.fill_circle(
            Point::new(
                r.title_mon_pill.x + 12.0,
                r.title_mon_pill.y + r.title_mon_pill.height * 0.5,
            ),
            3.2,
            mon_cpu_col,
        );
        canvas.draw_text(
            &mon_summary,
            Rect::new(
                r.title_mon_pill.x + 20.0,
                r.title_mon_pill.y,
                r.title_mon_pill.width - 28.0,
                r.title_mon_pill.height,
            ),
            &TextStyle {
                font_family: "Consolas".into(),
                font_size: 10.6,
                weight: FontWeight::Regular,
                color: text_primary,
                ..Default::default()
            },
        );
        self.btn_min.paint_at(canvas, r.btn_min);
        self.btn_close.paint_at(canvas, r.btn_close);

        // Sync light/dark theme colors onto action card buttons
        let (action_bg, action_hover, action_text, action_sub, sec_bg, win_icon_col) = if dark {
            (
                Color::from_hex(0x1A2333).with_alpha(0.75),
                Color::from_hex(0x243147),
                Color::from_hex(0xF1F5F9),
                Color::from_hex(0x94A3B8),
                Color::from_hex(0x1A2333).with_alpha(0.75),
                Color::from_hex(0x94A3B8),
            )
        } else {
            (
                Color::from_hex(0xF8FAFC),
                Color::from_hex(0xEEF2F7),
                Color::from_hex(0x0F172A),
                Color::from_hex(0x64748B),
                Color::from_hex(0xF1F5F9),
                Color::from_hex(0x64748B),
            )
        };
        for btn in [
            &mut self.btn_lua_demo,
            &mut self.btn_remote_host,
            &mut self.btn_test_find,
        ] {
            btn.bg = action_bg;
            btn.bg_hover = action_hover;
            btn.text_color = action_text;
            btn.subtitle_color = action_sub;
            btn.border_color = Some(border);
        }
        // Single unmistakable Primary Hero CTA (solid Morandi fill, passes Blur Test)
        self.btn_screenshot.subtitle = None;
        self.btn_screenshot.icon_badge_color = None;
        self.btn_screenshot.bg = accent_fill;
        self.btn_screenshot.bg_hover = accent_fill_hover;
        self.btn_screenshot.bg_pressed = accent_fill_hover;
        self.btn_screenshot.text_color = Color::WHITE;
        self.btn_screenshot.border_color = Some(accent_border);
        self.btn_screenshot.radius = ThemeRadii::CONTROL;

        self.btn_theme.bg = sec_bg;
        self.btn_theme.border_color = Some(border);
        self.btn_theme.text_color = if self.btn_theme.hovered { Color::WHITE } else { action_text };
        self.btn_theme.label = if dark { "浅色外观".into() } else { "深色外观".into() };
        self.btn_quit.bg = sec_bg;
        self.btn_quit.border_color = Some(border);
        self.btn_quit.text_color = if self.btn_quit.hovered { Color::WHITE } else { action_text };
        self.btn_quit.label = "退出".into();
        self.btn_min.text_color = win_icon_col;
        self.btn_close.text_color = if self.btn_close.hovered { Color::WHITE } else { win_icon_col };
        self.btn_remote_host.label = if state.remote_server.is_some() {
            "停止共享".into()
        } else {
            "远程屏幕".into()
        };

        let lx = r.left_card.x + 18.0;
        let lw = r.left_card.width - 36.0;

        // 1. Primary Hero CTA (clean centered icon + label, generous breathing room)
        self.btn_screenshot.paint_at(canvas, r.btn_screenshot);

        // 2. Primary Vertical Navigation Rail (replaces cramped top horizontal tab bar)
        canvas.draw_text(
            "工作区",
            Rect::new(lx, 114.0, lw, 16.0),
            &TextStyle {
                font_family: ThemeFonts::UI.into(),
                font_size: TypeScale::CAPTION,
                weight: FontWeight::Regular,
                color: text_muted,
                ..Default::default()
            },
        );
        let total_hist = state.history.len() + state.clipboard_history.len();
        let nav_items = [
            (
                r.tab_gestures,
                IconKind::PenTool,
                "手势",
                None,
                self.right_tab == RightTab::Gestures,
            ),
            (
                r.tab_rack,
                IconKind::Pin,
                "悬浮晾衣架",
                None,
                self.right_tab == RightTab::Rack,
            ),
            (
                r.tab_monitor,
                IconKind::Speed,
                "硬件监控",
                None,
                self.right_tab == RightTab::Monitor,
            ),
            (
                r.tab_ruler,
                IconKind::RectTool,
                "屏幕标尺",
                None,
                self.right_tab == RightTab::Ruler,
            ),
            (
                r.tab_history,
                IconKind::Copy,
                "历史记录",
                Some(total_hist),
                self.right_tab == RightTab::History,
            ),
        ];
        for (rect, icon, label, badge_count, active) in nav_items {
            let hovered = !self.drawer_open && self.cursor_pos.is_some_and(|p| rect.contains(p));
            if active {
                canvas.fill_rounded_rect(rect, CornerRadius::uniform(ThemeRadii::CONTROL), accent_fill);
                canvas.stroke_rounded_rect(rect, CornerRadius::uniform(ThemeRadii::CONTROL), accent_border, 0.9);
            } else if hovered {
                canvas.fill_rounded_rect(
                    rect,
                    CornerRadius::uniform(ThemeRadii::CONTROL),
                    border.with_alpha(0.32),
                );
            }
            let fg = if active { Color::WHITE } else { text_primary };
            let ic_col = if active { Color::WHITE } else { text_muted };
            zui_widgets::paint_icon(
                canvas,
                icon,
                Rect::new(rect.x + 12.0, rect.y + (rect.height - 15.0) * 0.5, 15.0, 15.0),
                ic_col,
            );
            canvas.draw_text(
                label,
                Rect::new(rect.x + 36.0, rect.y, rect.width - 78.0, rect.height),
                &TextStyle {
                    font_family: ThemeFonts::UI.into(),
                    font_size: TypeScale::BODY,
                    weight: if active {
                        FontWeight::SemiBold
                    } else {
                        FontWeight::Regular
                    },
                    color: fg,
                    ..Default::default()
                },
            );
            if let Some(cnt) = badge_count {
                let badge_r = Rect::new(rect.right() - 40.0, rect.y + 8.0, 30.0, 20.0);
                canvas.fill_rounded_rect(
                    badge_r,
                    CornerRadius::uniform(10.0),
                    if active {
                        Color::WHITE.with_alpha(0.20)
                    } else {
                        card_bg
                    },
                );
                canvas.draw_text(
                    &cnt.to_string(),
                    badge_r,
                    &TextStyle {
                        font_family: ThemeFonts::MONO.into(),
                        font_size: TypeScale::CAPTION,
                        weight: FontWeight::SemiBold,
                        color: if active { Color::WHITE } else { text_muted },
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            }
        }

        // Subtle hairline divider between Navigation and Quick Service Toggles
        canvas.draw_line(
            Point::new(lx, 348.0),
            Point::new(r.left_card.right() - 18.0, 348.0),
            border.with_alpha(0.70),
            1.0,
        );

        // 3. Compact Single-Line Service Toggles (no redundant paraphrase descriptions)
        canvas.draw_text(
            "后台服务",
            Rect::new(lx, 360.0, lw, 16.0),
            &TextStyle {
                font_family: ThemeFonts::UI.into(),
                font_size: TypeScale::CAPTION,
                weight: FontWeight::Regular,
                color: text_muted,
                ..Default::default()
            },
        );
        let label_style = TextStyle {
            font_family: ThemeFonts::UI.into(),
            font_size: TypeScale::BODY,
            weight: FontWeight::Regular,
            color: text_primary,
            ..Default::default()
        };
        let sub_style = TextStyle {
            font_family: ThemeFonts::UI.into(),
            font_size: TypeScale::CAPTION,
            weight: FontWeight::Regular,
            color: text_muted,
            ..Default::default()
        };
        let sw_labels = ["右键手势", "按键回显", "查找鼠标", "全部暂停"];
        for (i, title) in sw_labels.iter().enumerate() {
            let row_r = r.sw_rows[i];
            if !self.drawer_open && self.cursor_pos.is_some_and(|p| row_r.contains(p)) {
                canvas.fill_rounded_rect(
                    row_r,
                    CornerRadius::uniform(ThemeRadii::CONTROL),
                    border.with_alpha(0.28),
                );
            }
            canvas.draw_text(
                title,
                Rect::new(row_r.x + 10.0, row_r.y, row_r.width - 58.0, row_r.height),
                &TextStyle {
                    font_family: ThemeFonts::UI.into(),
                    font_size: 12.5,
                    weight: FontWeight::Regular,
                    color: text_primary,
                    ..Default::default()
                },
            );
        }
        self.sw_gesture.paint_at(canvas, r.sw_gesture);
        self.sw_keyecho.paint_at(canvas, r.sw_keyecho);
        self.sw_findmouse.paint_at(canvas, r.sw_findmouse);
        self.sw_paused.paint_at(canvas, r.sw_paused);

        // 4. Clean single-line Drawer trigger + Theme/Quit footer
        let drawer_hov = !self.drawer_open
            && self.cursor_pos.is_some_and(|p| r.btn_drawer_toggle.contains(p));
        canvas.fill_rounded_rect(
            r.btn_drawer_toggle,
            CornerRadius::uniform(ThemeRadii::CONTROL),
            if self.drawer_open || drawer_hov {
                accent_tint
            } else {
                card_bg
            },
        );
        canvas.stroke_rounded_rect(
            r.btn_drawer_toggle,
            CornerRadius::uniform(ThemeRadii::CONTROL),
            if self.drawer_open || drawer_hov {
                accent_border
            } else {
                border
            },
            1.0,
        );
        canvas.draw_text(
            "更多设置与工具",
            Rect::new(
                r.btn_drawer_toggle.x + 12.0,
                r.btn_drawer_toggle.y,
                r.btn_drawer_toggle.width - 34.0,
                r.btn_drawer_toggle.height,
            ),
            &TextStyle {
                font_family: ThemeFonts::UI.into(),
                font_size: TypeScale::LABEL,
                weight: FontWeight::Regular,
                color: text_primary,
                ..Default::default()
            },
        );
        canvas.draw_text(
            "›",
            Rect::new(
                r.btn_drawer_toggle.right() - 24.0,
                r.btn_drawer_toggle.y,
                16.0,
                r.btn_drawer_toggle.height,
            ),
            &TextStyle {
                font_family: ThemeFonts::UI.into(),
                font_size: 16.0,
                weight: FontWeight::Regular,
                color: if self.drawer_open || drawer_hov {
                    accent_text
                } else {
                    text_muted
                },
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        self.btn_theme.paint_at(canvas, r.btn_theme);
        self.btn_quit.paint_at(canvas, r.btn_quit);

        // Quiet bottom status bar in the right workspace (last_status + contextual shortcut hint)
        let status_bar_y = size.height - 28.0;
        canvas.fill_circle(
            Point::new(r.left_card.right() + 22.0, status_bar_y + 14.0),
            3.0,
            status_dot,
        );
        canvas.draw_text(
            &state.last_status,
            Rect::new(
                r.left_card.right() + 32.0,
                status_bar_y,
                420.0,
                27.0,
            ),
            &TextStyle {
                font_family: ThemeFonts::UI.into(),
                font_size: TypeScale::CAPTION,
                weight: FontWeight::Regular,
                color: text_muted,
                ..Default::default()
            },
        );
        let tab_hint = match self.right_tab {
            RightTab::Gestures => "按住鼠标右键滑动触发手势",
            RightTab::Rack => "Ctrl+Alt+R 展开或收起悬浮晾衣架",
            RightTab::Monitor => "Ctrl+Alt+M 显示或隐藏硬件监控",
            RightTab::Ruler => "Ctrl+Alt+L 开关 1:1 屏幕标尺",
            RightTab::History => "Ctrl+Alt+A 截图 · 滚轮翻页",
        };
        canvas.draw_text(
            tab_hint,
            Rect::new(size.width - 280.0, status_bar_y, 260.0, 27.0),
            &TextStyle {
                font_family: ThemeFonts::UI.into(),
                font_size: TypeScale::CAPTION,
                weight: FontWeight::Regular,
                color: text_muted,
                align: TextAlign::Trailing,
                ..Default::default()
            },
        );

        let bg_cursor = if self.drawer_open { None } else { self.cursor_pos };
        if self.right_tab == RightTab::Gestures {
            paint_gestures_tab(
                canvas,
                r.right_card,
                &state.config.gesture,
                &self.gesture_tab,
                bg_cursor,
                dark,
                row_bg,
                border,
                text_primary,
                text_muted,
            );
        } else if self.right_tab == RightTab::Monitor {
            let ms = state.monitor_state.borrow();
            paint_monitor_settings(
                canvas,
                r.right_card,
                &ms,
                bg_cursor,
                dark,
                row_bg,
                border,
                text_primary,
                text_muted,
            );
        } else if self.right_tab == RightTab::Rack {
            let (rack_cfg, rack_exp, rack_cnt) = {
                let rc = state.rack_ctrl.borrow();
                (state.config.rack.clone(), rc.expanded, rc.store.items().len())
            };
            paint_rack_settings(
                canvas,
                r.right_card,
                &rack_cfg,
                rack_exp,
                rack_cnt,
                bg_cursor,
                dark,
                row_bg,
                border,
                text_primary,
                text_muted,
            );
        } else if self.right_tab == RightTab::Ruler {
            let ruler_cfg = state.config.ruler.clone();
            paint_ruler_settings(
                canvas,
                r.right_card,
                &ruler_cfg,
                bg_cursor,
                dark,
                row_bg,
                border,
                text_primary,
                text_muted,
            );
        } else {
            let h_key = (
                state.history.revision(),
                state.clipboard_history.revision(),
                self.history_category,
                self.history_only_pinned,
            );
            if self.cached_history_key != Some(h_key) {
                self.cached_history_items = collect_unified_items(
                    &state.history,
                    &state.clipboard_history,
                    self.history_category,
                    self.history_only_pinned,
                );
                self.cached_history_key = Some(h_key);
            }
            let hlayout = build_unified_layout(
                r.right_card,
                &self.cached_history_items,
                self.history_page,
            );
            let st = &mut *state;
            let clear_confirming = self
                .clear_confirm_until
                .is_some_and(|until| Instant::now() < until);
            paint_unified_history(
                canvas,
                r.right_card,
                &hlayout,
                self.history_category,
                self.history_only_pinned,
                bg_cursor,
                &mut st.history,
                &mut st.clipboard_history,
                dark,
                clear_confirming,
            );
        }

        // Keyboard focus ring matching top-to-bottom visual App Shell rail order
        if !self.drawer_open {
            if let Some(fidx) = self.kbd_focus {
                let (frect, frad) = match fidx {
                    0 => (r.btn_screenshot, ThemeRadii::CONTROL),
                    1 => (r.tab_gestures, ThemeRadii::CONTROL),
                    2 => (r.tab_rack, ThemeRadii::CONTROL),
                    3 => (r.tab_monitor, ThemeRadii::CONTROL),
                    4 => (r.tab_ruler, ThemeRadii::CONTROL),
                    5 => (r.tab_history, ThemeRadii::CONTROL),
                    6 => (r.sw_rows[0], ThemeRadii::CONTROL),
                    7 => (r.sw_rows[1], ThemeRadii::CONTROL),
                    8 => (r.sw_rows[2], ThemeRadii::CONTROL),
                    9 => (r.sw_rows[3], ThemeRadii::CONTROL),
                    10 => (r.btn_drawer_toggle, ThemeRadii::CONTROL),
                    11 => (r.btn_theme, 9.0),
                    _ => (r.btn_quit, 9.0),
                };
                paint_focus_ring(canvas, &t, frect, frad);
            }
        }

        // Slide-Over Drawer for secondary preferences (Autostart, KeyEcho Pos, Scroll Key, OCR) & Extended Tools
        if self.drawer_open || self.drawer_progress > 0.005 {
            let dp = self.drawer_progress.clamp(0.0, 1.0);
            let drawer_ease = 1.0 - (1.0 - dp).powi(3);
            let scrim = if dark {
                Color::rgba(0.01, 0.02, 0.05, 0.50 * drawer_ease)
            } else {
                Color::rgba(0.06, 0.10, 0.18, 0.22 * drawer_ease)
            };
            canvas.fill_rounded_rect(window_rect, CornerRadius::uniform(ThemeRadii::SURFACE), scrim);

            // Soft left drop shadow edge + Drawer card panel
            canvas.fill_rect(
                Rect::new(r.drawer_panel.x - 10.0, r.drawer_panel.y, 10.0, r.drawer_panel.height),
                Color::rgba(0.0, 0.0, 0.0, if dark { 0.28 } else { 0.08 }),
            );
            let drawer_bg = card_bg.with_alpha(1.0);
            canvas.fill_rounded_rect(r.drawer_panel, CornerRadius::uniform(14.0), drawer_bg);
            canvas.stroke_rounded_rect(r.drawer_panel, CornerRadius::uniform(14.0), border, 1.0);

            let dx = r.drawer_panel.x + 24.0;
            let dw = r.drawer_panel.width - 48.0;

            // Drawer Header (+ GitHub repository shortcut moved here from main titlebar)
            canvas.draw_text(
                "更多设置与工具",
                Rect::new(dx, 14.0, 150.0, 30.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 14.5,
                    weight: FontWeight::SemiBold,
                    color: text_primary,
                    ..Default::default()
                },
            );
            let repo_hov = self.cursor_pos.is_some_and(|p| r.drawer_repo_pill.contains(p));
            canvas.fill_rounded_rect(
                r.drawer_repo_pill,
                CornerRadius::uniform(12.0),
                if repo_hov { accent_tint } else { row_bg },
            );
            canvas.stroke_rounded_rect(
                r.drawer_repo_pill,
                CornerRadius::uniform(12.0),
                if repo_hov { accent_border } else { border },
                0.9,
            );
            canvas.draw_text(
                "GitHub 源码",
                r.drawer_repo_pill,
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 10.6,
                    weight: FontWeight::Regular,
                    color: if repo_hov { accent_text } else { text_muted },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
            let dclose_hov = self.cursor_pos.is_some_and(|p| r.btn_drawer_close.contains(p));
            if dclose_hov {
                canvas.fill_rounded_rect(
                    r.btn_drawer_close,
                    CornerRadius::uniform(7.0),
                    row_bg,
                );
            }
            zui_widgets::paint_icon(
                canvas,
                IconKind::Close,
                Rect::new(
                    r.btn_drawer_close.x + 7.0,
                    r.btn_drawer_close.y + 7.0,
                    14.0,
                    14.0,
                ),
                if dclose_hov { text_primary } else { text_muted },
            );
            canvas.draw_line(
                Point::new(r.drawer_panel.x, 58.0),
                Point::new(r.drawer_panel.right(), 58.0),
                border,
                1.0,
            );

            // Section 1: Preferences card
            canvas.draw_text(
                "偏好配置",
                Rect::new(dx, 74.0, dw, 18.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.6,
                    weight: FontWeight::Regular,
                    color: text_muted,
                    ..Default::default()
                },
            );
            canvas.fill_rounded_rect(r.drawer_pref_card, CornerRadius::uniform(ThemeRadii::CARD), row_bg);
            canvas.stroke_rounded_rect(r.drawer_pref_card, CornerRadius::uniform(ThemeRadii::CARD), border, 1.0);

            // Row 1.1: Autostart
            if self.cursor_pos.is_some_and(|p| r.autostart_row.contains(p)) {
                canvas.fill_rounded_rect(
                    r.autostart_row,
                    CornerRadius::uniform(8.0),
                    card_bg.with_alpha(0.55),
                );
            }
            canvas.draw_text(
                "开机自动启动",
                Rect::new(dx + 14.0, 113.0, dw - 76.0, 18.0),
                &label_style,
            );
            canvas.draw_text(
                "随系统静默启动至托盘",
                Rect::new(dx + 14.0, 132.0, dw - 76.0, 16.0),
                &sub_style,
            );
            self.sw_autostart.paint_at(canvas, r.sw_autostart);

            canvas.draw_line(
                Point::new(dx + 14.0, 160.0),
                Point::new(dx + dw - 14.0, 160.0),
                border.with_alpha(0.6),
                1.0,
            );

            // Row 1.2: KeyEcho Position
            let pos_alpha = if state.config.key_echo_enabled { 1.0 } else { 0.48 };
            canvas.draw_text(
                "按键回显显示位置",
                Rect::new(dx + 14.0, 168.0, dw - 28.0, 18.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.2,
                    weight: FontWeight::Regular,
                    color: text_muted.with_alpha(pos_alpha),
                    ..Default::default()
                },
            );
            for (idx, pos) in KeyEchoPosition::ALL.iter().enumerate() {
                let pr = r.keyecho_pos_pills[idx];
                let active = state.config.key_echo_position == *pos;
                let hov = self.cursor_pos.is_some_and(|p| pr.contains(p));
                let pill_bg = if active {
                    accent_fill.with_alpha(pos_alpha)
                } else if hov {
                    accent_tint.with_alpha(accent_tint.a * pos_alpha)
                } else {
                    card_bg
                };
                let pill_border = if active {
                    accent_border.with_alpha(pos_alpha)
                } else if hov {
                    accent_border.with_alpha(0.7 * pos_alpha)
                } else {
                    border
                };
                canvas.fill_rounded_rect(pr, CornerRadius::uniform(7.0), pill_bg);
                canvas.stroke_rounded_rect(pr, CornerRadius::uniform(7.0), pill_border, 1.0);
                canvas.draw_text(
                    pos.label(),
                    pr,
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 11.2,
                        weight: if active {
                            FontWeight::SemiBold
                        } else {
                            FontWeight::Regular
                        },
                        color: if active {
                            Color::WHITE.with_alpha(pos_alpha)
                        } else {
                            text_primary.with_alpha(0.88 * pos_alpha)
                        },
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            }

            canvas.draw_line(
                Point::new(dx + 14.0, 228.0),
                Point::new(dx + dw - 14.0, 228.0),
                border.with_alpha(0.6),
                1.0,
            );

            // Row 1.3: Long Screenshot Start/Pause Key
            canvas.draw_text(
                "长图滚动启停热键",
                Rect::new(dx + 14.0, 234.0, 150.0, 28.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.8,
                    weight: FontWeight::Regular,
                    color: text_primary,
                    ..Default::default()
                },
            );
            let rebinding = state.hook_flags.rebinding_scroll_key.load(Ordering::Acquire);
            let sk_name = format_vk_short_name(state.config.long_scroll_toggle_vk);
            let sk_hov = self.cursor_pos.is_some_and(|p| r.btn_scroll_key.contains(p));
            let sk_bg = if rebinding {
                Color::from_hex(0xB45309)
            } else if sk_hov {
                accent_tint
            } else {
                card_bg
            };
            let sk_border = if rebinding {
                Color::from_hex(0xD97706)
            } else if sk_hov {
                accent_border
            } else {
                border
            };
            canvas.fill_rounded_rect(r.btn_scroll_key, CornerRadius::uniform(7.0), sk_bg);
            canvas.stroke_rounded_rect(r.btn_scroll_key, CornerRadius::uniform(7.0), sk_border, 1.0);
            canvas.draw_text(
                &if rebinding {
                    "请按任意键...".into()
                } else {
                    format!("按键: {sk_name}")
                },
                r.btn_scroll_key,
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.0,
                    weight: FontWeight::Regular,
                    color: if rebinding { Color::WHITE } else { text_primary },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );

            // Section 2: OCR Engine card
            canvas.draw_text(
                "OCR 识别引擎",
                Rect::new(dx, 288.0, dw, 18.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.6,
                    weight: FontWeight::Regular,
                    color: text_muted,
                    ..Default::default()
                },
            );
            canvas.fill_rounded_rect(r.ocr_card, CornerRadius::uniform(ThemeRadii::CARD), row_bg);
            canvas.stroke_rounded_rect(r.ocr_card, CornerRadius::uniform(ThemeRadii::CARD), border, 1.0);
            for (idx, mode) in OcrEngineMode::ALL.iter().enumerate() {
                let pr = r.ocr_mode_pills[idx];
                let active = state.config.ocr_engine == *mode;
                let hov = self.cursor_pos.is_some_and(|p| pr.contains(p));
                let bg = if active {
                    accent_fill
                } else if hov {
                    accent_tint
                } else {
                    card_bg
                };
                let bd = if active || hov {
                    accent_border
                } else {
                    border
                };
                canvas.fill_rounded_rect(pr, CornerRadius::uniform(7.0), bg);
                canvas.stroke_rounded_rect(pr, CornerRadius::uniform(7.0), bd, 1.0);
                canvas.draw_text(
                    mode.label(),
                    pr,
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 11.2,
                        weight: if active {
                            FontWeight::SemiBold
                        } else {
                            FontWeight::Regular
                        },
                        color: if active { Color::WHITE } else { text_primary.with_alpha(0.88) },
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            }
            canvas.draw_line(
                Point::new(dx + 14.0, 364.0),
                Point::new(dx + dw - 14.0, 364.0),
                border.with_alpha(0.6),
                1.0,
            );
            let (ocr_dot, ocr_status_txt, ocr_btn_txt, ocr_btn_col) = if state.ocr_downloading {
                (
                    Color::from_hex(0xF59E0B),
                    "正在下载 PP-OCRv4 模型...",
                    "下载中...",
                    Color::from_hex(0xB45309),
                )
            } else if state.ocr_model_ready {
                (
                    Color::from_hex(0x10B981),
                    "PP-OCRv4 本地模型已就绪",
                    "打开目录",
                    accent_fill,
                )
            } else {
                (
                    text_muted,
                    "未下载模型 · 原生增强",
                    "下载模型 15M",
                    accent_fill,
                )
            };
            canvas.fill_circle(Point::new(dx + 18.0, 387.0), 3.2, ocr_dot);
            canvas.draw_text(
                ocr_status_txt,
                Rect::new(dx + 28.0, 374.0, dw - 142.0, 26.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.0,
                    weight: FontWeight::Regular,
                    color: text_muted,
                    ..Default::default()
                },
            );
            let ocr_btn_hov = self.cursor_pos.is_some_and(|p| r.btn_ocr_model.contains(p));
            canvas.fill_rounded_rect(
                r.btn_ocr_model,
                CornerRadius::uniform(7.0),
                if ocr_btn_hov && !state.ocr_downloading {
                    ocr_btn_col.with_alpha(0.92)
                } else {
                    ocr_btn_col.with_alpha(0.14)
                },
            );
            canvas.stroke_rounded_rect(
                r.btn_ocr_model,
                CornerRadius::uniform(7.0),
                ocr_btn_col.with_alpha(0.55),
                1.0,
            );
            canvas.draw_text(
                ocr_btn_txt,
                r.btn_ocr_model,
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 10.8,
                    weight: FontWeight::Regular,
                    color: if ocr_btn_hov && !state.ocr_downloading {
                        Color::WHITE
                    } else {
                        text_primary
                    },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );

            // Section 3: Extended Tools
            canvas.draw_text(
                "扩展工具",
                Rect::new(dx, 424.0, dw, 18.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.6,
                    weight: FontWeight::Regular,
                    color: text_muted,
                    ..Default::default()
                },
            );
            self.btn_test_find.paint_at(canvas, r.btn_test_find);
            self.btn_remote_host.paint_at(canvas, r.btn_remote_host);
            self.btn_lua_demo.paint_at(canvas, r.btn_lua_demo);

            // Section 4: Data Storage Directory (compact 1-row icon card)
            let open_hov = self.cursor_pos.is_some_and(|p| r.btn_dir_open.contains(p));
            let pick_hov = self.cursor_pos.is_some_and(|p| r.btn_dir_pick.contains(p));
            let reset_hov = self.cursor_pos.is_some_and(|p| r.btn_dir_reset.contains(p));
            let is_custom_dir = state
                .config
                .data_dir
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());

            let header_hint = if pick_hov {
                "更改存储目录（自动迁移）"
            } else if reset_hov && is_custom_dir {
                "恢复默认存储目录"
            } else if open_hov {
                "点击路径打开所在目录"
            } else {
                "数据存储目录"
            };
            canvas.draw_text(
                header_hint,
                Rect::new(dx, 626.0, dw - 118.0, 18.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.6,
                    weight: FontWeight::Regular,
                    color: if open_hov || pick_hov || (reset_hov && is_custom_dir) {
                        accent_text
                    } else {
                        text_muted
                    },
                    ..Default::default()
                },
            );
            let size_label = match self.data_dir_size_bytes {
                Some(bytes) => format!("已占用 {}", format_storage_size(bytes)),
                None => "计算中...".into(),
            };
            canvas.draw_text(
                &size_label,
                Rect::new(dx + dw - 118.0, 626.0, 118.0, 18.0),
                &TextStyle {
                    font_family: "Consolas".into(),
                    font_size: 10.8,
                    weight: FontWeight::SemiBold,
                    color: accent_text,
                    align: TextAlign::Trailing,
                    ..Default::default()
                },
            );
            canvas.fill_rounded_rect(r.data_dir_card, CornerRadius::uniform(ThemeRadii::CARD), row_bg);
            canvas.stroke_rounded_rect(r.data_dir_card, CornerRadius::uniform(ThemeRadii::CARD), border, 1.0);

            // Clickable path area (left): subtle hover highlight + folder glyph + truncated path
            if open_hov {
                canvas.fill_rounded_rect(
                    r.btn_dir_open,
                    CornerRadius::uniform(8.0),
                    border.with_alpha(0.32),
                );
            }
            paint_folder_vector_icon(
                canvas,
                Rect::new(r.btn_dir_open.x + 6.0, r.btn_dir_open.y + 9.0, 18.0, 18.0),
                if open_hov { accent_text } else { text_muted },
                false,
            );
            let cur_dir_str = state.config.resolved_data_dir().to_string_lossy().into_owned();
            let dir_display = truncate_middle_path(&cur_dir_str, 30);
            canvas.draw_text(
                &dir_display,
                Rect::new(
                    r.btn_dir_open.x + 28.0,
                    r.btn_dir_open.y,
                    (r.btn_dir_open.width - 32.0).max(20.0),
                    r.btn_dir_open.height,
                ),
                &TextStyle {
                    font_family: "Consolas".into(),
                    font_size: 11.2,
                    weight: FontWeight::Regular,
                    color: if open_hov { accent_text } else { text_primary },
                    ..Default::default()
                },
            );

            // Icon button 1: Change directory (Morandi slate-blue fill + crisp white folder-switch icon)
            let pick_bg = if pick_hov {
                accent_fill_hover
            } else {
                accent_fill
            };
            canvas.fill_rounded_rect(r.btn_dir_pick, CornerRadius::uniform(7.5), pick_bg);
            canvas.stroke_rounded_rect(
                r.btn_dir_pick,
                CornerRadius::uniform(7.5),
                accent_border,
                0.9,
            );
            paint_folder_vector_icon(
                canvas,
                Rect::new(r.btn_dir_pick.x + 5.0, r.btn_dir_pick.y + 5.0, 18.0, 18.0),
                Color::WHITE,
                true,
            );

            // Icon button 2: Reset to default (subtle outline + vector reset arrow)
            let reset_bg = if reset_hov && is_custom_dir {
                border.with_alpha(0.55)
            } else {
                card_bg
            };
            canvas.fill_rounded_rect(r.btn_dir_reset, CornerRadius::uniform(7.5), reset_bg);
            canvas.stroke_rounded_rect(r.btn_dir_reset, CornerRadius::uniform(7.5), border, 0.9);
            paint_reset_vector_icon(
                canvas,
                Rect::new(r.btn_dir_reset.x + 6.0, r.btn_dir_reset.y + 6.0, 16.0, 16.0),
                if is_custom_dir {
                    text_primary
                } else {
                    text_muted.with_alpha(0.42)
                },
            );

            // Floating hover tooltip for icon-only storage buttons
            let dir_tip = if pick_hov {
                Some((r.btn_dir_pick, "更改存储目录"))
            } else if reset_hov {
                Some((
                    r.btn_dir_reset,
                    if is_custom_dir {
                        "恢复默认目录"
                    } else {
                        "已是默认目录"
                    },
                ))
            } else if open_hov {
                Some((r.btn_dir_open, "在资源管理器打开"))
            } else {
                None
            };
            if let Some((anchor, tip_text)) = dir_tip {
                paint_tooltip(canvas, &t, r.drawer_panel, anchor, tip_text);
            }
        }
    }

    fn on_event(&mut self, event: &Event, size: Size, ctx: &mut EventCtx) -> EventResponse {
        let r = self.layout_rects(size);
        let mut repaint = false;

        // When the Slide-Over Drawer is open, isolate all mouse/key events to the drawer & scrim
        if self.drawer_open {
            if let Event::Key(k) = event {
                if k.is_down && k.vk_code == 0x1B {
                    let rebinding = self
                        .shared
                        .borrow()
                        .hook_flags
                        .rebinding_scroll_key
                        .load(Ordering::Acquire);
                    if !rebinding {
                        self.drawer_open = false;
                        let hwnd = *self.self_hwnd.borrow();
                        self.sync_ui_anim_timer(hwnd);
                        return EventResponse::HANDLED;
                    }
                }
            }

            let (autostart_toggled, rp) = self.sw_autostart.handle_event(event, r.sw_autostart, ctx);
            repaint |= rp;
            if autostart_toggled {
                let want = self.sw_autostart.checked;
                let hwnd = *self.self_hwnd.borrow();
                match set_autostart_enabled(want) {
                    Ok(()) => show_toast(
                        &self.shared,
                        hwnd,
                        if want {
                            "已开启开机自启动（将静默启动至托盘）"
                        } else {
                            "已关闭开机自启动"
                        },
                    ),
                    Err(e) => {
                        self.sw_autostart.checked = is_autostart_enabled();
                        show_toast(&self.shared, hwnd, e);
                    }
                }
                self.sync_ui_anim_timer(hwnd);
                return EventResponse::HANDLED;
            }

            let (test_find, rp) = self.btn_test_find.handle_event(event, r.btn_test_find, ctx);
            repaint |= rp;
            if test_find {
                let pt = Win32WindowManager
                    .cursor_position()
                    .unwrap_or(Point::new(960.0, 540.0));
                {
                    let mut s = self.shared.borrow_mut();
                    s.find_mouse.trigger(pt, Instant::now());
                    s.hook_flags.find_mouse_active.store(true, Ordering::Release);
                    s.last_status = "已触发查找鼠标聚光灯".into();
                }
                self.find_mouse_win.show();
                self.find_mouse_win.set_timer(TIMER_FIND_MOUSE, 16);
                self.find_mouse_win.invalidate();
                self.drawer_open = false;
                let hwnd = *self.self_hwnd.borrow();
                self.sync_ui_anim_timer(hwnd);
                return EventResponse::HANDLED;
            }

            let (remote_clicked, rp) = self
                .btn_remote_host
                .handle_event(event, r.btn_remote_host, ctx);
            repaint |= rp;
            if remote_clicked {
                let (is_running, vr) = {
                    let s = self.shared.borrow();
                    (s.remote_server.is_some(), s.virtual_rect)
                };
                if is_running {
                    let (prev_viewer, prev_server) = {
                        let mut s = self.shared.borrow_mut();
                        s.gc_remote_viewer = false;
                        s.last_status = "已停止局域网远程屏幕共享".into();
                        (s.remote_viewer.take(), s.remote_server.take())
                    };
                    drop(prev_viewer);
                    drop(prev_server);
                } else {
                    gc_shared_windows(&self.shared);
                    let bind = format!("0.0.0.0:{DEFAULT_PORT}");
                    let cap_session = Arc::new(Mutex::new((
                        ReusableScreenCapture::new(),
                        Vec::<u8>::new(),
                    )));
                    match RemoteScreenServer::start_prescaled(&bind, move || {
                        let Ok(mut guard) = cap_session.lock() else {
                            return None;
                        };
                        let (ref mut cap, ref mut buf) = *guard;
                        let (w, h) = cap.capture_rect_bgra(vr, buf).ok()?;
                        Some(aitiy_remote_screen::downscale_bgra_half_slice(w, h, buf))
                    }) {
                        Ok(srv) => {
                            let local = format!("127.0.0.1:{DEFAULT_PORT}");
                            let viewer_shared = Rc::downgrade(&self.shared);
                            let hwnd = *self.self_hwnd.borrow();
                            let viewer = RemoteViewerDelegate::spawn(
                                &local,
                                Box::new(move || {
                                    if let Some(rc) = viewer_shared.upgrade() {
                                        if let Ok(mut st) = rc.try_borrow_mut() {
                                            st.gc_remote_viewer = true;
                                        }
                                    }
                                    schedule_gc(hwnd);
                                }),
                            )
                            .ok();
                            let mut s = self.shared.borrow_mut();
                            s.gc_remote_viewer = false;
                            s.remote_server = Some(srv);
                            s.remote_viewer = viewer;
                            s.last_status = format!("远程屏幕已开启 (:{DEFAULT_PORT})");
                        }
                        Err(e) => {
                            self.shared.borrow_mut().last_status = format!("远程屏幕启动失败: {e}");
                        }
                    }
                }
                self.drawer_open = false;
                let hwnd = *self.self_hwnd.borrow();
                self.sync_ui_anim_timer(hwnd);
                return EventResponse::HANDLED;
            }

            let (lua_clicked, rp) = self.btn_lua_demo.handle_event(event, r.btn_lua_demo, ctx);
            repaint |= rp;
            if lua_clicked {
                let hwnd = *self.self_hwnd.borrow();
                let first_script = self.shared.borrow().scripts.list_scripts().into_iter().next();
                if let Some(path) = first_script {
                    match std::fs::read_to_string(&path) {
                        Ok(src) => {
                            let host = Rc::new(RefCell::new(AppLuaHost {
                                shared: Rc::clone(&self.shared),
                                settings_hwnd: hwnd,
                            }));
                            if let Err(e) = run_lua_script(&src, host) {
                                show_toast(&self.shared, hwnd, format!("Lua 错误: {e}"));
                            }
                        }
                        Err(e) => {
                            show_toast(&self.shared, hwnd, format!("读取脚本失败: {e}"));
                        }
                    }
                }
                self.drawer_open = false;
                self.sync_ui_anim_timer(hwnd);
                return EventResponse::HANDLED;
            }

            if let Event::Mouse(m) = event {
                let drawer_hot = |p: Point| {
                    r.btn_drawer_close.contains(p)
                        || r.drawer_repo_pill.contains(p)
                        || r.autostart_row.contains(p)
                        || r.keyecho_pos_pills.iter().any(|x| x.contains(p))
                        || r.btn_scroll_key.contains(p)
                        || r.ocr_mode_pills.iter().any(|x| x.contains(p))
                        || r.btn_ocr_model.contains(p)
                        || r.btn_test_find.contains(p)
                        || r.btn_remote_host.contains(p)
                        || r.btn_lua_demo.contains(p)
                        || r.btn_dir_pick.contains(p)
                        || r.btn_dir_open.contains(p)
                        || r.btn_dir_reset.contains(p)
                };
                if matches!(m.kind, MouseEventKind::Move) {
                    let prev = self.cursor_pos;
                    self.cursor_pos = Some(m.position);
                    let was_hot = prev.is_some_and(drawer_hot);
                    let now_hot = drawer_hot(m.position);
                    if was_hot || now_hot {
                        repaint = true;
                    }
                    ctx.push_command(WindowCommand::SetCursor(if now_hot {
                        zui_core::CursorIcon::Pointer
                    } else {
                        zui_core::CursorIcon::Default
                    }));
                } else if matches!(m.kind, MouseEventKind::Leave) {
                    if self.cursor_pos.take().is_some() {
                        repaint = true;
                    }
                } else if let MouseEventKind::Down(MouseButton::Left) = m.kind {
                    if !r.drawer_panel.contains(m.position) || r.btn_drawer_close.contains(m.position)
                    {
                        self.drawer_open = false;
                        let hwnd = *self.self_hwnd.borrow();
                        self.sync_ui_anim_timer(hwnd);
                        return EventResponse::HANDLED;
                    }
                    if r.drawer_repo_pill.contains(m.position) {
                        shell_open(REPO_URL);
                        let hwnd = *self.self_hwnd.borrow();
                        show_toast(&self.shared, hwnd, "已在浏览器打开 GitHub 源码仓库");
                        return EventResponse::HANDLED;
                    }
                    if r.autostart_row.contains(m.position) && !r.sw_autostart.contains(m.position) {
                        let want = !self.sw_autostart.checked;
                        let hwnd = *self.self_hwnd.borrow();
                        match set_autostart_enabled(want) {
                            Ok(()) => {
                                self.sw_autostart.checked = want;
                                show_toast(
                                    &self.shared,
                                    hwnd,
                                    if want {
                                        "已开启开机自启动（将静默启动至托盘）"
                                    } else {
                                        "已关闭开机自启动"
                                    },
                                );
                            }
                            Err(e) => {
                                self.sw_autostart.checked = is_autostart_enabled();
                                show_toast(&self.shared, hwnd, e);
                            }
                        }
                        self.sync_ui_anim_timer(hwnd);
                        return EventResponse::HANDLED;
                    }
                    for (idx, pos) in KeyEchoPosition::ALL.iter().enumerate() {
                        if r.keyecho_pos_pills[idx].contains(m.position) {
                            let show_preview = {
                                let mut s = self.shared.borrow_mut();
                                s.config.key_echo_position = *pos;
                                s.save_config();
                                s.last_status = format!("按键回显位置已切换为: {}", pos.label());
                                if s.config.key_echo_enabled {
                                    s.key_echo.clear();
                                    s.key_echo.push_key(
                                        format!("回显位置: {}", pos.label()),
                                        Instant::now(),
                                    );
                                    true
                                } else {
                                    false
                                }
                            };
                            reposition_keyecho_window(&self.keyecho_win, *pos);
                            if show_preview {
                                self.keyecho_win.show();
                                self.keyecho_win.set_timer(TIMER_KEY_ECHO, 30);
                                self.keyecho_win.paint_now();
                            }
                            return EventResponse::HANDLED;
                        }
                    }
                    if r.btn_scroll_key.contains(m.position) {
                        let mut s = self.shared.borrow_mut();
                        let next = !s.hook_flags.rebinding_scroll_key.load(Ordering::Acquire);
                        s.hook_flags
                            .rebinding_scroll_key
                            .store(next, Ordering::Release);
                        s.last_status = if next {
                            "请按下新的长图启停按键（如 Space / Shift / Ctrl，Esc 取消）".into()
                        } else {
                            "已取消修改长图启停热键".into()
                        };
                        return EventResponse::HANDLED;
                    }
                    for (idx, mode) in OcrEngineMode::ALL.iter().enumerate() {
                        if r.ocr_mode_pills[idx].contains(m.position) {
                            let hwnd = *self.self_hwnd.borrow();
                            let msg = {
                                let mut s = self.shared.borrow_mut();
                                s.ocr_model_ready = s.ocr_store.is_ppocr_ready();
                                s.config.ocr_engine = *mode;
                                s.save_config();
                                if *mode == OcrEngineMode::PaddleOnnx && !s.ocr_model_ready {
                                    "已选 PP-OCRv4（点「下载模型」启用，当前回退原生增强）".into()
                                } else {
                                    format!("OCR 引擎已切换为: {}", mode.label())
                                }
                            };
                            show_toast(&self.shared, hwnd, msg);
                            return EventResponse::HANDLED;
                        }
                    }
                    if r.btn_ocr_model.contains(m.position) {
                        let hwnd = *self.self_hwnd.borrow();
                        let (ready, downloading, store, tx) = {
                            let mut s = self.shared.borrow_mut();
                            if !s.ocr_downloading {
                                s.ocr_model_ready = s.ocr_store.is_ppocr_ready();
                            }
                            (
                                s.ocr_model_ready,
                                s.ocr_downloading,
                                s.ocr_store.clone(),
                                s.bg_tx.clone(),
                            )
                        };
                        if downloading {
                            return EventResponse::HANDLED;
                        }
                        if ready {
                            let _ = std::fs::create_dir_all(&store.local_dir);
                            let _ = std::process::Command::new("explorer.exe")
                                .arg(&store.local_dir)
                                .spawn();
                            show_toast(
                                &self.shared,
                                hwnd,
                                format!("已打开模型目录: {}", store.local_dir.display()),
                            );
                        } else {
                            {
                                let mut s = self.shared.borrow_mut();
                                s.ocr_downloading = true;
                                s.last_status = format!(
                                    "正在下载 PP-OCRv4 模型至 {} ...",
                                    store.local_dir.display()
                                );
                            }
                            show_toast(
                                &self.shared,
                                hwnd,
                                "开始下载 PP-OCRv4 高精度模型 (~15MB)...",
                            );
                            let hwnd_raw = hwnd.0 as isize;
                            thread::spawn(move || {
                                let (ok, msg) = match download_ppocr_models(&store) {
                                    Ok(()) => (
                                        true,
                                        format!(
                                            "PP-OCRv4 模型已就绪 ({})",
                                            store.local_dir.display()
                                        ),
                                    ),
                                    Err(e) => (false, format!("模型下载失败: {e}")),
                                };
                                send_bg_completion(
                                    &tx,
                                    hwnd_raw,
                                    BgCompletion::OcrDownloadFinished {
                                        ready: ok,
                                        toast: msg,
                                    },
                                );
                            });
                        }
                        return EventResponse::HANDLED;
                    }
                    if r.btn_dir_pick.contains(m.position) {
                        let hwnd = *self.self_hwnd.borrow();
                        let cur_dir = self.shared.borrow().config.resolved_data_dir();
                        let prev_busy = self
                            .shared
                            .borrow()
                            .hook_flags
                            .overlay_busy
                            .swap(true, Ordering::AcqRel);
                        let picked = pick_folder_dialog(
                            hwnd,
                            "选择 Bean-RS 数据存储目录",
                            Some(&cur_dir),
                        );
                        self.shared
                            .borrow()
                            .hook_flags
                            .overlay_busy
                            .store(prev_busy, Ordering::Release);
                        if let Some(dir) = picked {
                            self.apply_data_dir_change(hwnd, Some(dir));
                        }
                        return EventResponse::HANDLED;
                    }
                    if r.btn_dir_open.contains(m.position) {
                        let cur_dir = self.shared.borrow().config.resolved_data_dir();
                        let _ = std::fs::create_dir_all(&cur_dir);
                        shell_open(&cur_dir.to_string_lossy());
                        return EventResponse::HANDLED;
                    }
                    if r.btn_dir_reset.contains(m.position) {
                        let is_custom = self
                            .shared
                            .borrow()
                            .config
                            .data_dir
                            .as_deref()
                            .is_some_and(|s| !s.trim().is_empty());
                        if is_custom {
                            let hwnd = *self.self_hwnd.borrow();
                            self.apply_data_dir_change(hwnd, None);
                        }
                        return EventResponse::HANDLED;
                    }
                    return EventResponse::HANDLED;
                }
            }
            return if repaint {
                EventResponse::HANDLED
            } else {
                EventResponse::IGNORED
            };
        }

        // Clear keyboard focus ring on mouse click so mouse-only navigation stays clean
        if let Event::Mouse(m) = event {
            if matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) && self.kbd_focus.is_some()
            {
                self.kbd_focus = None;
                repaint = true;
            }
        }

        // Control Center keyboard navigation (Tab / Shift+Tab / Enter / Space / Esc) when not editing gesture text
        if let Event::Key(k) = event {
            if k.is_down && !self.gesture_tab.is_editing() {
                const FOCUS_COUNT: usize = 13;
                match k.vk_code {
                    0x09 => {
                        let shift = unsafe {
                            (windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x10)
                                as u16
                                & 0x8000)
                                != 0
                        };
                        let next = match self.kbd_focus {
                            None => {
                                if shift {
                                    FOCUS_COUNT - 1
                                } else {
                                    0
                                }
                            }
                            Some(i) => {
                                if shift {
                                    (i + FOCUS_COUNT - 1) % FOCUS_COUNT
                                } else {
                                    (i + 1) % FOCUS_COUNT
                                }
                            }
                        };
                        self.kbd_focus = Some(next);
                        return EventResponse::HANDLED;
                    }
                    0x1B if self.kbd_focus.is_some() => {
                        self.kbd_focus = None;
                        return EventResponse::HANDLED;
                    }
                    0x0D | 0x20 => {
                        if let Some(fidx) = self.kbd_focus {
                            let hwnd = *self.self_hwnd.borrow();
                            match fidx {
                                0 => launch_screenshot(Rc::clone(&self.shared), hwnd),
                                1..=5 => {
                                    let target_tab = match fidx {
                                        1 => RightTab::Gestures,
                                        2 => RightTab::Rack,
                                        3 => RightTab::Monitor,
                                        4 => RightTab::Ruler,
                                        _ => RightTab::History,
                                    };
                                    if self.right_tab == RightTab::History
                                        && target_tab != RightTab::History
                                    {
                                        let mut s = self.shared.borrow_mut();
                                        s.history.clear_thumbnails();
                                        s.clipboard_history.clear_thumbnails();
                                    }
                                    self.right_tab = target_tab;
                                }
                                6 => {
                                    let mut s = self.shared.borrow_mut();
                                    s.config.gesture.enabled = !s.config.gesture.enabled;
                                    self.sw_gesture.checked = s.config.gesture.enabled;
                                    s.sync_hook_flags();
                                    s.save_config();
                                    drop(s);
                                    self.sync_ui_anim_timer(hwnd);
                                }
                                7 => {
                                    let mut s = self.shared.borrow_mut();
                                    s.config.key_echo_enabled = !s.config.key_echo_enabled;
                                    self.sw_keyecho.checked = s.config.key_echo_enabled;
                                    s.sync_hook_flags();
                                    s.save_config();
                                    drop(s);
                                    self.sync_ui_anim_timer(hwnd);
                                }
                                8 => {
                                    let mut s = self.shared.borrow_mut();
                                    s.config.find_mouse_enabled = !s.config.find_mouse_enabled;
                                    self.sw_findmouse.checked = s.config.find_mouse_enabled;
                                    s.sync_hook_flags();
                                    s.save_config();
                                    drop(s);
                                    self.sync_ui_anim_timer(hwnd);
                                }
                                9 => {
                                    let mut s = self.shared.borrow_mut();
                                    s.config.paused = !s.config.paused;
                                    self.sw_paused.checked = s.config.paused;
                                    if s.config.paused {
                                        s.abort_active_gesture(hwnd);
                                    }
                                    s.sync_hook_flags();
                                    s.update_tray_tooltip();
                                    s.save_config();
                                    drop(s);
                                    self.sync_ui_anim_timer(hwnd);
                                }
                                10 => {
                                    self.drawer_open = true;
                                    self.refresh_data_dir_size(hwnd);
                                    self.sync_ui_anim_timer(hwnd);
                                }
                                11 => {
                                    let mut s = self.shared.borrow_mut();
                                    s.config.dark_mode = !s.config.dark_mode;
                                    let dm = s.config.dark_mode;
                                    s.monitor_state.borrow_mut().dark_mode = dm;
                                    if let Some(ref mwin) = s.monitor_win {
                                        mwin.invalidate();
                                    }
                                    s.ruler_state.borrow_mut().dark_mode = dm;
                                    if let Some(ref rwin) = s.ruler_win {
                                        rwin.invalidate();
                                    }
                                    s.save_config();
                                }
                                _ => post_quit(),
                            }
                            self.clear_confirm_until = None;
                            return EventResponse::HANDLED;
                        }
                    }
                    _ => {}
                }
            }
        }

        let (close_clicked, rp) = self.btn_close.handle_event(event, r.btn_close, ctx);
        repaint |= rp;
        if close_clicked {
            ctx.push_command(WindowCommand::Close);
            return EventResponse::HANDLED;
        }

        let (min_clicked, rp) = self.btn_min.handle_event(event, r.btn_min, ctx);
        repaint |= rp;
        if min_clicked {
            ctx.push_command(WindowCommand::Minimize);
            return EventResponse::HANDLED;
        }

        let (shot_clicked, rp) = self.btn_screenshot.handle_event(event, r.btn_screenshot, ctx);
        repaint |= rp;
        if shot_clicked {
            let hwnd = *self.self_hwnd.borrow();
            launch_screenshot(Rc::clone(&self.shared), hwnd);
            return EventResponse::HANDLED;
        }

        let (theme_clicked, rp) = self.btn_theme.handle_event(event, r.btn_theme, ctx);
        repaint |= rp;
        if theme_clicked {
            let mut s = self.shared.borrow_mut();
            s.config.dark_mode = !s.config.dark_mode;
            let dm = s.config.dark_mode;
            s.monitor_state.borrow_mut().dark_mode = dm;
            if let Some(ref mwin) = s.monitor_win {
                mwin.invalidate();
            }
            s.ruler_state.borrow_mut().dark_mode = dm;
            if let Some(ref rwin) = s.ruler_win {
                rwin.invalidate();
            }
            s.save_config();
            repaint = true;
        }

        let (quit_clicked, rp) = self.btn_quit.handle_event(event, r.btn_quit, ctx);
        repaint |= rp;
        if quit_clicked {
            post_quit();
            return EventResponse::HANDLED;
        }

        let (gesture_toggled, rp) = self.sw_gesture.handle_event(event, r.sw_gesture, ctx);
        repaint |= rp;
        if gesture_toggled {
            let hwnd = *self.self_hwnd.borrow();
            let mut s = self.shared.borrow_mut();
            s.config.gesture.enabled = self.sw_gesture.checked;
            s.sync_hook_flags();
            s.save_config();
            drop(s);
            self.sync_ui_anim_timer(hwnd);
        }

        let (keyecho_toggled, rp) = self.sw_keyecho.handle_event(event, r.sw_keyecho, ctx);
        repaint |= rp;
        if keyecho_toggled {
            let hwnd = *self.self_hwnd.borrow();
            let mut s = self.shared.borrow_mut();
            s.config.key_echo_enabled = self.sw_keyecho.checked;
            s.sync_hook_flags();
            s.save_config();
            drop(s);
            self.sync_ui_anim_timer(hwnd);
        }

        let (findmouse_toggled, rp) = self.sw_findmouse.handle_event(event, r.sw_findmouse, ctx);
        repaint |= rp;
        if findmouse_toggled {
            let hwnd = *self.self_hwnd.borrow();
            let mut s = self.shared.borrow_mut();
            s.config.find_mouse_enabled = self.sw_findmouse.checked;
            s.sync_hook_flags();
            s.save_config();
            drop(s);
            self.sync_ui_anim_timer(hwnd);
        }

        let (pause_toggled, rp) = self.sw_paused.handle_event(event, r.sw_paused, ctx);
        repaint |= rp;
        if pause_toggled {
            let hwnd = *self.self_hwnd.borrow();
            let mut s = self.shared.borrow_mut();
            s.config.paused = self.sw_paused.checked;
            if s.config.paused {
                s.abort_active_gesture(hwnd);
            }
            s.sync_hook_flags();
            s.update_tray_tooltip();
            s.save_config();
            drop(s);
            self.sync_ui_anim_timer(hwnd);
        }

        // Mouse wheel turns pages smoothly inside unified History grid or tunes Monitor opacity
        if let Event::Wheel(w) = event {
            if self.right_tab == RightTab::History && r.right_card.contains(w.position) {
                let total_pages = {
                    let s = self.shared.borrow();
                    let items = collect_unified_items(
                        &s.history,
                        &s.clipboard_history,
                        self.history_category,
                        self.history_only_pinned,
                    );
                    items.len().div_ceil(9).max(1)
                };
                self.history_page = self.history_page.min(total_pages - 1);
                if w.delta_y < 0.0 && self.history_page + 1 < total_pages {
                    self.history_page += 1;
                    return EventResponse::HANDLED;
                } else if w.delta_y > 0.0 && self.history_page > 0 {
                    self.history_page -= 1;
                    return EventResponse::HANDLED;
                }
            } else if self.right_tab == RightTab::Monitor {
                let mr = build_monitor_tab_rects(r.right_card);
                if mr.opts[2].contains(w.position) {
                    let delta = if w.delta_y > 0.0 { 0.05 } else { -0.05 };
                    let mut s = self.shared.borrow_mut();
                    s.config.monitor.opacity = (s.config.monitor.opacity + delta).clamp(0.55, 0.98);
                    let cfg = s.config.monitor.clone();
                    s.monitor_state.borrow_mut().config = cfg.clone();
                    let hwnd = *self.self_hwnd.borrow();
                    s.mark_config_dirty(hwnd);
                    if let Some(ref mwin) = s.monitor_win {
                        mwin.invalidate();
                    }
                    return EventResponse::HANDLED;
                }
            } else if self.right_tab == RightTab::Ruler {
                let hwnd = *self.self_hwnd.borrow();
                let handled = {
                    let mut s = self.shared.borrow_mut();
                    let ok = handle_ruler_settings_wheel(
                        r.right_card,
                        w.position,
                        w.delta_y,
                        &mut s.config.ruler,
                    );
                    if ok {
                        s.mark_config_dirty(hwnd);
                    }
                    ok
                };
                if handled {
                    sync_ruler_if_open(&self.shared, hwnd);
                    return EventResponse::HANDLED;
                }
            }
        }

        // Keyboard / Char / IME / Wheel events inside Custom Gestures tab
        if self.right_tab == RightTab::Gestures
            && matches!(
                event,
                Event::Key(_) | Event::Char(_) | Event::Composition(_) | Event::Wheel(_)
            )
        {
            let outcome = {
                let mut s = self.shared.borrow_mut();
                handle_gestures_tab_event(event, r.right_card, &mut s.config.gesture, &mut self.gesture_tab)
            };
            let hwnd = *self.self_hwnd.borrow();
            self.sync_caret_timer(hwnd);
            match outcome {
                GestureTabOutcome::None => {}
                GestureTabOutcome::Repaint => return EventResponse::HANDLED,
                GestureTabOutcome::Toast(msg) => {
                    show_toast(&self.shared, hwnd, msg);
                    return EventResponse::HANDLED;
                }
                GestureTabOutcome::ConfigChanged(msg) => {
                    self.shared.borrow().save_config();
                    show_toast(&self.shared, hwnd, msg);
                    return EventResponse::HANDLED;
                }
            }
        }

        // Right-card tab switching, Custom Gestures, Rack/Monitor settings, & unified History interaction
        if let Event::Mouse(m) = event {
            let hot_id = |p: Point| -> u64 {
                if r.tab_gestures.contains(p) {
                    return 1;
                }
                if r.tab_history.contains(p) {
                    return 2;
                }
                if r.tab_rack.contains(p) {
                    return 3;
                }
                if r.tab_monitor.contains(p) {
                    return 4;
                }
                if r.tab_ruler.contains(p) {
                    return 5;
                }
                if r.title_mon_pill.contains(p) {
                    return 7;
                }
                if r.btn_drawer_toggle.contains(p) {
                    return 8;
                }
                for (i, x) in r.sw_rows.iter().enumerate() {
                    if x.contains(p) {
                        return 20 + i as u64;
                    }
                }
                0
            };
            if matches!(m.kind, MouseEventKind::Move) {
                self.cursor_pos = Some(m.position);
                let h_id = hot_id(m.position);
                let now_hot = h_id != 0;
                let now_right = r.right_card.contains(m.position);

                let mut right_sig: u64 = 0;
                if now_hot {
                    ctx.push_command(WindowCommand::SetCursor(zui_core::CursorIcon::Pointer));
                } else if self.right_tab == RightTab::Gestures && now_right {
                    let cur = {
                        let s = self.shared.borrow();
                        cursor_for_gestures_tab(r.right_card, &s.config.gesture, &self.gesture_tab, m.position)
                    };
                    ctx.push_command(WindowCommand::SetCursor(cur));
                    right_sig = (((m.position.x as i32 / 8) as u64) << 16)
                        ^ ((m.position.y as i32 / 8) as u64)
                        ^ 0x1000_0000;
                } else if self.right_tab == RightTab::Monitor && now_right {
                    let mr = build_monitor_tab_rects(r.right_card);
                    let id = if mr.btn_toggle.contains(m.position) {
                        1
                    } else if mr.btn_layout.contains(m.position) {
                        2
                    } else if let Some(i) = mr.metric_pills.iter().position(|x| x.contains(m.position)) {
                        20 + i as u64
                    } else {
                        mr.opts
                            .iter()
                            .position(|x| x.contains(m.position))
                            .map(|i| 10 + i as u64)
                            .unwrap_or(0)
                    };
                    right_sig = id;
                    ctx.push_command(WindowCommand::SetCursor(if id != 0 {
                        zui_core::CursorIcon::Pointer
                    } else {
                        zui_core::CursorIcon::Default
                    }));
                } else if self.right_tab == RightTab::Rack && now_right {
                    let rr = build_rack_tab_rects(r.right_card);
                    let id = if rr.btn_toggle.contains(m.position) {
                        1
                    } else if rr.btn_clear.contains(m.position) {
                        2
                    } else if let Some(i) = rr.toggles.iter().position(|x| x.contains(m.position)) {
                        10 + i as u64
                    } else if let Some(i) = rr.themes.iter().position(|x| x.contains(m.position)) {
                        20 + i as u64
                    } else if let Some(i) = rr.sizes.iter().position(|x| x.contains(m.position)) {
                        30 + i as u64
                    } else if let Some(i) = rr.modes.iter().position(|x| x.contains(m.position)) {
                        40 + i as u64
                    } else {
                        0
                    };
                    right_sig = id;
                    ctx.push_command(WindowCommand::SetCursor(if id != 0 {
                        zui_core::CursorIcon::Pointer
                    } else {
                        zui_core::CursorIcon::Default
                    }));
                } else if self.right_tab == RightTab::Ruler && now_right {
                    let id = ruler_settings_hover_id(r.right_card, m.position) as u64;
                    right_sig = id;
                    ctx.push_command(WindowCommand::SetCursor(if id != 0 {
                        zui_core::CursorIcon::Pointer
                    } else {
                        zui_core::CursorIcon::Default
                    }));
                } else if self.right_tab == RightTab::History && now_right {
                    {
                        let s = self.shared.borrow();
                        let h_key = (
                            s.history.revision(),
                            s.clipboard_history.revision(),
                            self.history_category,
                            self.history_only_pinned,
                        );
                        if self.cached_history_key != Some(h_key) {
                            self.cached_history_items = collect_unified_items(
                                &s.history,
                                &s.clipboard_history,
                                self.history_category,
                                self.history_only_pinned,
                            );
                            self.cached_history_key = Some(h_key);
                        }
                    }
                    let hlayout = build_unified_layout(
                        r.right_card,
                        &self.cached_history_items,
                        self.history_page,
                    );
                    let hit = hit_test_unified_history(&hlayout, m.position);
                    right_sig = hover_signature_unified_history(&hlayout, m.position);
                    ctx.push_command(WindowCommand::SetCursor(if hit.is_some() {
                        zui_core::CursorIcon::Pointer
                    } else {
                        zui_core::CursorIcon::Default
                    }));
                } else {
                    ctx.push_command(WindowCommand::SetCursor(zui_core::CursorIcon::Default));
                }

                let combined_sig = (h_id << 40) | (right_sig & 0x00FF_FFFF_FFFF);
                if combined_sig != self.last_hover_sig {
                    self.last_hover_sig = combined_sig;
                    repaint = true;
                }
            } else if matches!(m.kind, MouseEventKind::Leave) {
                self.last_hover_sig = 0;
                if self.cursor_pos.take().is_some() {
                    repaint = true;
                }
            }

            // Forward mouse interactions (including drag drawing on the trajectory pad) to Gestures tab
            if self.right_tab == RightTab::Gestures
                && (self.gesture_tab.is_editing() || r.right_card.contains(m.position))
                && !r.tab_gestures.contains(m.position)
                && !r.tab_rack.contains(m.position)
                && !r.tab_monitor.contains(m.position)
                && !r.tab_ruler.contains(m.position)
                && !r.tab_history.contains(m.position)
                && !r.titlebar.contains(m.position)
            {
                let outcome = {
                    let mut s = self.shared.borrow_mut();
                    handle_gestures_tab_event(event, r.right_card, &mut s.config.gesture, &mut self.gesture_tab)
                };
                let hwnd = *self.self_hwnd.borrow();
                match outcome {
                    GestureTabOutcome::None => {}
                    GestureTabOutcome::Repaint => return EventResponse::HANDLED,
                    GestureTabOutcome::Toast(msg) => {
                        show_toast(&self.shared, hwnd, msg);
                        return EventResponse::HANDLED;
                    }
                    GestureTabOutcome::ConfigChanged(msg) => {
                        self.shared.borrow().save_config();
                        show_toast(&self.shared, hwnd, msg);
                        return EventResponse::HANDLED;
                    }
                }
            }

            if let MouseEventKind::Down(MouseButton::Left) = m.kind {
                if r.btn_drawer_toggle.contains(m.position) {
                    self.drawer_open = true;
                    let hwnd = *self.self_hwnd.borrow();
                    self.refresh_data_dir_size(hwnd);
                    self.sync_ui_anim_timer(hwnd);
                    return EventResponse::HANDLED;
                }
                if r.title_mon_pill.contains(m.position) {
                    if self.right_tab == RightTab::History {
                        let mut s = self.shared.borrow_mut();
                        s.history.clear_thumbnails();
                        s.clipboard_history.clear_thumbnails();
                    }
                    self.right_tab = RightTab::Monitor;
                    self.clear_confirm_until = None;
                    return EventResponse::HANDLED;
                }
                // Click anywhere on a left-sidebar switch row to toggle (not just the tiny switch knob!)
                if r.sw_rows[0].contains(m.position) && !r.sw_gesture.contains(m.position) {
                    let hwnd = *self.self_hwnd.borrow();
                    let mut s = self.shared.borrow_mut();
                    s.config.gesture.enabled = !s.config.gesture.enabled;
                    self.sw_gesture.checked = s.config.gesture.enabled;
                    s.sync_hook_flags();
                    s.save_config();
                    drop(s);
                    self.sync_ui_anim_timer(hwnd);
                    return EventResponse::HANDLED;
                }
                if r.sw_rows[1].contains(m.position) && !r.sw_keyecho.contains(m.position) {
                    let hwnd = *self.self_hwnd.borrow();
                    let mut s = self.shared.borrow_mut();
                    s.config.key_echo_enabled = !s.config.key_echo_enabled;
                    self.sw_keyecho.checked = s.config.key_echo_enabled;
                    s.sync_hook_flags();
                    s.save_config();
                    drop(s);
                    self.sync_ui_anim_timer(hwnd);
                    return EventResponse::HANDLED;
                }
                if r.sw_rows[2].contains(m.position) && !r.sw_findmouse.contains(m.position) {
                    let hwnd = *self.self_hwnd.borrow();
                    let mut s = self.shared.borrow_mut();
                    s.config.find_mouse_enabled = !s.config.find_mouse_enabled;
                    self.sw_findmouse.checked = s.config.find_mouse_enabled;
                    s.sync_hook_flags();
                    s.save_config();
                    drop(s);
                    self.sync_ui_anim_timer(hwnd);
                    return EventResponse::HANDLED;
                }
                if r.sw_rows[3].contains(m.position) && !r.sw_paused.contains(m.position) {
                    let hwnd = *self.self_hwnd.borrow();
                    let mut s = self.shared.borrow_mut();
                    s.config.paused = !s.config.paused;
                    self.sw_paused.checked = s.config.paused;
                    if s.config.paused {
                        s.abort_active_gesture(hwnd);
                    }
                    s.sync_hook_flags();
                    s.update_tray_tooltip();
                    s.save_config();
                    drop(s);
                    self.sync_ui_anim_timer(hwnd);
                    return EventResponse::HANDLED;
                }
                if r.tab_gestures.contains(m.position) {
                    if self.right_tab == RightTab::History {
                        let mut s = self.shared.borrow_mut();
                        s.history.clear_thumbnails();
                        s.clipboard_history.clear_thumbnails();
                    }
                    self.right_tab = RightTab::Gestures;
                    return EventResponse::HANDLED;
                }
                if r.tab_history.contains(m.position) {
                    self.right_tab = RightTab::History;
                    return EventResponse::HANDLED;
                }
                if r.tab_rack.contains(m.position) {
                    if self.right_tab == RightTab::History {
                        let mut s = self.shared.borrow_mut();
                        s.history.clear_thumbnails();
                        s.clipboard_history.clear_thumbnails();
                    }
                    self.right_tab = RightTab::Rack;
                    return EventResponse::HANDLED;
                }
                if r.tab_monitor.contains(m.position) {
                    if self.right_tab == RightTab::History {
                        let mut s = self.shared.borrow_mut();
                        s.history.clear_thumbnails();
                        s.clipboard_history.clear_thumbnails();
                    }
                    self.right_tab = RightTab::Monitor;
                    return EventResponse::HANDLED;
                }
                if r.tab_ruler.contains(m.position) {
                    if self.right_tab == RightTab::History {
                        let mut s = self.shared.borrow_mut();
                        s.history.clear_thumbnails();
                        s.clipboard_history.clear_thumbnails();
                    }
                    self.right_tab = RightTab::Ruler;
                    return EventResponse::HANDLED;
                }
                if self.right_tab == RightTab::Ruler && r.right_card.contains(m.position) {
                    let hwnd = *self.self_hwnd.borrow();
                    let wa = primary_work_area_or_default();
                    let outcome = {
                        let mut s = self.shared.borrow_mut();
                        let res = handle_ruler_settings_click(
                            r.right_card,
                            m.position,
                            &mut s.config.ruler,
                            wa,
                        );
                        if matches!(
                            res,
                            RulerSettingsClickOutcome::ResetPosition
                                | RulerSettingsClickOutcome::ConfigChanged
                        ) {
                            s.mark_config_dirty(hwnd);
                        }
                        res
                    };
                    match outcome {
                        RulerSettingsClickOutcome::None => {}
                        RulerSettingsClickOutcome::ToggleEnabled => {
                            let next = !self.shared.borrow().config.ruler.enabled;
                            set_ruler_enabled(&self.shared, hwnd, next);
                            return EventResponse::HANDLED;
                        }
                        RulerSettingsClickOutcome::ResetPosition => {
                            if self.shared.borrow().config.ruler.enabled {
                                sync_ruler_if_open(&self.shared, hwnd);
                            }
                            show_toast(&self.shared, hwnd, "标尺位置已重置为屏幕居中");
                            return EventResponse::HANDLED;
                        }
                        RulerSettingsClickOutcome::ConfigChanged => {
                            sync_ruler_if_open(&self.shared, hwnd);
                            return EventResponse::HANDLED;
                        }
                    }
                }
                if self.right_tab == RightTab::Monitor && r.right_card.contains(m.position) {
                    let mr = build_monitor_tab_rects(r.right_card);
                    let mut changed = false;
                    let mut warn_min_one = false;
                    {
                        let mut s = self.shared.borrow_mut();
                        if let Some(m_idx) =
                            mr.metric_pills.iter().position(|x| x.contains(m.position))
                        {
                            let cur_val = match m_idx {
                                0 => s.config.monitor.show_cpu_usage,
                                1 => s.config.monitor.show_ram,
                                2 => s.config.monitor.show_vram,
                                3 => s.config.monitor.show_net,
                                4 => s.config.monitor.show_cpu_temp,
                                _ => s.config.monitor.show_gpu_temp,
                            };
                            if cur_val && s.config.monitor.visible_metric_count() <= 1 {
                                warn_min_one = true;
                            } else {
                                match m_idx {
                                    0 => s.config.monitor.show_cpu_usage = !cur_val,
                                    1 => s.config.monitor.show_ram = !cur_val,
                                    2 => s.config.monitor.show_vram = !cur_val,
                                    3 => s.config.monitor.show_net = !cur_val,
                                    4 => s.config.monitor.show_cpu_temp = !cur_val,
                                    _ => s.config.monitor.show_gpu_temp = !cur_val,
                                }
                                changed = true;
                            }
                        } else if mr.btn_toggle.contains(m.position) {
                            s.config.monitor.enabled = !s.config.monitor.enabled;
                            changed = true;
                        } else if mr.btn_layout.contains(m.position) {
                            s.config.monitor.compact_mode = !s.config.monitor.compact_mode;
                            changed = true;
                        } else if mr.opts[0].contains(m.position) {
                            s.config.monitor.click_through = !s.config.monitor.click_through;
                            changed = true;
                        } else if mr.opts[1].contains(m.position) {
                            s.config.monitor.exclude_from_capture =
                                !s.config.monitor.exclude_from_capture;
                            changed = true;
                        } else if mr.opts[2].contains(m.position) {
                            let cur = s.config.monitor.opacity;
                            s.config.monitor.opacity = if cur < 0.82 {
                                0.88
                            } else if cur < 0.92 {
                                0.96
                            } else {
                                0.75
                            };
                            changed = true;
                        } else if mr.opts[3].contains(m.position) {
                            let wa = Win32WindowManager
                                .primary_work_area()
                                .unwrap_or_else(|_| Rect::new(0.0, 0.0, 1920.0, 1040.0));
                            s.config.monitor.enabled = true;
                            let mut cfg = s.config.monitor.clone();
                            if let Some(ref mwin) = s.monitor_win {
                                reset_monitor_position(mwin, &mut cfg, wa);
                            }
                            s.config.monitor = cfg;
                            changed = true;
                        }
                        if changed {
                            let cfg = s.config.monitor.clone();
                            s.monitor_state.borrow_mut().config = cfg.clone();
                            let moved = s
                                .monitor_win
                                .as_ref()
                                .and_then(|mwin| sync_monitor_window(mwin, &cfg));
                            if let Some((nx, ny)) = moved {
                                s.config.monitor.pos_x = Some(nx);
                                s.config.monitor.pos_y = Some(ny);
                                s.monitor_state.borrow_mut().config.pos_x = Some(nx);
                                s.monitor_state.borrow_mut().config.pos_y = Some(ny);
                            }
                            s.save_config();
                        }
                    }
                    if warn_min_one {
                        let hwnd = *self.self_hwnd.borrow();
                        show_toast(&self.shared, hwnd, "至少保留 1 项监控指标");
                        return EventResponse::HANDLED;
                    }
                    if changed {
                        return EventResponse::HANDLED;
                    }
                }
                if self.right_tab == RightTab::Rack && r.right_card.contains(m.position) {
                    let rr = build_rack_tab_rects(r.right_card);
                    let hwnd = *self.self_hwnd.borrow();
                    if rr.btn_toggle.contains(m.position) {
                        let (ctrl, win_opt) = {
                            let s = self.shared.borrow();
                            (Rc::clone(&s.rack_ctrl), s.rack_win.clone())
                        };
                        if let Some(win) = win_opt {
                            ctrl.borrow_mut().toggle(&win);
                            let enabled = ctrl.borrow().config.enabled;
                            let mut s = self.shared.borrow_mut();
                            s.config.rack.enabled = enabled;
                            s.save_config();
                        }
                        return EventResponse::HANDLED;
                    }
                    if rr.btn_clear.contains(m.position) {
                        let (ctrl, win_opt) = {
                            let s = self.shared.borrow();
                            (Rc::clone(&s.rack_ctrl), s.rack_win.clone())
                        };
                        let removed = ctrl.borrow_mut().store.clear_all();
                        if let Some(win) = win_opt {
                            win.invalidate();
                        }
                        show_toast(
                            &self.shared,
                            hwnd,
                            format!("已清空晾衣架上的 {removed} 张卡片"),
                        );
                        return EventResponse::HANDLED;
                    }
                    let mut config_changed = false;
                    {
                        let mut s = self.shared.borrow_mut();
                        if rr.toggles[0].contains(m.position) {
                            s.config.rack.enabled = !s.config.rack.enabled;
                            config_changed = true;
                        } else if rr.toggles[1].contains(m.position) {
                            s.config.rack.auto_capture = !s.config.rack.auto_capture;
                            config_changed = true;
                        } else if rr.toggles[2].contains(m.position) {
                            s.config.rack.hide_envelope = !s.config.rack.hide_envelope;
                            config_changed = true;
                        } else if rr.toggles[3].contains(m.position) {
                            s.config.rack.hide_basket = !s.config.rack.hide_basket;
                            config_changed = true;
                        } else {
                            for i in 0..4 {
                                if rr.themes[i].contains(m.position) {
                                    s.config.rack.theme = i as u8;
                                    config_changed = true;
                                }
                            }
                            for i in 0..3 {
                                if rr.sizes[i].contains(m.position) {
                                    s.config.rack.size = i as u8;
                                    config_changed = true;
                                }
                                if rr.modes[i].contains(m.position) {
                                    s.config.rack.display_mode = i as u8;
                                    config_changed = true;
                                }
                            }
                        }
                        if config_changed {
                            let new_cfg = s.config.rack.clone();
                            s.save_config();
                            let win_opt = s.rack_win.clone();
                            let mut rc = s.rack_ctrl.borrow_mut();
                            let prev_mode = rc.config.display_mode;
                            let prev_size = rc.config.size;
                            rc.config = new_cfg.clone();
                            if let Some(win) = win_opt {
                                if prev_size != new_cfg.size {
                                    resize_rack_window_height(&win, &rc, rc.tall_canvas);
                                }
                                if !new_cfg.enabled {
                                    rc.retract_now(&win);
                                } else if new_cfg.display_mode == 1 {
                                    rc.expand_now(&win);
                                } else if prev_mode == 1 && rc.expanded {
                                    rc.retract_now(&win);
                                } else {
                                    win.invalidate();
                                }
                            }
                        }
                    }
                    if config_changed {
                        return EventResponse::HANDLED;
                    }
                }
                if self.right_tab == RightTab::History && r.right_card.contains(m.position) {
                    let items = {
                        let s = self.shared.borrow();
                        collect_unified_items(
                            &s.history,
                            &s.clipboard_history,
                            self.history_category,
                            self.history_only_pinned,
                        )
                    };
                    let hlayout = build_unified_layout(r.right_card, &items, self.history_page);
                    if let Some(action) = hit_test_unified_history(&hlayout, m.position) {
                        let hwnd = *self.self_hwnd.borrow();
                        match action {
                            HistoryClickAction::SwitchCategory(cat) => {
                                self.history_category = cat;
                                self.history_page = 0;
                                self.clear_confirm_until = None;
                            }
                            HistoryClickAction::TogglePinnedFilter => {
                                self.history_only_pinned = !self.history_only_pinned;
                                self.history_page = 0;
                                self.clear_confirm_until = None;
                            }
                            HistoryClickAction::PrevPage => {
                                self.history_page = hlayout.page.saturating_sub(1);
                                self.clear_confirm_until = None;
                            }
                            HistoryClickAction::NextPage => {
                                self.history_page = (hlayout.page + 1).min(hlayout.total_pages - 1);
                                self.clear_confirm_until = None;
                            }
                            HistoryClickAction::ClearCurrent => {
                                let now = Instant::now();
                                if self.clear_confirm_until.is_some_and(|until| now < until) {
                                    self.clear_confirm_until = None;
                                    let mut s = self.shared.borrow_mut();
                                    match self.history_category {
                                        HistoryCategory::Clipboard => {
                                            s.clipboard_history.clear_unpinned();
                                            s.last_status = "已清空未固定的剪切板历史".into();
                                        }
                                        HistoryCategory::All => {
                                            s.history.clear();
                                            s.clipboard_history.clear_unpinned();
                                            s.last_status = "已清空全部未固定历史".into();
                                        }
                                        _ => {
                                            s.history.clear();
                                            s.last_status = "已清空截图 / 贴图历史".into();
                                        }
                                    }
                                    self.history_page = 0;
                                } else {
                                    self.clear_confirm_until =
                                        Some(now + Duration::from_secs(4));
                                    unsafe {
                                        let _ = SetTimer(Some(hwnd), TIMER_CLEAR_CONFIRM, 4100, None);
                                    }
                                    show_toast(
                                        &self.shared,
                                        hwnd,
                                        "再次点击「确认清空？」以清空历史（4 秒内有效）",
                                    );
                                }
                            }
                            HistoryClickAction::Delete(src) => {
                                let mut s = self.shared.borrow_mut();
                                match src {
                                    HistoryItemSource::Capture(id) => {
                                        s.history.remove(id);
                                    }
                                    HistoryItemSource::Clipboard(id) => {
                                        s.clipboard_history.remove(id);
                                    }
                                }
                                let rem = collect_unified_items(
                                    &s.history,
                                    &s.clipboard_history,
                                    self.history_category,
                                    self.history_only_pinned,
                                );
                                let max_p = rem.len().div_ceil(9).max(1) - 1;
                                self.history_page = self.history_page.min(max_p);
                                s.last_status = "已删除该条历史记录".into();
                            }
                            HistoryClickAction::ToggleStar(HistoryItemSource::Clipboard(id)) => {
                                let mut s = self.shared.borrow_mut();
                                s.clipboard_history.toggle_pin(id);
                                let rem = collect_unified_items(
                                    &s.history,
                                    &s.clipboard_history,
                                    self.history_category,
                                    self.history_only_pinned,
                                );
                                let max_p = rem.len().div_ceil(9).max(1) - 1;
                                self.history_page = self.history_page.min(max_p);
                                s.last_status = "已更新固定状态".into();
                            }
                            HistoryClickAction::ToggleStar(_) => {}
                            HistoryClickAction::ShowQr(HistoryItemSource::Clipboard(id)) => {
                                let text_opt = self
                                    .shared
                                    .borrow()
                                    .clipboard_history
                                    .entry_by_id(id)
                                    .and_then(|e| match &e.kind {
                                        ClipboardEntryKind::Text { text, .. } => Some(text.clone()),
                                        _ => None,
                                    });
                                if let Some(t) = text_opt {
                                    spawn_qr_popup(Rc::clone(&self.shared), hwnd, &t);
                                }
                            }
                            HistoryClickAction::ShowQr(_) => {}
                            HistoryClickAction::HangOnRack(src) => match src {
                                HistoryItemSource::Capture(id) => {
                                    let job = {
                                        let s = self.shared.borrow();
                                        s.history.entry_by_id(id).map(|e| {
                                            let mut rc = s.rack_ctrl.borrow_mut();
                                            let rack_dir = rc.store.base_dir().to_path_buf();
                                            let rack_id = rc.store.alloc_id();
                                            (
                                                s.bg_tx.clone(),
                                                s.history.base_dir().join(&e.file_name),
                                                rack_dir,
                                                rack_id,
                                            )
                                        })
                                    };
                                    if let Some((tx, img_path, rack_dir, rack_id)) = job {
                                        let hwnd_raw = hwnd.0 as isize;
                                        thread::spawn(move || match ScreenshotImage::load_png(&img_path) {
                                            Ok(img) => {
                                                if let Ok((item, thumb)) =
                                                    RackStore::write_image_files(
                                                        &rack_dir,
                                                        rack_id,
                                                        &img,
                                                        String::new(),
                                                    )
                                                {
                                                    send_bg_completion(
                                                        &tx,
                                                        hwnd_raw,
                                                        BgCompletion::RackImageReady {
                                                            item,
                                                            thumb,
                                                            force_enable: true,
                                                            toast: Some("已将图片挂上悬浮晾衣架".into()),
                                                        },
                                                    );
                                                }
                                            }
                                            Err(e) => send_bg_completion(
                                                &tx,
                                                hwnd_raw,
                                                BgCompletion::Toast(format!("上绳失败: {e}")),
                                            ),
                                        });
                                    }
                                }
                                HistoryItemSource::Clipboard(id) => {
                                    let entry_opt = self
                                        .shared
                                        .borrow()
                                        .clipboard_history
                                        .entry_by_id(id)
                                        .cloned();
                                    if let Some(entry) = entry_opt {
                                        match entry.kind {
                                            ClipboardEntryKind::Text { text, .. } => {
                                                let (ctrl, win_opt) = {
                                                    let mut s = self.shared.borrow_mut();
                                                    if !s.config.rack.enabled {
                                                        s.config.rack.enabled = true;
                                                        s.save_config();
                                                    }
                                                    (Rc::clone(&s.rack_ctrl), s.rack_win.clone())
                                                };
                                                let item_id = {
                                                    let mut rc = ctrl.borrow_mut();
                                                    if !rc.config.enabled {
                                                        rc.config.enabled = true;
                                                    }
                                                    rc.store
                                                        .add_text(&text)
                                                        .and_then(|idx| rc.store.items().get(idx).map(|i| i.id))
                                                };
                                                if let (Some(id), Some(win)) = (item_id, win_opt) {
                                                    ctrl.borrow_mut().notify_new_card(id, &win);
                                                }
                                                show_toast(&self.shared, hwnd, "已将文字挂上悬浮晾衣架");
                                            }
                                            ClipboardEntryKind::Image { file_name, .. } => {
                                                let (tx, img_path, rack_dir, rack_id) = {
                                                    let s = self.shared.borrow();
                                                    let mut rc = s.rack_ctrl.borrow_mut();
                                                    let rack_dir = rc.store.base_dir().to_path_buf();
                                                    let rack_id = rc.store.alloc_id();
                                                    (
                                                        s.bg_tx.clone(),
                                                        s.clipboard_history.base_dir().join(file_name),
                                                        rack_dir,
                                                        rack_id,
                                                    )
                                                };
                                                let hwnd_raw = hwnd.0 as isize;
                                                thread::spawn(move || {
                                                    if let Ok(img) = ScreenshotImage::load_png(&img_path) {
                                                        if let Ok((item, thumb)) =
                                                            RackStore::write_image_files(
                                                                &rack_dir,
                                                                rack_id,
                                                                &img,
                                                                String::new(),
                                                            )
                                                        {
                                                            send_bg_completion(
                                                                &tx,
                                                                hwnd_raw,
                                                                BgCompletion::RackImageReady {
                                                                    item,
                                                                    thumb,
                                                                    force_enable: true,
                                                                    toast: Some("已将图片挂上悬浮晾衣架".into()),
                                                                },
                                                            );
                                                        }
                                                    }
                                                });
                                            }
                                        }
                                    }
                                }
                            },
                            HistoryClickAction::Copy(src) => match src {
                                HistoryItemSource::Capture(id) => {
                                    let (tx, path_opt) = {
                                        let s = self.shared.borrow();
                                        let p = s
                                            .history
                                            .entry_by_id(id)
                                            .map(|e| s.history.base_dir().join(&e.file_name));
                                        (s.bg_tx.clone(), p)
                                    };
                                    if let Some(path) = path_opt {
                                        let hwnd_raw = hwnd.0 as isize;
                                        thread::spawn(move || {
                                            let msg = match ScreenshotImage::load_png(&path) {
                                                Ok(img) => {
                                                    let _ = copy_bgra_to_clipboard(
                                                        img.width, img.height, &img.bgra,
                                                    );
                                                    format!("已复制图片 ({}×{})", img.width, img.height)
                                                }
                                                Err(e) => format!("读取图片失败: {e}"),
                                            };
                                            send_bg_completion(&tx, hwnd_raw, BgCompletion::Toast(msg));
                                        });
                                    }
                                }
                                HistoryItemSource::Clipboard(id) => {
                                    let entry_opt = self
                                        .shared
                                        .borrow()
                                        .clipboard_history
                                        .entry_by_id(id)
                                        .cloned();
                                    if let Some(entry) = entry_opt {
                                        match entry.kind {
                                            ClipboardEntryKind::Text { text, .. } => {
                                                let _ = set_clipboard_text(&text);
                                                show_toast(&self.shared, hwnd, "已复制历史文本到剪贴板");
                                            }
                                            ClipboardEntryKind::Image { file_name, .. } => {
                                                let (tx, path) = {
                                                    let s = self.shared.borrow();
                                                    (
                                                        s.bg_tx.clone(),
                                                        s.clipboard_history.base_dir().join(file_name),
                                                    )
                                                };
                                                let hwnd_raw = hwnd.0 as isize;
                                                thread::spawn(move || {
                                                    let msg = match ScreenshotImage::load_png(&path) {
                                                        Ok(img) => {
                                                            let _ = copy_bgra_to_clipboard(
                                                                img.width, img.height, &img.bgra,
                                                            );
                                                            format!(
                                                                "已复制图片 ({}×{})",
                                                                img.width, img.height
                                                            )
                                                        }
                                                        Err(e) => format!("读取图片失败: {e}"),
                                                    };
                                                    send_bg_completion(
                                                        &tx,
                                                        hwnd_raw,
                                                        BgCompletion::Toast(msg),
                                                    );
                                                });
                                            }
                                        }
                                    }
                                }
                            },
                            HistoryClickAction::PinToScreen(src) => {
                                let (tx, info_opt) = {
                                    let s = self.shared.borrow();
                                    let info = match src {
                                        HistoryItemSource::Capture(id) => {
                                            s.history.entry_by_id(id).map(|e| {
                                                (
                                                    s.history.base_dir().join(&e.file_name),
                                                    e.screen_x,
                                                    e.screen_y,
                                                )
                                            })
                                        }
                                        HistoryItemSource::Clipboard(id) => s
                                            .clipboard_history
                                            .entry_by_id(id)
                                            .and_then(|e| match &e.kind {
                                                ClipboardEntryKind::Image { file_name, .. } => Some((
                                                    s.clipboard_history.base_dir().join(file_name),
                                                    None,
                                                    None,
                                                )),
                                                _ => None,
                                            }),
                                    };
                                    (s.bg_tx.clone(), info)
                                };
                                if let Some((path, sx, sy)) = info_opt {
                                    let cursor = Win32WindowManager
                                        .cursor_position()
                                        .unwrap_or(Point::new(320.0, 200.0));
                                    let px = sx.unwrap_or((cursor.x - 80.0).max(40.0) as i32);
                                    let py = sy.unwrap_or((cursor.y - 60.0).max(40.0) as i32);
                                    let hwnd_raw = hwnd.0 as isize;
                                    thread::spawn(move || match ScreenshotImage::load_png(&path) {
                                        Ok(img) => send_bg_completion(
                                            &tx,
                                            hwnd_raw,
                                            BgCompletion::Pin {
                                                image: img,
                                                screen_x: px,
                                                screen_y: py,
                                                record_history: false,
                                            },
                                        ),
                                        Err(e) => send_bg_completion(
                                            &tx,
                                            hwnd_raw,
                                            BgCompletion::Toast(format!("加载贴图失败: {e}")),
                                        ),
                                    });
                                }
                            }
                        }
                        return EventResponse::HANDLED;
                    }
                }
            }
        }

        if let Event::Mouse(m) = event {
            if let MouseEventKind::Down(MouseButton::Left) = m.kind {
                if r.titlebar.contains(m.position)
                    && !r.btn_close.contains(m.position)
                    && !r.btn_min.contains(m.position)
                {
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

    fn on_close_requested(&mut self) -> bool {
        if self.right_tab == RightTab::History {
            self.right_tab = RightTab::Gestures;
        }
        {
            let mut s = self.shared.borrow_mut();
            s.history.clear_thumbnails();
            s.clipboard_history.clear_thumbnails();
        }
        // Schedule post-hide GC, arm one-shot 30s idle trim, and park sampler + caret timer.
        let hwnd = *self.self_hwnd.borrow();
        self.idle_trimmed = false;
        self.caret_timer_armed = false;
        self.cached_history_key = None;
        self.cached_history_items.clear();
        {
            let s = self.shared.borrow();
            let (lock, cvar) = &*s.monitor_wake;
            if let Ok(mut active) = lock.lock() {
                *active = s.config.monitor.enabled;
                cvar.notify_all();
            }
        }
        unsafe {
            let _ = SetTimer(Some(hwnd), TIMER_IDLE_TRIM, 30_000, None);
            let _ = KillTimer(Some(hwnd), TIMER_RACK_EDGE);
        }
        schedule_gc(hwnd);
        true
    }

    fn on_timer(&mut self, hwnd: HWND, timer_id: usize) -> bool {
        if timer_id == TIMER_CONFIG_SAVE {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_CONFIG_SAVE);
            }
            self.shared.borrow_mut().flush_config_if_dirty();
            return false;
        }
        if timer_id == TIMER_CLEAR_CONFIRM {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_CLEAR_CONFIRM);
            }
            if self.clear_confirm_until.take().is_some() {
                return true;
            }
            return false;
        }
        if timer_id == TIMER_DOUBLE_COPY_POPUP {
            let Some((seq_before, retries_left)) = self.pending_double_copy else {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_DOUBLE_COPY_POPUP);
                }
                return false;
            };
            let seq_now = clipboard_sequence_number();
            if seq_now == seq_before {
                if retries_left > 1 {
                    self.pending_double_copy = Some((seq_before, retries_left - 1));
                    return false;
                }
                // Clipboard never updated (e.g. Ctrl+C interrupt in terminal): ignore silently.
                self.pending_double_copy = None;
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_DOUBLE_COPY_POPUP);
                }
                return false;
            }
            self.pending_double_copy = None;
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_DOUBLE_COPY_POPUP);
            }
            let can_open = {
                let s = self.shared.borrow();
                let excluded = Win32WindowManager
                    .foreground_process_name()
                    .ok()
                    .flatten()
                    .map(|p| s.config.is_process_excluded(&p))
                    .unwrap_or(false);
                !s.config.paused
                    && s.config.quick_fill.enabled
                    && !excluded
                    && !s.screenshot_active
                    && s.active_long_screenshot.is_none()
                    && s.active_long_preview.is_none()
            };
            if can_open {
                open_quick_fill_picker(Rc::clone(&self.shared), hwnd);
            }
            return false;
        }
        if timer_id == TIMER_UI_ANIM {
            let now = Instant::now();
            let dt = (now - self.ui_anim_last_tick).as_secs_f32().clamp(0.004, 0.05);
            self.ui_anim_last_tick = now;

            let drawer_target = if self.drawer_open { 1.0 } else { 0.0 };
            let diff = drawer_target - self.drawer_progress;
            if diff.abs() < 0.005 {
                self.drawer_progress = drawer_target;
            } else {
                let step = (dt / 0.18).clamp(0.02, 1.0);
                if diff > 0.0 {
                    self.drawer_progress = (self.drawer_progress + step).min(1.0);
                } else {
                    self.drawer_progress = (self.drawer_progress - step).max(0.0);
                }
            }
            let _ = self.sw_gesture.step_anim(dt);
            let _ = self.sw_keyecho.step_anim(dt);
            let _ = self.sw_findmouse.step_anim(dt);
            let _ = self.sw_paused.step_anim(dt);
            let _ = self.sw_autostart.step_anim(dt);
            self.sync_ui_anim_timer(hwnd);
            return true;
        }
        if timer_id == TIMER_IDLE_TRIM {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_IDLE_TRIM);
            }
            let evicted_ocr = evict_ppocr_if_idle(Duration::from_secs(30));
            let idle_for_trim = {
                let s = self.shared.borrow();
                !s.screenshot_active
                    && s.active_long_screenshot.is_none()
                    && s.active_long_preview.is_none()
            };
            let settings_hidden = unsafe { !IsWindowVisible(hwnd).as_bool() };
            if idle_for_trim && (evicted_ocr || (settings_hidden && !self.idle_trimmed)) {
                {
                    let s = self.shared.borrow();
                    let mut rc = s.rack_ctrl.borrow_mut();
                    if !rc.expanded {
                        rc.store.clear_thumbnails();
                    }
                }
                trim_shared_gpu_memory();
                trim_process_working_set();
                if settings_hidden {
                    self.idle_trimmed = true;
                }
            }
            return false;
        }
        if timer_id != TIMER_RACK_EDGE {
            return false;
        }
        let settings_hidden = unsafe { !IsWindowVisible(hwnd).as_bool() };
        let caret_active = !settings_hidden
            && self.right_tab == RightTab::Gestures
            && self.gesture_tab.needs_caret_blink();
        if !caret_active {
            self.caret_timer_armed = false;
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_RACK_EDGE);
            }
            return false;
        }
        let mut need_repaint = false;
        if let Some(ref ed) = self.gesture_tab.editor {
            let phase = (ed.caret_epoch.elapsed().as_millis() / 530) % 2 == 0;
            if phase != self.last_caret_phase {
                self.last_caret_phase = phase;
                need_repaint = true;
            }
        }
        need_repaint
    }

    fn on_custom_message(&mut self, hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> bool {
        if msg == WM_CLIPBOARDUPDATE {
            let seq = clipboard_sequence_number();
            let already_seen = {
                let mut s = self.shared.borrow_mut();
                if seq != 0 && s.last_clip_seq == seq {
                    true
                } else {
                    s.last_clip_seq = seq;
                    false
                }
            };
            if already_seen {
                return true;
            }

            if let Ok(Some(text)) = get_clipboard_text() {
                if !text.trim().is_empty() {
                    let changed = self.shared.borrow_mut().clipboard_history.record_text(&text);
                    if changed {
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    return true;
                }
            }
            if let Ok(Some(img)) = get_clipboard_bgra() {
                let (tx, clip_dir) = {
                    let s = self.shared.borrow();
                    (
                        s.bg_tx.clone(),
                        s.clipboard_history.base_dir().to_path_buf(),
                    )
                };
                let hwnd_raw = hwnd.0 as isize;
                thread::spawn(move || {
                    if let Ok((entry, thumb)) =
                        ClipboardHistoryStore::write_image_to_disk(&clip_dir, &img)
                    {
                        send_bg_completion(
                            &tx,
                            hwnd_raw,
                            BgCompletion::ClipboardImageRecorded { entry, thumb },
                        );
                    }
                });
            }
            return true;
        }
        if msg == WM_AITIY_HOOK_MSG {
            self.drain_hook_messages(hwnd);
            return true;
        }
        if msg == WM_AITIY_BG_DONE {
            let mut need_repaint = false;
            while let Ok(done) = self.bg_rx.try_recv() {
                match done {
                    BgCompletion::Toast(text) => {
                        show_toast(&self.shared, hwnd, text);
                    }
                    BgCompletion::Pin {
                        image,
                        screen_x,
                        screen_y,
                        record_history,
                    } => {
                        spawn_image_pin(
                            Rc::clone(&self.shared),
                            hwnd,
                            image,
                            screen_x,
                            screen_y,
                            record_history,
                        );
                    }
                    BgCompletion::LongPreview {
                        image,
                        direction,
                        screen_x,
                        screen_y,
                    } => {
                        launch_long_preview(
                            Rc::clone(&self.shared),
                            hwnd,
                            image,
                            direction,
                            screen_x,
                            screen_y,
                        );
                    }
                    BgCompletion::HistoryRecorded { entry, thumb } => {
                        let visible_hist = unsafe { IsWindowVisible(hwnd).as_bool() }
                            && self.right_tab == RightTab::History;
                        let mut s = self.shared.borrow_mut();
                        s.history.insert_recorded(entry, thumb);
                        if !visible_hist {
                            s.history.clear_thumbnails();
                        } else {
                            need_repaint = true;
                        }
                    }
                    BgCompletion::ClipboardImageRecorded { entry, thumb } => {
                        let visible_hist = unsafe { IsWindowVisible(hwnd).as_bool() }
                            && self.right_tab == RightTab::History;
                        let mut s = self.shared.borrow_mut();
                        s.clipboard_history.insert_recorded_image(entry, thumb);
                        if !visible_hist {
                            s.clipboard_history.clear_thumbnails();
                        } else {
                            need_repaint = true;
                        }
                    }
                    BgCompletion::RackImageReady {
                        item,
                        thumb,
                        force_enable,
                        toast,
                    } => {
                        let (ctrl, win_opt) = {
                            let mut s = self.shared.borrow_mut();
                            if force_enable && !s.config.rack.enabled {
                                s.config.rack.enabled = true;
                                s.mark_config_dirty(hwnd);
                                s.sync_rack_edge_timer(hwnd);
                            }
                            (Rc::clone(&s.rack_ctrl), s.rack_win.clone())
                        };
                        let item_id = {
                            let mut rc = ctrl.borrow_mut();
                            if force_enable {
                                rc.config.enabled = true;
                            }
                            let idx = rc.store.insert_image_item(item, thumb);
                            rc.store.items().get(idx).map(|i| i.id)
                        };
                        if let (Some(id), Some(win)) = (item_id, win_opt) {
                            ctrl.borrow_mut().notify_new_card(id, &win);
                        }
                        if let Some(msg) = toast {
                            show_toast(&self.shared, hwnd, msg);
                        }
                        need_repaint = true;
                    }
                    BgCompletion::HardwareSample(snap) => {
                        let (new_summary, mstate, mwin_opt, mon_enabled) = {
                            let s = self.shared.borrow();
                            (
                                format_title_mon_pill(&snap, &s.config.monitor),
                                Rc::clone(&s.monitor_state),
                                s.monitor_win.clone(),
                                s.config.monitor.enabled,
                            )
                        };
                        mstate.borrow_mut().push_snapshot(snap);
                        if mon_enabled {
                            if let Some(mwin) = mwin_opt {
                                mwin.invalidate();
                            }
                        }
                        if unsafe { IsWindowVisible(hwnd).as_bool() }
                            && (self.right_tab == RightTab::Monitor
                                || new_summary != self.last_title_mon_summary)
                        {
                            self.last_title_mon_summary = new_summary;
                            need_repaint = true;
                        }
                    }
                    BgCompletion::OcrDownloadFinished { ready, toast } => {
                        {
                            let mut s = self.shared.borrow_mut();
                            s.ocr_downloading = false;
                            s.ocr_model_ready = ready || s.ocr_store.is_ppocr_ready();
                        }
                        show_toast(&self.shared, hwnd, toast);
                        need_repaint = true;
                    }
                    BgCompletion::DataDirSize(bytes) => {
                        self.data_dir_size_bytes = Some(bytes);
                        if self.drawer_open {
                            need_repaint = true;
                        }
                    }
                }
            }
            if need_repaint {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            return true;
        }
        if msg == WM_AITIY_DRAIN_TASKS {
            let tasks: Vec<AsyncUiTask> = {
                let mut s = self.shared.borrow_mut();
                s.pending_tasks.drain(..).collect()
            };
            for task in tasks {
                match task {
                    AsyncUiTask::ShowKeyEcho => {
                        self.keyecho_win.show();
                        self.keyecho_win.set_timer(TIMER_KEY_ECHO, 30);
                        self.keyecho_win.invalidate();
                    }
                    AsyncUiTask::HideKeyEcho => {
                        if !self.shared.borrow_mut().key_echo.tick(Instant::now()) {
                            self.keyecho_win.hide();
                        }
                    }
                    AsyncUiTask::HideFindMouse => {
                        if self.shared.borrow_mut().find_mouse.progress(Instant::now()).is_none() {
                            self.find_mouse_win.hide();
                        }
                    }
                    AsyncUiTask::HideGestureOverlay => {
                        self.gesture_win.hide();
                    }
                    AsyncUiTask::HideRack => {
                        let (should_hide, win_opt) = {
                            let s = self.shared.borrow();
                            let rc = s.rack_ctrl.borrow();
                            (!rc.expanded && rc.target_slide <= 0.01, s.rack_win.clone())
                        };
                        if should_hide {
                            if let Some(win) = win_opt {
                                win.hide();
                            }
                        }
                    }
                    AsyncUiTask::ResizeRackHeight(tall) => {
                        let (ctrl, win_opt) = {
                            let s = self.shared.borrow();
                            (Rc::clone(&s.rack_ctrl), s.rack_win.clone())
                        };
                        if let Some(win) = win_opt {
                            resize_rack_window_height(&win, &ctrl.borrow(), tall);
                        }
                    }
                    AsyncUiTask::SyncMonitorWindow => {
                        let (cfg, win_opt) = {
                            let s = self.shared.borrow();
                            (s.config.monitor.clone(), s.monitor_win.clone())
                        };
                        if let Some(mwin) = win_opt {
                            if let Some((nx, ny)) = sync_monitor_window(&mwin, &cfg) {
                                let mut s = self.shared.borrow_mut();
                                s.config.monitor.pos_x = Some(nx);
                                s.config.monitor.pos_y = Some(ny);
                                s.monitor_state.borrow_mut().config.pos_x = Some(nx);
                                s.monitor_state.borrow_mut().config.pos_y = Some(ny);
                                s.save_config();
                            }
                        }
                    }
                    AsyncUiTask::InvalidateSettings => unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    },
                    AsyncUiTask::OpenHistoryGallery => {
                        self.right_tab = RightTab::History;
                        self.history_category = HistoryCategory::All;
                        self.history_page = 0;
                        self.show_settings_window(hwnd);
                    }
                    AsyncUiTask::OpenMonitorTab => {
                        self.right_tab = RightTab::Monitor;
                        self.show_settings_window(hwnd);
                    }
                    AsyncUiTask::OpenRulerTab => {
                        self.right_tab = RightTab::Ruler;
                        self.show_settings_window(hwnd);
                    }
                    AsyncUiTask::SpawnPin {
                        image,
                        screen_x,
                        screen_y,
                        record_history,
                    } => {
                        gc_shared_windows(&self.shared);
                        spawn_image_pin(
                            Rc::clone(&self.shared),
                            hwnd,
                            image,
                            screen_x,
                            screen_y,
                            record_history,
                        );
                    }
                    AsyncUiTask::StartLongScreenshot {
                        capture_rect,
                        initial,
                        direction,
                    } => {
                        gc_shared_windows(&self.shared);
                        launch_long_screenshot(
                            Rc::clone(&self.shared),
                            hwnd,
                            capture_rect,
                            initial,
                            direction,
                        );
                    }
                }
            }
            return true;
        }
        if msg == WM_AITIY_GC {
            gc_shared_windows(&self.shared);
            trim_shared_gpu_memory();
            trim_process_working_set();
            return true;
        }
        if msg == WM_HOTKEY {
            match wparam as i32 {
                HOTKEY_SCREENSHOT => {
                    launch_screenshot(Rc::clone(&self.shared), hwnd);
                    return true;
                }
                HOTKEY_SELECTION => {
                    launch_selection_toolbar(Rc::clone(&self.shared), hwnd);
                    return true;
                }
                HOTKEY_CLIPBOARD => {
                    self.right_tab = RightTab::History;
                    self.history_category = HistoryCategory::Clipboard;
                    self.history_page = 0;
                    self.show_settings_window(hwnd);
                    return true;
                }
                HOTKEY_RACK => {
                    self.toggle_rack_and_sync(hwnd);
                    return true;
                }
                HOTKEY_MONITOR => {
                    let mut s = self.shared.borrow_mut();
                    s.config.monitor.enabled = !s.config.monitor.enabled;
                    let cfg = s.config.monitor.clone();
                    s.monitor_state.borrow_mut().config = cfg.clone();
                    s.mark_config_dirty(hwnd);
                    s.sync_monitor_sampler_gate(hwnd);
                    if let Some(ref mwin) = s.monitor_win {
                        sync_monitor_window(mwin, &cfg);
                    }
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    return true;
                }
                HOTKEY_RULER => {
                    let next = !self.shared.borrow().config.ruler.enabled;
                    set_ruler_enabled(&self.shared, hwnd, next);
                    return true;
                }
                _ => {}
            }
        }
        if msg != WM_AITIY_TRAY {
            return false;
        }
        let mouse_msg = (lparam as u32) & 0xFFFF;
        match mouse_msg {
            WM_LBUTTONUP => {
                if self.right_tab == RightTab::History {
                    self.right_tab = RightTab::Gestures;
                }
                self.show_settings_window(hwnd);
                true
            }
            WM_RBUTTONUP => {
                let paused = {
                    let s = self.shared.borrow();
                    // Pause hook capture during modal TrackPopupMenu so outside right-clicks
                    // dismiss cleanly and no hook events can wedge notify_pending while state_cell is borrowed.
                    s.hook_flags.overlay_busy.store(true, Ordering::Release);
                    s.config.paused
                };
                let cmd = show_tray_context_menu(hwnd, paused);
                self.shared.borrow().sync_hook_flags();
                // Drain any hook/app messages that were suppressed by re-entrant try_borrow_mut during the modal loop!
                self.drain_hook_messages(hwnd);
                post_app_msg(hwnd, WM_AITIY_BG_DONE);
                post_app_msg(hwnd, WM_AITIY_DRAIN_TASKS);
                post_app_msg(hwnd, WM_AITIY_GC);
                if let Some(cmd) = cmd {
                    match cmd {
                        TrayCommand::OpenSettings => {
                            if self.right_tab == RightTab::History {
                                self.right_tab = RightTab::Gestures;
                            }
                            self.show_settings_window(hwnd);
                        }
                        TrayCommand::ToggleRack => {
                            self.toggle_rack_and_sync(hwnd);
                        }
                        TrayCommand::ToggleMonitor => {
                            let mut s = self.shared.borrow_mut();
                            s.config.monitor.enabled = !s.config.monitor.enabled;
                            let cfg = s.config.monitor.clone();
                            s.monitor_state.borrow_mut().config = cfg.clone();
                            s.mark_config_dirty(hwnd);
                            s.sync_monitor_sampler_gate(hwnd);
                            if let Some(ref mwin) = s.monitor_win {
                                sync_monitor_window(mwin, &cfg);
                            }
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                        TrayCommand::ToggleRuler => {
                            let next = !self.shared.borrow().config.ruler.enabled;
                            set_ruler_enabled(&self.shared, hwnd, next);
                        }
                        TrayCommand::OpenHistory => {
                            self.right_tab = RightTab::History;
                            self.history_category = HistoryCategory::All;
                            self.history_page = 0;
                            self.show_settings_window(hwnd);
                        }
                        TrayCommand::OpenClipboard => {
                            self.right_tab = RightTab::History;
                            self.history_category = HistoryCategory::Clipboard;
                            self.history_page = 0;
                            self.show_settings_window(hwnd);
                        }
                        TrayCommand::Screenshot => {
                            launch_screenshot(Rc::clone(&self.shared), hwnd);
                        }
                        TrayCommand::TogglePause => {
                            let mut s = self.shared.borrow_mut();
                            s.config.paused = !s.config.paused;
                            if s.config.paused {
                                s.abort_active_gesture(hwnd);
                            }
                            s.sync_hook_flags();
                            s.sync_rack_edge_timer(hwnd);
                            s.update_tray_tooltip();
                            s.save_config();
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                        TrayCommand::OpenRepo => {
                            shell_open(REPO_URL);
                        }
                        TrayCommand::Exit => {
                            post_quit();
                        }
                    }
                }
                true
            }
            _ => false,
        }
    }
}

fn main() {
    let Some(_single_instance) =
        SingleInstanceGuard::acquire("Local\\AitiyRS-SingleInstance-v7", "AitiyRS.Settings")
    else {
        return;
    };

    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();

    let config_path = AppConfig::default_path();
    let mut config = AppConfig::load_or_default(&config_path);
    // Screen Ruler is always closed on startup so zero overlay/GPU memory is allocated until opened.
    config.ruler.enabled = false;
    let excluded_snapshot = config.excluded_processes.clone();
    let virtual_rect = Win32WindowManager
        .virtual_screen_rect()
        .unwrap_or_else(|_| Rect::new(0.0, 0.0, 1920.0, 1080.0));
    let work_area = Win32WindowManager
        .primary_work_area()
        .unwrap_or_else(|_| Rect::new(0.0, 0.0, 1920.0, 1040.0));

    info!(
        config = %config_path.display(),
        "Starting Aitiy-RS v4 (Dedicated Hook Thread + Zero-Deadlock LongScreenshot)"
    );

    let hook_flags = Arc::new(HookSharedFlags::default());
    let (hook_tx, hook_rx) = mpsc::channel::<HookInputMessage>();
    let (bg_tx, bg_rx) = mpsc::channel::<BgCompletion>();

    let rack_store = RackStore::load_or_new(config.rack_dir());
    let history_store = HistoryStore::load_or_new(config.history_dir());
    let clipboard_store = ClipboardHistoryStore::load_or_new(config.clipboard_dir());
    let rack_ctrl = Rc::new(RefCell::new(RackController::new(
        rack_store,
        config.rack.clone(),
        work_area,
    )));
    let monitor_state = Rc::new(RefCell::new(MonitorSharedState::new(
        config.monitor.clone(),
        config.dark_mode,
    )));
    let ruler_state = Rc::new(RefCell::new(RulerSharedState::new(
        config.ruler.clone(),
        config.dark_mode,
    )));

    let shared = Rc::new(RefCell::new(SharedAppState {
        config,
        config_path,
        hook_flags: Arc::clone(&hook_flags),
        bg_tx: bg_tx.clone(),
        recognizer: GestureRecognizer::new(),
        gesture_start_pt: None,
        key_echo: KeyEchoState::new(),
        find_mouse: FindMouseState::new(),
        virtual_rect,
        last_status: "就绪 · 各项后台服务运行正常".into(),
        tray: None,
        active_screenshot: None,
        active_long_screenshot: None,
        active_long_preview: None,
        active_selection: None,
        active_quick_fill: None,
        remote_server: None,
        remote_viewer: None,
        scripts: ScriptManager::ensure_ready(),
        screenshot_active: false,
        gc_screenshot: false,
        gc_long_screenshot: false,
        gc_long_preview: false,
        gc_selection: false,
        gc_quick_fill: false,
        gc_remote_viewer: false,
        gc_ruler: false,
        config_dirty: false,
        pending_tasks: VecDeque::new(),
        pins: Vec::new(),
        closed_pin_ids: Vec::new(),
        next_pin_id: 1,
        history: history_store,
        clipboard_history: clipboard_store,
        last_clip_seq: clipboard_sequence_number(),
        rack_ctrl: Rc::clone(&rack_ctrl),
        rack_win: None,
        monitor_state: Rc::clone(&monitor_state),
        monitor_win: None,
        monitor_wake: Arc::new((Mutex::new(true), Condvar::new())),
        ruler_state: Rc::clone(&ruler_state),
        ruler_win: None,
        ocr_store: OcrModelStore::default(),
        ocr_model_ready: OcrModelStore::default().is_ppocr_ready(),
        ocr_downloading: false,
    }));
    shared.borrow().sync_hook_flags();

    let gesture_win = Rc::new(
        Win32Window::create(
            WindowConfig {
                title: "Aitiy Gesture Overlay".into(),
                class_name: "AitiyRS.Gesture".into(),
                x: Some(virtual_rect.x as i32),
                y: Some(virtual_rect.y as i32),
                width: virtual_rect.width as u32,
                height: virtual_rect.height as u32,
                borderless: true,
                transparent: true,
                topmost: true,
                click_through: true,
                no_activate: true,
                tool_window: true,
                initially_visible: false,
                physical_bounds: true,
            },
            Box::new(GestureOverlayDelegate {
                shared: Rc::clone(&shared),
            }),
            false,
        )
        .expect("Failed to create Gesture Overlay window"),
    );

    let settings_hwnd_cell = Rc::new(RefCell::new(HWND::default()));

    let sys_dpi = unsafe { GetDpiForSystem() };
    let dpi_scale = if sys_dpi == 0 {
        1.0
    } else {
        (sys_dpi as f32 / 96.0).clamp(1.0, 3.0)
    };
    let init_keyecho_pos = shared.borrow().config.key_echo_position;
    let (ke_x, ke_y) = keyecho_window_pos(work_area, dpi_scale, init_keyecho_pos);
    let keyecho_win = Rc::new(
        Win32Window::create(
            WindowConfig {
                title: "Aitiy KeyEcho".into(),
                class_name: "AitiyRS.KeyEcho".into(),
                x: Some(ke_x),
                y: Some(ke_y),
                width: KEY_ECHO_W,
                height: KEY_ECHO_H,
                borderless: true,
                transparent: true,
                topmost: true,
                click_through: true,
                no_activate: true,
                tool_window: true,
                initially_visible: false,
                physical_bounds: false,
            },
            Box::new(KeyEchoOverlayDelegate {
                shared: Rc::clone(&shared),
                settings_hwnd: Rc::clone(&settings_hwnd_cell),
            }),
            false,
        )
        .expect("Failed to create KeyEcho HUD window"),
    );

    let findmouse_win = Rc::new(
        Win32Window::create(
            WindowConfig {
                title: "Aitiy FindMouse".into(),
                class_name: "AitiyRS.FindMouse".into(),
                x: Some(0),
                y: Some(0),
                width: FIND_MOUSE_BOX_LOGICAL,
                height: FIND_MOUSE_BOX_LOGICAL,
                borderless: true,
                transparent: true,
                topmost: true,
                click_through: true,
                no_activate: true,
                tool_window: true,
                initially_visible: false,
                physical_bounds: false,
            },
            Box::new(FindMouseOverlayDelegate {
                shared: Rc::clone(&shared),
                settings_hwnd: Rc::clone(&settings_hwnd_cell),
            }),
            false,
        )
        .expect("Failed to create FindMouse Overlay window"),
    );

    let start_minimized = std::env::args().any(|a| a.eq_ignore_ascii_case("--minimized"));
    let settings_win = Rc::new(
        Win32Window::create(
            WindowConfig {
                title: "Bean-RS 控制中心".into(),
                class_name: "AitiyRS.Settings".into(),
                width: 1120,
                height: 720,
                borderless: true,
                transparent: true,
                initially_visible: !start_minimized,
                ..Default::default()
            },
            Box::new(SettingsWindowDelegate::new(
                Rc::clone(&shared),
                hook_rx,
                bg_rx,
                Rc::clone(&gesture_win),
                Rc::clone(&keyecho_win),
                Rc::clone(&findmouse_win),
                Rc::clone(&settings_hwnd_cell),
            )),
            true,
        )
        .expect("Failed to create Settings window"),
    );
    *settings_hwnd_cell.borrow_mut() = settings_win.hwnd();

    // Spawn the persistent Top-of-Screen Clothesline Rack window ("悬浮晾衣架")
    // Uses Weak<RefCell<SharedAppState>> to avoid Rc reference cycles so SharedAppState drops cleanly on exit!
    {
        let rack_action_weak = Rc::downgrade(&shared);
        let settings_hwnd_for_rack = settings_win.hwnd();
        match RackWindowDelegate::spawn(
            Rc::clone(&rack_ctrl),
            Arc::clone(&hook_flags),
            Box::new(move |act| {
                let Some(rack_action_shared) = rack_action_weak.upgrade() else {
                    return;
                };
                match act {
                    RackHostAction::OpenHistoryGallery => {
                        if let Ok(mut s) = rack_action_shared.try_borrow_mut() {
                            s.pending_tasks.push_back(AsyncUiTask::OpenHistoryGallery);
                        }
                        post_app_msg(settings_hwnd_for_rack, WM_AITIY_DRAIN_TASKS);
                    }
                    RackHostAction::PinFromDisk {
                        full_path,
                        thumb_path,
                        screen_x,
                        screen_y,
                    } => {
                        let tx = rack_action_shared.borrow().bg_tx.clone();
                        let shwnd = settings_hwnd_for_rack.0 as isize;
                        thread::spawn(move || {
                            let img = full_path
                                .and_then(|p| ScreenshotImage::load_png(&p).ok())
                                .or_else(|| {
                                    thumb_path.and_then(|p| ScreenshotImage::load_png(&p).ok())
                                });
                            if let Some(image) = img {
                                send_bg_completion(
                                    &tx,
                                    shwnd,
                                    BgCompletion::Pin {
                                        image,
                                        screen_x,
                                        screen_y,
                                        record_history: true,
                                    },
                                );
                            }
                        });
                    }
                    RackHostAction::SaveImageCopy {
                        full_path,
                        thumb_path,
                        dst,
                    } => {
                        let tx = rack_action_shared.borrow().bg_tx.clone();
                        let shwnd = settings_hwnd_for_rack.0 as isize;
                        thread::spawn(move || {
                            if let Some(parent) = dst.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            let src = full_path
                                .filter(|p| p.is_file())
                                .or_else(|| thumb_path.filter(|p| p.is_file()));
                            let msg = match src {
                                Some(src_path) => match std::fs::copy(&src_path, &dst) {
                                    Ok(_) => format!(
                                        "已保存: {}",
                                        dst.file_name().unwrap_or_default().to_string_lossy()
                                    ),
                                    Err(e) => format!("保存失败: {e}"),
                                },
                                None => "图片无法读取".into(),
                            };
                            send_bg_completion(&tx, shwnd, BgCompletion::Toast(msg));
                        });
                    }
                    RackHostAction::Toast(msg) => {
                        show_toast(&rack_action_shared, settings_hwnd_for_rack, msg);
                    }
                    RackHostAction::ConfigChanged(cfg) => {
                        {
                            let mut s = rack_action_shared.borrow_mut();
                            s.config.rack = cfg;
                            s.mark_config_dirty(settings_hwnd_for_rack);
                            s.sync_rack_edge_timer(settings_hwnd_for_rack);
                            let tall = s.rack_ctrl.borrow().tall_canvas;
                            s.pending_tasks
                                .push_back(AsyncUiTask::ResizeRackHeight(tall));
                        }
                        post_app_msg(settings_hwnd_for_rack, WM_AITIY_DRAIN_TASKS);
                        unsafe {
                            let _ = InvalidateRect(Some(settings_hwnd_for_rack), None, false);
                        }
                    }
                    RackHostAction::RevealInExplorer(path) => {
                        let _ = std::process::Command::new("explorer.exe")
                            .arg(format!("/select,\"{}\"", path.display()))
                            .spawn();
                    }
                    RackHostAction::HideIfRetracted => {
                        if let Ok(mut s) = rack_action_shared.try_borrow_mut() {
                            s.pending_tasks.push_back(AsyncUiTask::HideRack);
                        }
                        post_app_msg(settings_hwnd_for_rack, WM_AITIY_DRAIN_TASKS);
                    }
                    RackHostAction::SetTallCanvas(tall) => {
                        if let Ok(mut s) = rack_action_shared.try_borrow_mut() {
                            s.pending_tasks
                                .push_back(AsyncUiTask::ResizeRackHeight(tall));
                        }
                        post_app_msg(settings_hwnd_for_rack, WM_AITIY_DRAIN_TASKS);
                    }
                }
            }),
        ) {
            Ok(rwin) => {
                shared.borrow_mut().rack_win = Some(rwin);
            }
            Err(e) => {
                warn!(error = %e, "Failed to create Clothesline Rack window");
            }
        }
    }

    // Spawn the persistent floating Hardware Monitor widget ("硬件实时监控")
    // Uses Weak<RefCell<SharedAppState>> and defers sync_monitor_window onto WM_AITIY_DRAIN_TASKS
    // so SetWindowPos -> WM_SIZE / hide() NEVER collide with MonitorWindowDelegate's RefCell borrow!
    {
        let mon_action_weak = Rc::downgrade(&shared);
        let settings_hwnd_for_mon = settings_win.hwnd();
        match MonitorWindowDelegate::spawn(
            Rc::clone(&monitor_state),
            work_area,
            Arc::clone(&hook_flags),
            Box::new(move |act| {
                let Some(mon_action_shared) = mon_action_weak.upgrade() else {
                    return;
                };
                match act {
                    MonitorHostAction::ConfigChanged(cfg) => {
                        {
                            let mut s = mon_action_shared.borrow_mut();
                            s.config.monitor = cfg.clone();
                            s.monitor_state.borrow_mut().config = cfg;
                            s.mark_config_dirty(settings_hwnd_for_mon);
                            s.sync_monitor_sampler_gate(settings_hwnd_for_mon);
                            s.pending_tasks.push_back(AsyncUiTask::SyncMonitorWindow);
                        }
                        post_app_msg(settings_hwnd_for_mon, WM_AITIY_DRAIN_TASKS);
                        unsafe {
                            let _ = InvalidateRect(Some(settings_hwnd_for_mon), None, false);
                        }
                    }
                    MonitorHostAction::OpenMonitorTab => {
                        if let Ok(mut s) = mon_action_shared.try_borrow_mut() {
                            s.pending_tasks.push_back(AsyncUiTask::OpenMonitorTab);
                        }
                        post_app_msg(settings_hwnd_for_mon, WM_AITIY_DRAIN_TASKS);
                    }
                }
            }),
        ) {
            Ok(mwin) => {
                shared.borrow_mut().monitor_win = Some(mwin);
            }
            Err(e) => {
                warn!(error = %e, "Failed to create Hardware Monitor window");
            }
        }
    }

    // On-demand 1 Hz hardware telemetry sampler: parks on Condvar with 0 wakeups/sec
    // whenever both the Hardware Monitor overlay and Control Center are hidden.
    let monitor_stop = Arc::new(AtomicBool::new(false));
    let monitor_wake = Arc::clone(&shared.borrow().monitor_wake);
    shared.borrow().sync_monitor_sampler_gate(settings_win.hwnd());
    {
        let stop_flag = Arc::clone(&monitor_stop);
        let wake_pair = Arc::clone(&monitor_wake);
        let mon_tx = bg_tx.clone();
        let settings_raw = settings_win.hwnd().0 as isize;
        thread::spawn(move || {
            // Lazy-initialized and dropped after 30s of idle parking so NVML / ADL / PDH / DXGI
            // handles & driver DLLs do not stay resident when Hardware Monitor & Settings are hidden.
            let mut sampler: Option<SystemMonitorSampler> = None;
            let (lock, cvar) = &*wake_pair;
            loop {
                if stop_flag.load(Ordering::Acquire) {
                    return;
                }
                let mut active = match lock.lock() {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
                while !*active && !stop_flag.load(Ordering::Acquire) {
                    if sampler.is_some() {
                        let (guard, timeout) = match cvar.wait_timeout(active, Duration::from_secs(30)) {
                            Ok(res) => res,
                            Err(e) => e.into_inner(),
                        };
                        active = guard;
                        if timeout.timed_out() && !*active && !stop_flag.load(Ordering::Acquire) {
                            drop(active);
                            sampler = None;
                            trim_process_working_set();
                            active = match lock.lock() {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                        }
                    } else {
                        active = match cvar.wait(active) {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                    }
                }
                if stop_flag.load(Ordering::Acquire) {
                    return;
                }
                drop(active);

                let snap = sampler.get_or_insert_with(SystemMonitorSampler::new).sample();
                send_bg_completion(&mon_tx, settings_raw, BgCompletion::HardwareSample(snap));

                let active = match lock.lock() {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
                if !stop_flag.load(Ordering::Acquire) && *active {
                    let _ = cvar.wait_timeout(active, Duration::from_secs(1));
                }
            }
        });
    }

    shared.borrow().sync_rack_edge_timer(settings_win.hwnd());
    schedule_gc(settings_win.hwnd());

    unsafe {
        let _ = RegisterHotKey(
            Some(settings_win.hwnd()),
            HOTKEY_SCREENSHOT,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0),
            b'A' as u32,
        );
        let _ = RegisterHotKey(
            Some(settings_win.hwnd()),
            HOTKEY_SELECTION,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0),
            b'S' as u32,
        );
        let _ = RegisterHotKey(
            Some(settings_win.hwnd()),
            HOTKEY_CLIPBOARD,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0),
            b'V' as u32,
        );
        let _ = RegisterHotKey(
            Some(settings_win.hwnd()),
            HOTKEY_RACK,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0),
            b'R' as u32,
        );
        let _ = RegisterHotKey(
            Some(settings_win.hwnd()),
            HOTKEY_MONITOR,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0),
            b'M' as u32,
        );
        let _ = RegisterHotKey(
            Some(settings_win.hwnd()),
            HOTKEY_RULER,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0),
            b'L' as u32,
        );
    }
    let _ = add_clipboard_listener(settings_win.hwnd());

    if let Ok(tray) = Win32TrayIcon::new(
        settings_win.hwnd(),
        "Bean-RS (运行中 · 手势 / 截图长图 / 悬浮晾衣架 / 硬件监控)",
    ) {
        shared.borrow_mut().tray = Some(tray);
    }

    // Dedicated ultra-lightweight Hook Thread (NEVER blocks on UI, D2D, PNG, OCR, or TCP!)
    let _hook_thread = DedicatedHookThread::start(
        hook_flags,
        hook_tx,
        settings_win.hwnd(),
        WM_AITIY_HOOK_MSG,
        move || {
            Win32WindowManager
                .foreground_process_name()
                .ok()
                .flatten()
                .is_some_and(|p| excluded_snapshot.iter().any(|e| e.eq_ignore_ascii_case(&p)))
        },
    );

    run_win32_message_loop();

    monitor_stop.store(true, Ordering::Release);
    monitor_wake.1.notify_all();
    settings_win.kill_timer(TIMER_RACK_EDGE);
    settings_win.kill_timer(TIMER_CONFIG_SAVE);
    settings_win.kill_timer(TIMER_IDLE_TRIM);
    settings_win.kill_timer(TIMER_UI_ANIM);
    settings_win.kill_timer(TIMER_CLEAR_CONFIRM);
    settings_win.kill_timer(TIMER_DOUBLE_COPY_POPUP);
    shared.borrow_mut().flush_config_if_dirty();
    remove_clipboard_listener(settings_win.hwnd());
    unsafe {
        let _ = UnregisterHotKey(Some(settings_win.hwnd()), HOTKEY_SCREENSHOT);
        let _ = UnregisterHotKey(Some(settings_win.hwnd()), HOTKEY_SELECTION);
        let _ = UnregisterHotKey(Some(settings_win.hwnd()), HOTKEY_CLIPBOARD);
        let _ = UnregisterHotKey(Some(settings_win.hwnd()), HOTKEY_RACK);
        let _ = UnregisterHotKey(Some(settings_win.hwnd()), HOTKEY_MONITOR);
        let _ = UnregisterHotKey(Some(settings_win.hwnd()), HOTKEY_RULER);
    }
    // Explicitly remove tray icon (while settings_win.hwnd() is still valid!) and release all
    // child windows & servers cleanly before process exit so no ghost tray icon or handles remain.
    let cleanup = {
        let mut s = shared.borrow_mut();
        let tray = s.tray.take();
        let rack_win = s.rack_win.take();
        let monitor_win = s.monitor_win.take();
        let ruler_win = s.ruler_win.take();
        let remote_viewer = s.remote_viewer.take();
        let remote_server = s.remote_server.take();
        let active_shot = s.active_screenshot.take();
        let active_long = s.active_long_screenshot.take();
        let active_prev = s.active_long_preview.take();
        let active_sel = s.active_selection.take();
        let active_qf = s.active_quick_fill.take();
        let pins = std::mem::take(&mut s.pins);
        (
            tray,
            rack_win,
            monitor_win,
            ruler_win,
            remote_viewer,
            remote_server,
            active_shot,
            active_long,
            active_prev,
            active_sel,
            active_qf,
            pins,
        )
    };
    drop(cleanup);
    info!("Aitiy-RS exited cleanly");
}
