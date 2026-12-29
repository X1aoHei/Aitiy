use aitiy_platform::{PlatformError, ScreenCapture};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    SRCCOPY,
};
use zui_core::Rect;

/// Stateful GDI screen capture session that retains `(mem_dc, hbitmap, bits)` across frames
/// of identical dimensions, avoiding per-frame kernel GDI object creation/destruction.
pub struct ReusableScreenCapture {
    mem_dc: HDC,
    hbitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut std::ffi::c_void,
    width: i32,
    height: i32,
}

unsafe impl Send for ReusableScreenCapture {}

impl ReusableScreenCapture {
    pub fn new() -> Self {
        Self {
            mem_dc: HDC::default(),
            hbitmap: HBITMAP::default(),
            old_obj: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
            width: 0,
            height: 0,
        }
    }

    fn release_gdi(&mut self) {
        unsafe {
            if !self.mem_dc.is_invalid() {
                if !self.old_obj.is_invalid() {
                    let _ = SelectObject(self.mem_dc, self.old_obj);
                    self.old_obj = HGDIOBJ::default();
                }
                if !self.hbitmap.is_invalid() {
                    let _ = DeleteObject(self.hbitmap.into());
                    self.hbitmap = HBITMAP::default();
                }
                let _ = DeleteDC(self.mem_dc);
                self.mem_dc = HDC::default();
            }
        }
        self.bits = std::ptr::null_mut();
        self.width = 0;
        self.height = 0;
    }

    pub fn capture_rect_bgra(
        &mut self,
        rect: Rect,
        buf: &mut Vec<u8>,
    ) -> Result<(u32, u32), PlatformError> {
        let w = rect.width.round().max(1.0) as i32;
        let h = rect.height.round().max(1.0) as i32;
        let x = rect.x.round() as i32;
        let y = rect.y.round() as i32;

        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return Err(PlatformError::Os("GetDC(NULL) failed".into()));
            }
            if self.width != w || self.height != h || self.mem_dc.is_invalid() || self.bits.is_null()
            {
                self.release_gdi();
                let mem_dc = CreateCompatibleDC(Some(screen_dc));
                if mem_dc.is_invalid() {
                    let _ = ReleaseDC(None, screen_dc);
                    return Err(PlatformError::Os("CreateCompatibleDC failed".into()));
                }
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w,
                        biHeight: -h,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
                let hbitmap =
                    match CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                        Ok(hb) => hb,
                        Err(e) => {
                            let _ = DeleteDC(mem_dc);
                            let _ = ReleaseDC(None, screen_dc);
                            return Err(PlatformError::Os(format!("CreateDIBSection failed: {e}")));
                        }
                    };
                let old_obj = SelectObject(mem_dc, hbitmap.into());
                self.mem_dc = mem_dc;
                self.hbitmap = hbitmap;
                self.old_obj = old_obj;
                self.bits = bits;
                self.width = w;
                self.height = h;
            }

            let blt_res = BitBlt(self.mem_dc, 0, 0, w, h, Some(screen_dc), x, y, SRCCOPY);
            let _ = ReleaseDC(None, screen_dc);
            blt_res.map_err(|e| PlatformError::Os(format!("BitBlt failed: {e}")))?;

            let byte_len = (w as usize) * (h as usize) * 4;
            buf.resize(byte_len, 0);
            std::ptr::copy_nonoverlapping(self.bits as *const u8, buf.as_mut_ptr(), byte_len);
            for px in buf.chunks_exact_mut(4) {
                px[3] = 255;
            }
            Ok((w as u32, h as u32))
        }
    }
}

impl Default for ReusableScreenCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ReusableScreenCapture {
    fn drop(&mut self) {
        self.release_gdi();
    }
}

pub struct Win32ScreenCapture;

impl Win32ScreenCapture {
    /// Captures `rect` into a caller-owned reusable `buf` (zero heap allocation on repeated polls).
    pub fn capture_rect_into_bgra(
        &self,
        rect: Rect,
        buf: &mut Vec<u8>,
    ) -> Result<(u32, u32), PlatformError> {
        let w = rect.width.round().max(1.0) as i32;
        let h = rect.height.round().max(1.0) as i32;
        let x = rect.x.round() as i32;
        let y = rect.y.round() as i32;

        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return Err(PlatformError::Os("GetDC(NULL) failed".into()));
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                let _ = ReleaseDC(None, screen_dc);
                return Err(PlatformError::Os("CreateCompatibleDC failed".into()));
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let hbitmap = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| {
                    let _ = DeleteDC(mem_dc);
                    let _ = ReleaseDC(None, screen_dc);
                    PlatformError::Os(format!("CreateDIBSection failed: {e}"))
                })?;

            let old_obj = SelectObject(mem_dc, hbitmap.into());
            // Use plain SRCCOPY (never CAPTUREBLT) to avoid win32k/DWM kernel deadlocks
            // when capturing from a process that owns DirectComposition topmost windows.
            let blt_res = BitBlt(mem_dc, 0, 0, w, h, Some(screen_dc), x, y, SRCCOPY);

            let byte_len = (w as usize) * (h as usize) * 4;
            if blt_res.is_ok() && !bits.is_null() {
                buf.resize(byte_len, 0);
                std::ptr::copy_nonoverlapping(bits as *const u8, buf.as_mut_ptr(), byte_len);
                // Ensure alpha channel is 255 for Direct2D premultiplied rendering
                for px in buf.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }

            let _ = SelectObject(mem_dc, old_obj);
            let _ = DeleteObject(hbitmap.into());
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);

            blt_res.map_err(|e| PlatformError::Os(format!("BitBlt failed: {e}")))?;
            Ok((w as u32, h as u32))
        }
    }
}

impl ScreenCapture for Win32ScreenCapture {
    fn capture_rect_bgra(&self, rect: Rect) -> Result<(u32, u32, Vec<u8>), PlatformError> {
        let mut buf = Vec::new();
        let (w, h) = self.capture_rect_into_bgra(rect, &mut buf)?;
        Ok((w, h, buf))
    }
}
