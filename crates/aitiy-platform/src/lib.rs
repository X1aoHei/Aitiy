use thiserror::Error;
use zui_core::{Point, Rect};

#[derive(Debug, Error)]
pub enum PlatformError {
    #[error("platform initialization failed: {0}")]
    Init(String),
    #[error("unsupported operation on current platform")]
    Unsupported,
    #[error("os error: {0}")]
    Os(String),
}

#[derive(Debug, Clone)]
pub struct TrayConfig {
    pub tooltip: String,
}

pub trait TrayService {
    fn set_tooltip(&mut self, tooltip: &str) -> Result<(), PlatformError>;
    fn hide(&mut self) -> Result<(), PlatformError>;
}

pub trait ClipboardService {
    fn get_text(&self) -> Result<Option<String>, PlatformError>;
    fn set_text(&self, text: &str) -> Result<(), PlatformError>;
}

pub trait WindowManager {
    fn foreground_window_title(&self) -> Result<Option<String>, PlatformError>;
    fn foreground_process_name(&self) -> Result<Option<String>, PlatformError>;
    fn cursor_position(&self) -> Result<Point, PlatformError>;
    fn primary_work_area(&self) -> Result<Rect, PlatformError>;
    fn virtual_screen_rect(&self) -> Result<Rect, PlatformError>;
}

pub trait ActionExecutor {
    fn send_hotkey(&self, vk_codes: &[u16]) -> Result<(), PlatformError>;
    fn minimize_foreground_window(&self) -> Result<(), PlatformError>;
    fn toggle_maximize_foreground_window(&self) -> Result<(), PlatformError>;
    fn close_foreground_window(&self) -> Result<(), PlatformError>;
    fn toggle_topmost_foreground_window(&self) -> Result<(), PlatformError>;
}

pub trait ScreenCapture {
    fn capture_rect_bgra(&self, rect: Rect) -> Result<(u32, u32, Vec<u8>), PlatformError>;
}
