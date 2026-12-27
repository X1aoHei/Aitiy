use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use tracing::{info, warn};
use windows::core::{Interface, Result as WinResult};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_CAP_STYLE_ROUND,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_LINE_JOIN_ROUND,
    D2D1_STROKE_STYLE_PROPERTIES1,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIDevice3, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use zui_core::Size;
use zui_render::{SurfaceBackend, SurfaceError};

use crate::D2DCanvas;

// Process-wide (UI-thread) singleton graphics device so all Aitiy windows
// (Settings, Gesture, KeyEcho, FindMouse, Screenshot, Pins) share ONE
// D3D11 + DXGI + DirectComposition + Direct2D + DirectWrite device.
thread_local! {
    static SHARED_DEVICE: RefCell<Option<Rc<NativeGraphicsDevice>>> = const { RefCell::new(None) };
}

pub struct NativeGraphicsDevice {
    pub d3d_device: ID3D11Device,
    pub dxgi_device: IDXGIDevice,
    pub dxgi_factory: IDXGIFactory2,
    pub d2d_factory: ID2D1Factory1,
    pub d2d_device: ID2D1Device,
    pub dwrite_factory: IDWriteFactory,
    pub dcomp_device: IDCompositionDevice,
    pub round_stroke: Option<ID2D1StrokeStyle>,
    text_format_cache: RefCell<HashMap<TextFormatKey, IDWriteTextFormat>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct TextFormatKey {
    pub family: String,
    pub size_bits: u32,
    pub weight: u8,
    pub italic: bool,
    pub align: u8,
    pub top_aligned: bool,
}

impl NativeGraphicsDevice {
    pub fn shared() -> Result<Rc<Self>, SurfaceError> {
        SHARED_DEVICE.with(|slot| {
            if let Some(dev) = slot.borrow().as_ref() {
                return Ok(Rc::clone(dev));
            }
            let dev = Rc::new(Self::new()?);
            *slot.borrow_mut() = Some(Rc::clone(&dev));
            Ok(dev)
        })
    }

    pub fn reset_shared() -> Result<Rc<Self>, SurfaceError> {
        let dev = Rc::new(Self::new()?);
        SHARED_DEVICE.with(|slot| {
            *slot.borrow_mut() = Some(Rc::clone(&dev));
        });
        Ok(dev)
    }

    pub fn new() -> Result<Self, SurfaceError> {
        unsafe {
            let mut d3d_device: Option<ID3D11Device> = None;
            let feature_levels = [D3D_FEATURE_LEVEL_11_0];
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut d3d_device),
                None,
                None,
            )
            .map_err(|e| SurfaceError::Backend(format!("D3D11CreateDevice failed: {e}")))?;

            let d3d_device = d3d_device
                .ok_or_else(|| SurfaceError::Backend("D3D11 device was null".into()))?;
            let dxgi_device: IDXGIDevice = d3d_device
                .cast()
                .map_err(|e| SurfaceError::Backend(format!("Query IDXGIDevice failed: {e}")))?;
            let dxgi_adapter = dxgi_device
                .GetAdapter()
                .map_err(|e| SurfaceError::Backend(format!("GetAdapter failed: {e}")))?;
            let dxgi_factory: IDXGIFactory2 = dxgi_adapter
                .GetParent()
                .map_err(|e| SurfaceError::Backend(format!("GetParent IDXGIFactory2 failed: {e}")))?;

            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                    .map_err(|e| SurfaceError::Backend(format!("D2D1CreateFactory failed: {e}")))?;

            let d2d_device = d2d_factory
                .CreateDevice(&dxgi_device)
                .map_err(|e| SurfaceError::Backend(format!("Create D2D device failed: {e}")))?;

            let dwrite_factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| SurfaceError::Backend(format!("DWriteCreateFactory failed: {e}")))?;

            let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)
                .map_err(|e| SurfaceError::Backend(format!("DCompositionCreateDevice failed: {e}")))?;

            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES1 {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                ..Default::default()
            };
            let round_stroke = d2d_factory
                .CreateStrokeStyle(&stroke_props, None)
                .ok()
                .and_then(|s| s.cast::<ID2D1StrokeStyle>().ok());

            info!("Initialized shared NativeGraphicsDevice (D3D11 + DXGI + DComp + D2D + DWrite)");
            Ok(Self {
                d3d_device,
                dxgi_device,
                dxgi_factory,
                d2d_factory,
                d2d_device,
                dwrite_factory,
                dcomp_device,
                round_stroke,
                text_format_cache: RefCell::new(HashMap::new()),
            })
        }
    }

    pub(crate) fn get_or_create_text_format<F>(
        &self,
        key: TextFormatKey,
        create: F,
    ) -> Option<IDWriteTextFormat>
    where
        F: FnOnce(&IDWriteFactory) -> Option<IDWriteTextFormat>,
    {
        if let Some(fmt) = self.text_format_cache.borrow().get(&key) {
            return Some(fmt.clone());
        }
        let created = create(&self.dwrite_factory)?;
        let mut cache = self.text_format_cache.borrow_mut();
        if cache.len() >= 64 {
            cache.clear();
        }
        cache.insert(key, created.clone());
        Some(created)
    }

    /// Instructs the DXGI / D3D11 driver to release temporary GPU allocations while idle.
    pub fn trim_gpu_memory(&self) {
        if let Ok(dxgi3) = self.dxgi_device.cast::<IDXGIDevice3>() {
            unsafe {
                dxgi3.Trim();
            }
        }
    }
}

pub fn trim_shared_gpu_memory() {
    SHARED_DEVICE.with(|slot| {
        if let Some(dev) = slot.borrow().as_ref() {
            dev.trim_gpu_memory();
        }
    });
}

/// Cached GPU bitmap to avoid re-uploading large BGRA buffers (e.g. 4K screenshots / pins) every frame.
/// Includes a fast 64-bit `content_hash` so recycled heap pointers with updated pixels never show stale frames!
pub(crate) struct CachedBitmap {
    pub ptr: usize,
    pub len: usize,
    pub width: u32,
    pub height: u32,
    pub content_hash: u64,
    pub bitmap: ID2D1Bitmap1,
}

/// Hardware-composited per-pixel alpha transparent surface backed by DirectComposition.
/// Supports `trim()` when hidden to shrink backbuffers to 1x1 and reclaim VRAM immediately.
pub struct DCompSurface {
    hwnd: HWND,
    device: Rc<NativeGraphicsDevice>,
    d2d_context: ID2D1DeviceContext,
    solid_brush: Option<ID2D1SolidColorBrush>,
    cached_bitmaps: Vec<CachedBitmap>,
    swap_chain: IDXGISwapChain1,
    target_bitmap: Option<ID2D1Bitmap1>,
    dcomp_target: IDCompositionTarget,
    dcomp_visual: IDCompositionVisual,
    logical_size: Size,
    dpi_scale: f32,
    trimmed: bool,
}

impl DCompSurface {
    pub fn new(
        hwnd: HWND,
        logical_size: Size,
        dpi_scale: f32,
        start_trimmed: bool,
    ) -> Result<Self, SurfaceError> {
        let device = NativeGraphicsDevice::shared()?;
        Self::create_with_device(hwnd, device, logical_size, dpi_scale, start_trimmed)
    }

    fn create_with_device(
        hwnd: HWND,
        device: Rc<NativeGraphicsDevice>,
        logical_size: Size,
        dpi_scale: f32,
        start_trimmed: bool,
    ) -> Result<Self, SurfaceError> {
        unsafe {
            let d2d_context = device
                .d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(|e| SurfaceError::Backend(format!("CreateDeviceContext failed: {e}")))?;

            let solid_brush = d2d_context
                .CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 1.0,
                    },
                    None,
                )
                .ok();

            let (phys_w, phys_h) = if start_trimmed {
                (1u32, 1u32)
            } else {
                (
                    (logical_size.width * dpi_scale).round().max(1.0) as u32,
                    (logical_size.height * dpi_scale).round().max(1.0) as u32,
                )
            };

            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: phys_w,
                Height: phys_h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };

            let swap_chain = device
                .dxgi_factory
                .CreateSwapChainForComposition(&device.d3d_device, &desc, None)
                .map_err(|e| {
                    SurfaceError::Backend(format!("CreateSwapChainForComposition failed: {e}"))
                })?;

            let dcomp_target = device
                .dcomp_device
                .CreateTargetForHwnd(hwnd, true)
                .map_err(|e| SurfaceError::Backend(format!("CreateTargetForHwnd failed: {e}")))?;

            let dcomp_visual = device
                .dcomp_device
                .CreateVisual()
                .map_err(|e| SurfaceError::Backend(format!("CreateVisual failed: {e}")))?;

            dcomp_visual
                .SetContent(&swap_chain)
                .map_err(|e| SurfaceError::Backend(format!("SetContent failed: {e}")))?;
            dcomp_target
                .SetRoot(&dcomp_visual)
                .map_err(|e| SurfaceError::Backend(format!("SetRoot failed: {e}")))?;
            device
                .dcomp_device
                .Commit()
                .map_err(|e| SurfaceError::Backend(format!("DComp Commit failed: {e}")))?;

            let mut surface = Self {
                hwnd,
                device,
                d2d_context,
                solid_brush,
                cached_bitmaps: Vec::new(),
                swap_chain,
                target_bitmap: None,
                dcomp_target,
                dcomp_visual,
                logical_size,
                dpi_scale,
                trimmed: start_trimmed,
            };
            if !start_trimmed {
                surface.bind_backbuffer()?;
            }
            Ok(surface)
        }
    }

    fn bind_backbuffer(&mut self) -> Result<(), SurfaceError> {
        unsafe {
            let back_buffer: IDXGISurface = self
                .swap_chain
                .GetBuffer(0)
                .map_err(|e| SurfaceError::Backend(format!("GetBuffer(0) failed: {e}")))?;

            let dpi = 96.0 * self.dpi_scale;
            let bitmap_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };

            let bitmap = self
                .d2d_context
                .CreateBitmapFromDxgiSurface(&back_buffer, Some(&bitmap_props))
                .map_err(|e| {
                    SurfaceError::Backend(format!("CreateBitmapFromDxgiSurface failed: {e}"))
                })?;

            self.d2d_context.SetTarget(&bitmap);
            self.d2d_context.SetDpi(dpi, dpi);
            self.target_bitmap = Some(bitmap);
            Ok(())
        }
    }

    /// Shrinks the DXGI swap chain to 1x1 and clears cached GPU bitmaps when the window is hidden.
    /// Reclaims up to 32-64 MB VRAM per hidden fullscreen overlay!
    pub fn trim(&mut self) {
        if self.trimmed {
            return;
        }
        unsafe {
            self.d2d_context.SetTarget(None);
            self.target_bitmap = None;
            self.cached_bitmaps.clear();
            let _ = self.swap_chain.ResizeBuffers(
                0,
                1,
                1,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_FLAG(0),
            );
            let _ = self.device.dcomp_device.Commit();
        }
        self.device.trim_gpu_memory();
        self.trimmed = true;
    }

    /// Restores full swap chain buffers if the surface was trimmed while hidden.
    pub fn ensure_allocated(&mut self) -> Result<(), SurfaceError> {
        if !self.trimmed {
            return Ok(());
        }
        self.trimmed = false;
        self.resize(self.logical_size, self.dpi_scale)
    }

    /// Execute a frame draw closure and present with DirectComposition VSync.
    pub fn render_frame<F>(&mut self, draw: F) -> Result<(), SurfaceError>
    where
        F: FnOnce(&mut D2DCanvas<'_>),
    {
        if self.trimmed {
            self.ensure_allocated()?;
        }
        unsafe {
            self.d2d_context.BeginDraw();
            {
                let mut canvas = D2DCanvas::new(
                    &self.d2d_context,
                    &self.device,
                    self.solid_brush.as_ref(),
                    &mut self.cached_bitmaps,
                );
                draw(&mut canvas);
            }

            let end_res: WinResult<()> = self.d2d_context.EndDraw(None, None);
            if let Err(err) = end_res {
                if err.code() == DXGI_ERROR_DEVICE_REMOVED || err.code() == DXGI_ERROR_DEVICE_RESET
                {
                    warn!("D2D EndDraw reported device lost: {err}");
                    return Err(SurfaceError::DeviceLost);
                }
                return Err(SurfaceError::Backend(format!("D2D EndDraw failed: {err}")));
            }

            // DirectComposition synchronizes presentation with DWM VSync automatically;
            // SyncInterval = 0 avoids blocking the UI message loop.
            let hr = self.swap_chain.Present(0, DXGI_PRESENT(0));
            if hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET {
                warn!("DXGI Present reported device lost: {hr:?}");
                return Err(SurfaceError::DeviceLost);
            }
            hr.ok()
                .map_err(|e| SurfaceError::Backend(format!("DXGI Present failed: {e}")))?;

            self.device
                .dcomp_device
                .Commit()
                .map_err(|e| SurfaceError::Backend(format!("DComp Commit failed: {e}")))?;

            Ok(())
        }
    }

    pub fn logical_size(&self) -> Size {
        self.logical_size
    }
}

impl SurfaceBackend for DCompSurface {
    fn resize(&mut self, logical_size: Size, dpi_scale: f32) -> Result<(), SurfaceError> {
        self.logical_size = logical_size;
        self.dpi_scale = dpi_scale;
        if self.trimmed {
            return Ok(());
        }

        let phys_w = (logical_size.width * dpi_scale).round().max(1.0) as u32;
        let phys_h = (logical_size.height * dpi_scale).round().max(1.0) as u32;

        unsafe {
            self.d2d_context.SetTarget(None);
            self.target_bitmap = None;

            self.swap_chain
                .ResizeBuffers(
                    0,
                    phys_w,
                    phys_h,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_FLAG(0),
                )
                .map_err(|e| SurfaceError::Backend(format!("ResizeBuffers failed: {e}")))?;

            self.bind_backbuffer()?;
            let _ = self.dcomp_visual.SetContent(&self.swap_chain);
            let _ = self.dcomp_target.SetRoot(&self.dcomp_visual);
            self.device
                .dcomp_device
                .Commit()
                .map_err(|e| SurfaceError::Backend(format!("DComp Commit on resize failed: {e}")))?;
        }
        Ok(())
    }

    fn dpi_scale(&self) -> f32 {
        self.dpi_scale
    }

    fn recover(&mut self) -> Result<(), SurfaceError> {
        info!("Recovering DCompSurface after device loss...");
        let device = NativeGraphicsDevice::reset_shared()?;
        let rebuilt = Self::create_with_device(
            self.hwnd,
            device,
            self.logical_size,
            self.dpi_scale,
            self.trimmed,
        )?;
        *self = rebuilt;
        Ok(())
    }
}
