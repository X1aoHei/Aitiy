use std::cell::RefCell;
use std::rc::Rc;

use tracing::{info, warn};
use windows::core::{Interface, Result as WinResult};
use windows::Win32::Foundation::{CloseHandle, D2DERR_RECREATE_TARGET, HANDLE, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_CAP_STYLE_ROUND,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_LINE_JOIN_ROUND,
    D2D1_STROKE_STYLE_PROPERTIES1, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection, IDWriteTextFormat,
    DWRITE_FACTORY_TYPE_SHARED,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIDevice1, IDXGIDevice3, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
    IDXGISwapChain2, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_PRESENT,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::Threading::WaitForSingleObject;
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
    pub ui_font_family: String,
    pub mono_font_family: String,
    text_format_cache: RefCell<Vec<(TextFormatKey, IDWriteTextFormat)>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct TextFormatKey {
    pub family: String,
    pub size_bits: u32,
    pub weight: u16,
    pub italic: bool,
    pub align: u8,
    pub top_aligned: bool,
}

const UI_FONT_CANDIDATES: &[&str] = &[
    "PingFang SC",
    "Hiragino Sans GB",
    "HarmonyOS Sans SC",
    "Noto Sans SC",
    "Source Han Sans SC",
    "OPPOSans",
    "MiSans",
    "DengXian",
    "Microsoft YaHei UI",
];

const MONO_FONT_CANDIDATES: &[&str] = &[
    "SF Mono",
    "JetBrains Mono",
    "Cascadia Mono",
    "Consolas",
];

fn resolve_preferred_font(
    dwrite: &IDWriteFactory,
    candidates: &[&str],
    fallback: &str,
) -> String {
    unsafe {
        let mut collection: Option<IDWriteFontCollection> = None;
        if dwrite
            .GetSystemFontCollection(&mut collection, false)
            .is_ok()
        {
            if let Some(col) = collection {
                for &name in candidates {
                    let wide = windows::core::HSTRING::from(name);
                    let mut index = 0u32;
                    let mut exists = windows::core::BOOL(0);
                    if col.FindFamilyName(&wide, &mut index, &mut exists).is_ok()
                        && exists.as_bool()
                    {
                        return name.to_string();
                    }
                }
            }
        }
    }
    fallback.to_string()
}

impl NativeGraphicsDevice {
    pub fn shared() -> Result<Rc<Self>, SurfaceError> {
        SHARED_DEVICE.with(|slot| {
            if let Some(dev) = slot.borrow().as_ref() {
                if unsafe { dev.d3d_device.GetDeviceRemovedReason().is_ok() } {
                    return Ok(Rc::clone(dev));
                }
            }
            *slot.borrow_mut() = None;
            let dev = Rc::new(Self::new()?);
            *slot.borrow_mut() = Some(Rc::clone(&dev));
            Ok(dev)
        })
    }

    pub fn reset_shared_if_same(old: &Rc<Self>) -> Result<Rc<Self>, SurfaceError> {
        SHARED_DEVICE.with(|slot| {
            if let Some(cur) = slot.borrow().as_ref() {
                if !Rc::ptr_eq(cur, old)
                    && unsafe { cur.d3d_device.GetDeviceRemovedReason().is_ok() }
                {
                    return Ok(Rc::clone(cur));
                }
            }
            // Clear stale dead device BEFORE calling Self::new() so a transient
            // GPU driver reset failure never leaves a dead device cached.
            *slot.borrow_mut() = None;
            let dev = Rc::new(Self::new()?);
            *slot.borrow_mut() = Some(Rc::clone(&dev));
            Ok(dev)
        })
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
            if let Ok(dxgi1) = dxgi_device.cast::<IDXGIDevice1>() {
                let _ = dxgi1.SetMaximumFrameLatency(1);
            }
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

            let ui_font_family =
                resolve_preferred_font(&dwrite_factory, UI_FONT_CANDIDATES, "Microsoft YaHei UI");
            let mono_font_family =
                resolve_preferred_font(&dwrite_factory, MONO_FONT_CANDIDATES, "Consolas");

            info!(
                ui_font = %ui_font_family,
                mono_font = %mono_font_family,
                "Initialized shared NativeGraphicsDevice (D3D11 + DXGI + DComp + D2D + DWrite)"
            );
            Ok(Self {
                d3d_device,
                dxgi_device,
                dxgi_factory,
                d2d_factory,
                d2d_device,
                dwrite_factory,
                dcomp_device,
                round_stroke,
                ui_font_family,
                mono_font_family,
                text_format_cache: RefCell::new(Vec::with_capacity(16)),
            })
        }
    }

    pub(crate) fn get_or_create_text_format<F>(
        &self,
        family: &str,
        size_bits: u32,
        weight: u16,
        italic: bool,
        align: u8,
        top_aligned: bool,
        create: F,
    ) -> Option<IDWriteTextFormat>
    where
        F: FnOnce(&IDWriteFactory) -> Option<IDWriteTextFormat>,
    {
        {
            let cache = self.text_format_cache.borrow();
            if let Some((_, fmt)) = cache.iter().find(|(k, _)| {
                k.size_bits == size_bits
                    && k.weight == weight
                    && k.align == align
                    && k.italic == italic
                    && k.top_aligned == top_aligned
                    && k.family == family
            }) {
                return Some(fmt.clone());
            }
        }
        let created = create(&self.dwrite_factory)?;
        let mut cache = self.text_format_cache.borrow_mut();
        if cache.len() >= 64 {
            cache.clear();
        }
        cache.push((
            TextFormatKey {
                family: family.to_string(),
                size_bits,
                weight,
                italic,
                align,
                top_aligned,
            },
            created.clone(),
        ));
        Some(created)
    }

    /// Instructs the DXGI / D3D11 driver to release temporary GPU allocations while idle
    /// and clears cached DirectWrite text format objects.
    pub fn trim_gpu_memory(&self) {
        self.text_format_cache.borrow_mut().clear();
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

struct SurfaceResources {
    device: Rc<NativeGraphicsDevice>,
    d2d_context: ID2D1DeviceContext,
    solid_brush: Option<ID2D1SolidColorBrush>,
    cached_bitmaps: Vec<CachedBitmap>,
    static_layer: Option<(u64, ID2D1Bitmap1)>,
    swap_chain: IDXGISwapChain1,
    frame_latency_handle: HANDLE,
    target_bitmap: Option<ID2D1Bitmap1>,
    dcomp_target: IDCompositionTarget,
    dcomp_visual: IDCompositionVisual,
}

impl Drop for SurfaceResources {
    fn drop(&mut self) {
        if !self.frame_latency_handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.frame_latency_handle);
            }
            self.frame_latency_handle = HANDLE::default();
        }
    }
}

fn is_device_lost_hr(hr: windows::core::HRESULT) -> bool {
    hr == DXGI_ERROR_DEVICE_REMOVED
        || hr == DXGI_ERROR_DEVICE_RESET
        || hr == D2DERR_RECREATE_TARGET
}

/// Hardware-composited per-pixel alpha transparent surface backed by DirectComposition.
/// Supports `trim()` when hidden to shrink backbuffers to 1x1 and reclaim VRAM immediately.
/// Device-dependent COM objects live inside `Option<SurfaceResources>` so `recover()` can drop
/// the old `IDCompositionTarget` BEFORE calling `CreateTargetForHwnd(hwnd, true)`.
pub struct DCompSurface {
    hwnd: HWND,
    res: Option<SurfaceResources>,
    logical_size: Size,
    phys_size: (u32, u32),
    dpi_scale: f32,
    trimmed: bool,
}

impl Drop for DCompSurface {
    fn drop(&mut self) {
        if let Some(mut r) = self.res.take() {
            unsafe {
                r.d2d_context.SetTarget(None);
                r.target_bitmap = None;
                r.cached_bitmaps.clear();
                r.static_layer = None;
                let _ = r.dcomp_visual.SetContent(None);
                let _ = r.dcomp_target.SetRoot(None);
                let _ = r.device.dcomp_device.Commit();
            }
        }
    }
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

    fn build_resources(
        hwnd: HWND,
        device: Rc<NativeGraphicsDevice>,
        logical_size: Size,
        dpi_scale: f32,
        start_trimmed: bool,
    ) -> Result<SurfaceResources, SurfaceError> {
        unsafe {
            let d2d_context = device
                .d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(|e| SurfaceError::Backend(format!("CreateDeviceContext failed: {e}")))?;
            // Smooth macOS-style grayscale text antialiasing with zero ClearType color fringing
            d2d_context.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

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
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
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

            // Cap DComp swap-chain latency to 1 frame so high-polling-rate mouse drags
            // never build a 3-frame GPU backlog behind the hardware cursor.
            let frame_latency_handle = if let Ok(sc2) = swap_chain.cast::<IDXGISwapChain2>() {
                let _ = sc2.SetMaximumFrameLatency(1);
                sc2.GetFrameLatencyWaitableObject()
            } else {
                HANDLE::default()
            };

            let mut r = SurfaceResources {
                device,
                d2d_context,
                solid_brush,
                cached_bitmaps: Vec::new(),
                static_layer: None,
                swap_chain,
                frame_latency_handle,
                target_bitmap: None,
                dcomp_target,
                dcomp_visual,
            };
            if !start_trimmed {
                Self::bind_backbuffer_res(&mut r, dpi_scale)?;
            }
            Ok(r)
        }
    }

    fn create_with_device(
        hwnd: HWND,
        device: Rc<NativeGraphicsDevice>,
        logical_size: Size,
        dpi_scale: f32,
        start_trimmed: bool,
    ) -> Result<Self, SurfaceError> {
        let r = Self::build_resources(hwnd, device, logical_size, dpi_scale, start_trimmed)?;
        let phys_size = if start_trimmed {
            (1, 1)
        } else {
            (
                (logical_size.width * dpi_scale).round().max(1.0) as u32,
                (logical_size.height * dpi_scale).round().max(1.0) as u32,
            )
        };
        Ok(Self {
            hwnd,
            res: Some(r),
            logical_size,
            phys_size,
            dpi_scale,
            trimmed: start_trimmed,
        })
    }

    fn bind_backbuffer_res(r: &mut SurfaceResources, dpi_scale: f32) -> Result<(), SurfaceError> {
        unsafe {
            let back_buffer: IDXGISurface = r.swap_chain.GetBuffer(0).map_err(|e| {
                if is_device_lost_hr(e.code()) {
                    SurfaceError::DeviceLost
                } else {
                    SurfaceError::Backend(format!("GetBuffer(0) failed: {e}"))
                }
            })?;

            let dpi = 96.0 * dpi_scale;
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

            let bitmap = r
                .d2d_context
                .CreateBitmapFromDxgiSurface(&back_buffer, Some(&bitmap_props))
                .map_err(|e| {
                    if is_device_lost_hr(e.code()) {
                        SurfaceError::DeviceLost
                    } else {
                        SurfaceError::Backend(format!("CreateBitmapFromDxgiSurface failed: {e}"))
                    }
                })?;

            r.d2d_context.SetTarget(&bitmap);
            r.d2d_context.SetDpi(dpi, dpi);
            r.target_bitmap = Some(bitmap);
            Ok(())
        }
    }

    /// Shrinks the DXGI swap chain to 1x1 and clears cached GPU bitmaps when the window is hidden.
    /// Reclaims up to 32-64 MB VRAM per hidden fullscreen overlay!
    pub fn trim(&mut self) {
        if self.trimmed {
            return;
        }
        if let Some(r) = self.res.as_mut() {
            unsafe {
                r.d2d_context.SetTarget(None);
                r.target_bitmap = None;
                r.cached_bitmaps.clear();
                r.static_layer = None;
                let _ = r.swap_chain.ResizeBuffers(
                    0,
                    1,
                    1,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_SWAP_CHAIN_FLAG(
                        DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0,
                    ),
                );
                let _ = r.device.dcomp_device.Commit();
            }
        }
        self.phys_size = (1, 1);
        self.trimmed = true;
    }

    /// Restores full swap chain buffers if the surface was trimmed while hidden.
    pub fn ensure_allocated(&mut self) -> Result<(), SurfaceError> {
        if !self.trimmed {
            return Ok(());
        }
        self.trimmed = false;
        if let Err(e) = self.resize(self.logical_size, self.dpi_scale) {
            self.trimmed = true;
            return Err(e);
        }
        Ok(())
    }

    /// Execute a frame draw closure and present with DirectComposition VSync.
    pub fn render_frame<F>(&mut self, draw: F) -> Result<(), SurfaceError>
    where
        F: FnOnce(&mut D2DCanvas<'_>),
    {
        if self.res.is_none() {
            return Err(SurfaceError::DeviceLost);
        }
        if self.trimmed {
            self.ensure_allocated()?;
        } else if self.res.as_ref().is_some_and(|r| r.target_bitmap.is_none()) {
            self.resize(self.logical_size, self.dpi_scale)?;
        }
        let r = self.res.as_mut().ok_or(SurfaceError::DeviceLost)?;
        unsafe {
            // Wait up to 4ms for the previous frame to latch so fast GPUs don't build a queue
            // while entry-level GPUs (e.g. GT 610 @ 60Hz) never miss a VSync and drop to 30 FPS.
            if !r.frame_latency_handle.is_invalid() {
                let _ = WaitForSingleObject(r.frame_latency_handle, 4);
            }
            r.d2d_context.BeginDraw();
            {
                let mut canvas = D2DCanvas::new(
                    &r.d2d_context,
                    &r.device,
                    r.solid_brush.as_ref(),
                    &mut r.cached_bitmaps,
                    &mut r.static_layer,
                );
                draw(&mut canvas);
            }

            let end_res: WinResult<()> = r.d2d_context.EndDraw(None, None);
            if let Err(err) = end_res {
                if is_device_lost_hr(err.code()) {
                    warn!("D2D EndDraw reported device lost: {err}");
                    return Err(SurfaceError::DeviceLost);
                }
                return Err(SurfaceError::Backend(format!("D2D EndDraw failed: {err}")));
            }

            // DirectComposition synchronizes presentation with DWM VSync automatically;
            // SyncInterval = 0 avoids blocking the UI message loop.
            let hr = r.swap_chain.Present(0, DXGI_PRESENT(0));
            if is_device_lost_hr(hr) {
                warn!("DXGI Present reported device lost: {hr:?}");
                return Err(SurfaceError::DeviceLost);
            }
            hr.ok()
                .map_err(|e| SurfaceError::Backend(format!("DXGI Present failed: {e}")))?;

            if let Err(err) = r.device.dcomp_device.Commit() {
                if is_device_lost_hr(err.code()) {
                    return Err(SurfaceError::DeviceLost);
                }
                return Err(SurfaceError::Backend(format!("DComp Commit failed: {err}")));
            }

            Ok(())
        }
    }

    pub fn logical_size(&self) -> Size {
        self.logical_size
    }
}

impl SurfaceBackend for DCompSurface {
    fn resize(&mut self, logical_size: Size, dpi_scale: f32) -> Result<(), SurfaceError> {
        let prev_dpi = self.dpi_scale;
        self.logical_size = logical_size;
        self.dpi_scale = dpi_scale;
        if self.trimmed {
            return Ok(());
        }
        let phys_w = (logical_size.width * dpi_scale).round().max(1.0) as u32;
        let phys_h = (logical_size.height * dpi_scale).round().max(1.0) as u32;
        let r = self.res.as_mut().ok_or(SurfaceError::DeviceLost)?;
        if (phys_w, phys_h) == self.phys_size
            && (dpi_scale - prev_dpi).abs() < 1e-4
            && r.target_bitmap.is_some()
        {
            return Ok(());
        }

        unsafe {
            r.d2d_context.SetTarget(None);
            r.target_bitmap = None;
            r.static_layer = None;

            if let Err(err) = r.swap_chain.ResizeBuffers(
                0,
                phys_w,
                phys_h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(
                    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0,
                ),
            ) {
                if is_device_lost_hr(err.code()) {
                    return Err(SurfaceError::DeviceLost);
                }
                return Err(SurfaceError::Backend(format!("ResizeBuffers failed: {err}")));
            }

            Self::bind_backbuffer_res(r, dpi_scale)?;
            let _ = r.dcomp_visual.SetContent(&r.swap_chain);
            let _ = r.dcomp_target.SetRoot(&r.dcomp_visual);
            if let Err(err) = r.device.dcomp_device.Commit() {
                if is_device_lost_hr(err.code()) {
                    return Err(SurfaceError::DeviceLost);
                }
                return Err(SurfaceError::Backend(format!(
                    "DComp Commit on resize failed: {err}"
                )));
            }
        }
        self.phys_size = (phys_w, phys_h);
        Ok(())
    }

    fn dpi_scale(&self) -> f32 {
        self.dpi_scale
    }

    fn recover(&mut self) -> Result<(), SurfaceError> {
        info!("Recovering DCompSurface after device loss...");
        // Detach and commit old IDCompositionTarget BEFORE CreateTargetForHwnd to avoid
        // DCOMPOSITION_ERROR_WINDOW_ALREADY_COMPOSED.
        let old_device = self.res.take().map(|mut r| {
            unsafe {
                r.d2d_context.SetTarget(None);
                r.target_bitmap = None;
                r.cached_bitmaps.clear();
                r.static_layer = None;
                let _ = r.dcomp_visual.SetContent(None);
                let _ = r.dcomp_target.SetRoot(None);
                let _ = r.device.dcomp_device.Commit();
            }
            Rc::clone(&r.device)
        });
        let device = match old_device {
            Some(old) => NativeGraphicsDevice::reset_shared_if_same(&old)?,
            None => NativeGraphicsDevice::shared()?,
        };
        let rebuilt = Self::build_resources(
            self.hwnd,
            device,
            self.logical_size,
            self.dpi_scale,
            self.trimmed,
        )?;
        self.phys_size = if self.trimmed {
            (1, 1)
        } else {
            (
                (self.logical_size.width * self.dpi_scale).round().max(1.0) as u32,
                (self.logical_size.height * self.dpi_scale).round().max(1.0) as u32,
            )
        };
        self.res = Some(rebuilt);
        Ok(())
    }
}
