use std::ffi::c_void;

use aitiy_screenshot::ScreenshotImage;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
    SelectObject, SetBkMode, SetTextColor, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DT_VCENTER, DT_WORDBREAK,
    FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FONT_QUALITY, HGDIOBJ, TRANSPARENT,
};
use zui_core::Color;

/// Rasterizes Unicode (including Chinese / English / digits) text with smooth GDI antialiasing
/// directly onto a BGRA `ScreenshotImage` without requiring any GPU or COM device.
///
/// Renders white antialiased text onto a temporary black 32-bit DIB, then uses each pixel's
/// grayscale coverage as alpha to blend `color` cleanly onto `img.bgra`.
#[allow(clippy::too_many_arguments)]
pub fn draw_text_onto_bgra(
    img: &mut ScreenshotImage,
    text: &str,
    x: i32,
    y: i32,
    max_w: i32,
    max_h: i32,
    font_px: i32,
    bold: bool,
    centered: bool,
    color: Color,
) {
    if text.is_empty() || img.width == 0 || img.height == 0 || max_w <= 0 || max_h <= 0 {
        return;
    }

    let buf_w = max_w.clamp(1, 4096);
    let buf_h = max_h.clamp(1, 4096);
    let font_height = -(font_px.clamp(8, 220));
    let weight = if bold { 700 } else { 500 };

    let mut wide_face: Vec<u16> = "Microsoft YaHei UI\0".encode_utf16().collect();
    let mut wide_text: Vec<u16> = text.encode_utf16().collect();

    unsafe {
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: buf_w,
                biHeight: -buf_h, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(hdc);
            return;
        };
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
            let _ = DeleteDC(hdc);
            return;
        }

        // Zero-fill black mask canvas
        let byte_len = (buf_w as usize) * (buf_h as usize) * 4;
        std::ptr::write_bytes(bits as *mut u8, 0, byte_len);

        let old_bmp = SelectObject(hdc, HGDIOBJ(hbmp.0));
        // DEFAULT_CHARSET=1, OUT_TT_PRECIS=4, CLIP_DEFAULT_PRECIS=0, ANTIALIASED_QUALITY=4
        let hfont = CreateFontW(
            font_height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            FONT_CHARSET(1),
            FONT_OUTPUT_PRECISION(4),
            FONT_CLIP_PRECISION(0),
            FONT_QUALITY(4),
            0,
            PCWSTR(wide_face.as_mut_ptr()),
        );
        let old_font = if !hfont.is_invalid() {
            SelectObject(hdc, HGDIOBJ(hfont.0))
        } else {
            HGDIOBJ::default()
        };

        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(0x00FF_FFFF));

        let mut rc = RECT {
            left: 0,
            top: 0,
            right: buf_w,
            bottom: buf_h,
        };
        let flags = if centered {
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX
        } else {
            DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX
        };
        DrawTextW(hdc, &mut wide_text, &mut rc, flags);

        let src = std::slice::from_raw_parts(bits as *const u8, byte_len);
        let dst_w = img.width as i32;
        let dst_h = img.height as i32;
        let cr = (color.r.clamp(0.0, 1.0) * 255.0).round() as u32;
        let cg = (color.g.clamp(0.0, 1.0) * 255.0).round() as u32;
        let cb = (color.b.clamp(0.0, 1.0) * 255.0).round() as u32;
        let ca = color.a.clamp(0.0, 1.0);

        for sy in 0..buf_h {
            let dy = y + sy;
            if dy < 0 || dy >= dst_h {
                continue;
            }
            for sx in 0..buf_w {
                let dx = x + sx;
                if dx < 0 || dx >= dst_w {
                    continue;
                }
                let si = ((sy as usize) * (buf_w as usize) + (sx as usize)) * 4;
                // Grayscale antialiasing coverage from white-on-black mask
                let cov = src[si].max(src[si + 1]).max(src[si + 2]);
                if cov == 0 {
                    continue;
                }
                let a = ((cov as f32) * ca).round().clamp(0.0, 255.0) as u32;
                let inv = 255 - a;
                let di = ((dy as usize) * (img.width as usize) + (dx as usize)) * 4;
                img.bgra[di] = ((cb * a + img.bgra[di] as u32 * inv + 127) / 255) as u8;
                img.bgra[di + 1] = ((cg * a + img.bgra[di + 1] as u32 * inv + 127) / 255) as u8;
                img.bgra[di + 2] = ((cr * a + img.bgra[di + 2] as u32 * inv + 127) / 255) as u8;
                img.bgra[di + 3] = 255;
            }
        }

        if !old_font.is_invalid() {
            SelectObject(hdc, old_font);
        }
        if !hfont.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(hfont.0));
        }
        SelectObject(hdc, old_bmp);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        let _ = DeleteDC(hdc);
    }
}
