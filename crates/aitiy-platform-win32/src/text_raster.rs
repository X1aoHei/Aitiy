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
/// directly onto a BGRA `ScreenshotImage`.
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
    draw_styled_text_onto_bgra(
        img,
        text,
        x,
        y,
        max_w,
        max_h,
        font_px,
        bold,
        false,
        false,
        centered,
        color,
        None,
        None,
        false,
    );
}

/// SnowAir-grade styled Unicode text rasterizer onto BGRA `ScreenshotImage`:
/// - Supports Bold, Italic, Underline (`CreateFontW` with `ANTIALIASED_QUALITY`).
/// - Supports optional rounded pill backdrop (`bg_pill`) tightly fitted to actual rendered glyphs.
/// - Supports optional grounded drop shadow (`shadow`).
/// - Supports mathematically smooth Euclidean radial outline stroke (`stroke = Some((color, radius_px))`)
///   computed via circular morphological dilation of the antialiased glyph alpha mask (zero notches!).
#[allow(clippy::too_many_arguments)]
pub fn draw_styled_text_onto_bgra(
    img: &mut ScreenshotImage,
    text: &str,
    x: i32,
    y: i32,
    max_w: i32,
    max_h: i32,
    font_px: i32,
    bold: bool,
    italic: bool,
    underline: bool,
    centered: bool,
    color: Color,
    stroke: Option<(Color, f32)>,
    bg_pill: Option<Color>,
    shadow: bool,
) {
    if text.is_empty() || img.width == 0 || img.height == 0 || max_w <= 0 || max_h <= 0 {
        return;
    }

    let stroke_r = stroke.map(|(_, w)| w.clamp(0.0, 14.0)).unwrap_or(0.0);
    let pad = if centered {
        0
    } else {
        (stroke_r.ceil() as i32 + 4).max(4)
    };
    let buf_w = (max_w + pad * 2).clamp(1, 4096);
    let buf_h = (max_h + pad * 2).clamp(1, 4096);
    let font_height = -(font_px.clamp(8, 220));
    let weight = if bold { 700 } else { 400 };

    let mut wide_face: Vec<u16> = "Microsoft YaHei\0".encode_utf16().collect();
    let mut wide_text: Vec<u16> = text.encode_utf16().collect();

    let mask: Vec<u8> = unsafe {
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
            u32::from(italic),
            u32::from(underline),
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
            left: pad,
            top: pad,
            right: buf_w - pad,
            bottom: buf_h - pad,
        };
        let flags = if centered {
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX
        } else {
            DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX
        };
        DrawTextW(hdc, &mut wide_text, &mut rc, flags);

        let src = std::slice::from_raw_parts(bits as *const u8, byte_len);
        let mut cov = vec![0u8; (buf_w as usize) * (buf_h as usize)];
        for (i, px) in src.chunks_exact(4).enumerate() {
            cov[i] = px[0].max(px[1]).max(px[2]);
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
        cov
    };

    // Find tight bounding box of non-zero glyph coverage so dilation & pill are ultra-fast
    let bw = buf_w as usize;
    let bh = buf_h as usize;
    let mut min_x = bw;
    let mut min_y = bh;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    for sy in 0..bh {
        let row = &mask[sy * bw..(sy + 1) * bw];
        for (sx, &v) in row.iter().enumerate() {
            if v > 0 {
                min_x = min_x.min(sx);
                min_y = min_y.min(sy);
                max_x = max_x.max(sx);
                max_y = max_y.max(sy);
            }
        }
    }
    if min_x > max_x || min_y > max_y {
        return;
    }

    let origin_x = x - pad;
    let origin_y = y - pad;

    // 1. Optional rounded pill backdrop fitted tightly to rendered text
    if let Some(pill_col) = bg_pill {
        let px_pad = ((font_px as f32) * 0.45).round().clamp(8.0, 22.0) as i32;
        let py_pad = ((font_px as f32) * 0.28).round().clamp(5.0, 14.0) as i32;
        let rx0 = origin_x + min_x as i32 - px_pad;
        let ry0 = origin_y + min_y as i32 - py_pad;
        let rx1 = origin_x + max_x as i32 + px_pad + 1;
        let ry1 = origin_y + max_y as i32 + py_pad + 1;
        let radius = ((font_px as f32) * 0.32).clamp(5.0, 16.0);
        // Subtle pill drop shadow + rounded pill fill
        blend_rounded_rect_bgra(
            img,
            rx0,
            ry0 + 2,
            rx1,
            ry1 + 2,
            radius,
            Color::rgba(0.0, 0.0, 0.0, 0.24),
        );
        blend_rounded_rect_bgra(img, rx0, ry0, rx1, ry1, radius, pill_col);
    }

    // 2. Compute smooth Euclidean radial outline mask (if stroke enabled)
    let outline_mask = if let Some((_, radius)) = stroke {
        if radius > 0.2 {
            let ri = radius.ceil() as i32;
            let mut kernel: Vec<(i32, i32, f32)> = Vec::new();
            for dy in -ri..=ri {
                for dx in -ri..=ri {
                    let dist = ((dx * dx + dy * dy) as f32).sqrt();
                    if dist <= radius + 0.5 {
                        let w = (radius + 0.5 - dist).clamp(0.0, 1.0);
                        kernel.push((dx, dy, w));
                    }
                }
            }
            let x0 = min_x.saturating_sub(ri as usize);
            let y0 = min_y.saturating_sub(ri as usize);
            let x1 = (max_x + ri as usize).min(bw - 1);
            let y1 = (max_y + ri as usize).min(bh - 1);
            let mut dilated = vec![0u8; bw * bh];
            for sy in y0..=y1 {
                for sx in x0..=x1 {
                    let mut best = 0.0f32;
                    for &(dx, dy, kw) in &kernel {
                        let nx = sx as i32 + dx;
                        let ny = sy as i32 + dy;
                        if nx >= 0 && nx < buf_w && ny >= 0 && ny < buf_h {
                            let v = mask[(ny as usize) * bw + (nx as usize)] as f32 * kw;
                            if v > best {
                                best = v;
                                if best >= 254.5 {
                                    break;
                                }
                            }
                        }
                    }
                    dilated[sy * bw + sx] = best.round().clamp(0.0, 255.0) as u8;
                }
            }
            Some((dilated, x0, y0, x1, y1))
        } else {
            None
        }
    } else {
        None
    };

    // 3. Soft grounded drop shadow
    if shadow {
        let shadow_dy = ((font_px as f32) * 0.08).round().clamp(1.0, 4.0) as i32;
        let shadow_alpha = if outline_mask.is_some() { 0.28 } else { 0.45 };
        if let Some((ref omask, ox0, oy0, ox1, oy1)) = outline_mask {
            blend_mask_onto_bgra(
                img,
                omask,
                bw,
                ox0,
                oy0,
                ox1,
                oy1,
                origin_x,
                origin_y + shadow_dy,
                Color::rgba(0.0, 0.0, 0.0, shadow_alpha),
            );
        } else {
            blend_mask_onto_bgra(
                img,
                &mask,
                bw,
                min_x,
                min_y,
                max_x,
                max_y,
                origin_x,
                origin_y + shadow_dy,
                Color::rgba(0.0, 0.0, 0.0, shadow_alpha),
            );
        }
    }

    // 4. Smooth radial outline stroke
    if let (Some((stroke_col, _)), Some((ref omask, ox0, oy0, ox1, oy1))) = (stroke, outline_mask) {
        blend_mask_onto_bgra(img, omask, bw, ox0, oy0, ox1, oy1, origin_x, origin_y, stroke_col);
    }

    // 5. Crisp foreground glyphs
    blend_mask_onto_bgra(img, &mask, bw, min_x, min_y, max_x, max_y, origin_x, origin_y, color);
}

#[allow(clippy::too_many_arguments)]
fn blend_mask_onto_bgra(
    img: &mut ScreenshotImage,
    mask: &[u8],
    bw: usize,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    origin_x: i32,
    origin_y: i32,
    color: Color,
) {
    let dst_w = img.width as i32;
    let dst_h = img.height as i32;
    let cr = (color.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let cg = (color.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let cb = (color.b.clamp(0.0, 1.0) * 255.0).round() as u32;
    let ca = color.a.clamp(0.0, 1.0);

    for sy in y0..=y1 {
        let dy = origin_y + sy as i32;
        if dy < 0 || dy >= dst_h {
            continue;
        }
        let row_off = sy * bw;
        for sx in x0..=x1 {
            let cov = mask[row_off + sx];
            if cov == 0 {
                continue;
            }
            let dx = origin_x + sx as i32;
            if dx < 0 || dx >= dst_w {
                continue;
            }
            let a = ((cov as f32) * ca).round().clamp(0.0, 255.0) as u32;
            if a == 0 {
                continue;
            }
            let inv = 255 - a;
            let di = ((dy as usize) * (img.width as usize) + (dx as usize)) * 4;
            img.bgra[di] = ((cb * a + img.bgra[di] as u32 * inv + 127) / 255) as u8;
            img.bgra[di + 1] = ((cg * a + img.bgra[di + 1] as u32 * inv + 127) / 255) as u8;
            img.bgra[di + 2] = ((cr * a + img.bgra[di + 2] as u32 * inv + 127) / 255) as u8;
            img.bgra[di + 3] = 255;
        }
    }
}

fn blend_rounded_rect_bgra(
    img: &mut ScreenshotImage,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: f32,
    color: Color,
) {
    let dst_w = img.width as i32;
    let dst_h = img.height as i32;
    let cx0 = x0.max(0);
    let cy0 = y0.max(0);
    let cx1 = x1.min(dst_w);
    let cy1 = y1.min(dst_h);
    if cx0 >= cx1 || cy0 >= cy1 {
        return;
    }
    let cr = (color.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let cg = (color.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let cb = (color.b.clamp(0.0, 1.0) * 255.0).round() as u32;
    let ca = color.a.clamp(0.0, 1.0);
    let r = radius.min(((x1 - x0) as f32 * 0.5).min((y1 - y0) as f32 * 0.5));
    let left_c = x0 as f32 + r;
    let right_c = x1 as f32 - r;
    let top_c = y0 as f32 + r;
    let bot_c = y1 as f32 - r;

    for py in cy0..cy1 {
        let fy = py as f32 + 0.5;
        for px in cx0..cx1 {
            let fx = px as f32 + 0.5;
            let dx = if fx < left_c {
                left_c - fx
            } else if fx > right_c {
                fx - right_c
            } else {
                0.0
            };
            let dy = if fy < top_c {
                top_c - fy
            } else if fy > bot_c {
                fy - bot_c
            } else {
                0.0
            };
            let cov = if dx > 0.0 && dy > 0.0 {
                let d = (dx * dx + dy * dy).sqrt();
                (r + 0.5 - d).clamp(0.0, 1.0)
            } else {
                1.0
            };
            if cov <= 0.0 {
                continue;
            }
            let a = (cov * ca * 255.0).round().clamp(0.0, 255.0) as u32;
            let inv = 255 - a;
            let di = ((py as usize) * (img.width as usize) + (px as usize)) * 4;
            img.bgra[di] = ((cb * a + img.bgra[di] as u32 * inv + 127) / 255) as u8;
            img.bgra[di + 1] = ((cg * a + img.bgra[di + 1] as u32 * inv + 127) / 255) as u8;
            img.bgra[di + 2] = ((cr * a + img.bgra[di + 2] as u32 * inv + 127) / 255) as u8;
            img.bgra[di + 3] = 255;
        }
    }
}
