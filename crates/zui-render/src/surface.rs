use thiserror::Error;
use zui_core::Size;

#[derive(Debug, Error)]
pub enum SurfaceError {
    #[error("graphics device lost and requires recovery")]
    DeviceLost,
    #[error("native backend error: {0}")]
    Backend(String),
}

#[derive(Debug, Clone)]
pub struct WindowConfig {
    pub title: String,
    pub class_name: String,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: u32,
    pub height: u32,
    pub borderless: bool,
    pub transparent: bool,
    pub topmost: bool,
    pub click_through: bool,
    pub no_activate: bool,
    pub tool_window: bool,
    pub initially_visible: bool,
    /// When true, the window width/height are already in physical pixels (e.g. virtual screen overlay).
    pub physical_bounds: bool,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            title: "Aitiy".to_string(),
            class_name: "Aitiy.Window".to_string(),
            x: None,
            y: None,
            width: 760,
            height: 500,
            borderless: true,
            transparent: true,
            topmost: false,
            click_through: false,
            no_activate: false,
            tool_window: false,
            initially_visible: true,
            physical_bounds: false,
        }
    }
}

pub trait SurfaceBackend {
    fn resize(&mut self, logical_size: Size, dpi_scale: f32) -> Result<(), SurfaceError>;
    fn dpi_scale(&self) -> f32;
    fn recover(&mut self) -> Result<(), SurfaceError>;
}
