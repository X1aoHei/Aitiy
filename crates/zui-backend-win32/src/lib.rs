#[cfg(windows)]
pub mod canvas;
#[cfg(windows)]
pub mod graphics;
#[cfg(windows)]
pub mod shader;
#[cfg(windows)]
pub mod window;

#[cfg(windows)]
pub use canvas::D2DCanvas;
#[cfg(windows)]
pub use graphics::{trim_shared_gpu_memory, DCompSurface, NativeGraphicsDevice};
#[cfg(windows)]
pub use shader::{compile_hlsl_pixel_shader, ZUI_SHALLOW_WATER_HLSL};
#[cfg(windows)]
pub use window::{
    enable_per_monitor_dpi_v2, post_quit, run_win32_message_loop, Win32Window, WindowDelegate,
};
