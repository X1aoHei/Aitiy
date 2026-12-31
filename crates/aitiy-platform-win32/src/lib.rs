#[cfg(windows)]
pub mod actions;
#[cfg(windows)]
pub mod auto_fill;
#[cfg(windows)]
pub mod autostart;
#[cfg(windows)]
pub mod capture;
#[cfg(windows)]
pub mod clipboard;
#[cfg(windows)]
pub mod hook_thread;
#[cfg(windows)]
pub mod instance;
#[cfg(windows)]
pub mod keyboard_hook;
#[cfg(windows)]
pub mod mouse_hook;
#[cfg(windows)]
pub mod ocr_onnx;
#[cfg(windows)]
pub mod ocr_winrt;
#[cfg(windows)]
pub mod shell;
#[cfg(windows)]
pub mod sys_monitor;
#[cfg(windows)]
pub mod text_raster;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
pub mod uia_probe;
#[cfg(windows)]
pub mod window_mgr;

#[cfg(windows)]
pub use actions::{
    focus_scroll_target_root, focus_window_at_point, post_scroll_step, post_wheel_to_window,
    resolve_scroll_targets, window_at_point, ScrollTargetChain, Win32ActionExecutor,
};
#[cfg(windows)]
pub use auto_fill::{
    activate_window_foreground, execute_quick_fill_async, grant_foreground_to_window,
    QuickFillFallbackReason, QuickFillOutcome, QuickFillRequest,
};
#[cfg(windows)]
pub use autostart::{is_autostart_enabled, set_autostart_enabled};
#[cfg(windows)]
pub use capture::{ReusableScreenCapture, Win32ScreenCapture};
#[cfg(windows)]
pub use clipboard::{
    add_clipboard_listener, clipboard_sequence_number, copy_bgra_to_clipboard, get_clipboard_bgra,
    get_clipboard_text, remove_clipboard_listener, set_clipboard_text, WM_CLIPBOARDUPDATE,
};
#[cfg(windows)]
pub use hook_thread::{
    DedicatedHookThread, HookInputMessage, HookSharedFlags, WM_AITIY_LONG_CANCEL,
    WM_AITIY_LONG_KEY_REBOUND, WM_AITIY_LONG_TOGGLE, WM_AITIY_SCREENSHOT_ESC,
};
#[cfg(windows)]
pub use instance::{trim_process_working_set, SingleInstanceGuard};
#[cfg(windows)]
pub use keyboard_hook::{KeyboardHookEvent, Win32KeyboardHook};
#[cfg(windows)]
pub use mouse_hook::{replay_right_click_at, MouseHookAction, MouseHookEvent, Win32MouseHook};
#[cfg(windows)]
pub use ocr_onnx::{
    clear_ppocr_session_cache, download_ppocr_models, evict_ppocr_if_idle, find_onnxruntime_dll,
    recognize_with_mode, PaddleOnnxOcrEngine,
};
#[cfg(windows)]
pub use ocr_winrt::Win32OcrEngine;
#[cfg(windows)]
pub use shell::{pick_folder_dialog, shell_open};
#[cfg(windows)]
pub use sys_monitor::{
    format_gb_pair, format_net_speed, HardwareSnapshot, SystemMonitorSampler,
};
#[cfg(windows)]
pub use text_raster::{draw_styled_text_onto_bgra, draw_text_onto_bgra};
#[cfg(windows)]
pub use tray::{
    show_monitor_context_menu, show_rack_context_menu, show_ruler_context_menu,
    show_tray_context_menu, MonitorMenuCommand, RackMenuCommand, RulerMenuCommand,
    RulerZeroMenuMode, TrayCommand, Win32TrayIcon, WM_AITIY_TRAY,
};
#[cfg(windows)]
pub use uia_probe::{AsyncUiaScanner, WM_AITIY_UIA_UPDATED};
#[cfg(windows)]
pub use window_mgr::{
    enumerate_target_apps, enumerate_visible_windows, hit_test_window_chain,
    is_point_on_elevated_window, is_point_on_own_window, is_point_on_taskbar, DetectedWindow,
    TargetAppWindow, Win32WindowManager, WindowHitChain,
};
