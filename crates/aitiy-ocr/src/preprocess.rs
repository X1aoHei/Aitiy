use aitiy_screenshot::ScreenshotImage;
use zui_core::Rect;

/// Estimates the dominant border background color (BGRA, opaque) and average Rec.709 luminance
/// (0..255) by sampling pixels along all four outer edges of the image.
pub fn estimate_border_color_and_luma(img: &ScreenshotImage) -> ([u8; 4], f32) {
    if img.width == 0 || img.height == 0 || img.bgra.len() < (img.width as usize * img.height as usize * 4) {
        return ([255, 255, 255, 255], 255.0);
    }
    let w = img.width as usize;
    let h = img.height as usize;
    let step_x = (w / 48).max(1);
    let step_y = (h / 48).max(1);

    let mut bs = Vec::with_capacity(200);
    let mut gs = Vec::with_capacity(200);
    let mut rs = Vec::with_capacity(200);
    let mut luma_sum = 0.0f64;
    let mut count = 0u64;

    let mut sample = |x: usize, y: usize| {
        let idx = (y * w + x) * 4;
        let b = img.bgra[idx];
        let g = img.bgra[idx + 1];
        let r = img.bgra[idx + 2];
        bs.push(b);
        gs.push(g);
        rs.push(r);
        luma_sum += 0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64;
        count += 1;
    };

    for x in (0..w).step_by(step_x) {
        sample(x, 0);
        if h > 1 {
            sample(x, h - 1);
        }
    }
    for y in (1..h.saturating_sub(1)).step_by(step_y) {
        sample(0, y);
        if w > 1 {
            sample(w - 1, y);
        }
    }

    if count == 0 {
        return ([255, 255, 255, 255], 255.0);
    }

    bs.sort_unstable();
    gs.sort_unstable();
    rs.sort_unstable();
    let mid = bs.len() / 2;
    let bgra = [bs[mid], gs[mid], rs[mid], 255];
    let avg_luma = (luma_sum / count as f64) as f32;
    (bgra, avg_luma)
}

/// Returns `true` when the screenshot predominantly has a dark background (dark IDE, terminal,
/// dark-mode webpage) where inverting to dark-on-light dramatically improves WinRT OCR accuracy.
pub fn is_dark_background(img: &ScreenshotImage) -> bool {
    let (_, border_luma) = estimate_border_color_and_luma(img);
    if border_luma < 122.0 {
        return true;
    }
    // Also check interior sample in case the user cropped tightly inside a dark box with a bright border
    let w = img.width as usize;
    let h = img.height as usize;
    if w < 4 || h < 4 || img.bgra.len() < w * h * 4 {
        return border_luma < 128.0;
    }
    let sx = (w / 24).max(1);
    let sy = (h / 24).max(1);
    let mut sum = 0.0f64;
    let mut n = 0u64;
    for y in (0..h).step_by(sy) {
        for x in (0..w).step_by(sx) {
            let i = (y * w + x) * 4;
            sum += 0.2126 * img.bgra[i + 2] as f64
                + 0.7152 * img.bgra[i + 1] as f64
                + 0.0722 * img.bgra[i] as f64;
            n += 1;
        }
    }
    n > 0 && (sum / n as f64) < 110.0
}

#[inline]
fn cubic_weight(t: f32) -> f32 {
    // Catmull-Rom spline (a = -0.5): crisp text edges with minimal ringing
    let x = t.abs();
    if x <= 1.0 {
        1.5 * x * x * x - 2.5 * x * x + 1.0
    } else if x < 2.0 {
        -0.5 * x * x * x + 2.5 * x * x - 4.0 * x + 2.0
    } else {
        0.0
    }
}

/// Resizes an image using separable Catmull-Rom bicubic filtering for sharp text strokes.
pub fn resize_bicubic(img: &ScreenshotImage, dst_w: u32, dst_h: u32) -> ScreenshotImage {
    let dst_w = dst_w.max(1);
    let dst_h = dst_h.max(1);
    if img.width == 0 || img.height == 0 || img.bgra.len() < (img.width as usize * img.height as usize * 4) {
        return ScreenshotImage::new(dst_w, dst_h, vec![255u8; dst_w as usize * dst_h as usize * 4]);
    }
    if img.width == dst_w && img.height == dst_h {
        return img.clone();
    }

    let sw = img.width as usize;
    let sh = img.height as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;

    // Pass 1: horizontal resize into f32 intermediate buffer (sh x dw x 3 BGR)
    let scale_x = sw as f32 / dw as f32;
    let mut temp = vec![0.0f32; sh * dw * 3];

    let mut x_taps: Vec<([usize; 4], [f32; 4])> = Vec::with_capacity(dw);
    for dx in 0..dw {
        let sx = (dx as f32 + 0.5) * scale_x - 0.5;
        let ix = sx.floor() as isize;
        let fx = sx - ix as f32;
        let mut idxs = [0usize; 4];
        let mut ws = [0.0f32; 4];
        let mut wsum = 0.0f32;
        for k in 0..4 {
            let p = (ix + k as isize - 1).clamp(0, sw as isize - 1) as usize;
            let wt = cubic_weight(fx - (k as f32 - 1.0));
            idxs[k] = p;
            ws[k] = wt;
            wsum += wt;
        }
        if wsum.abs() > 1e-6 {
            for wt in &mut ws {
                *wt /= wsum;
            }
        }
        x_taps.push((idxs, ws));
    }

    for y in 0..sh {
        let row_src = y * sw * 4;
        let row_tmp = y * dw * 3;
        for (dx, (idxs, ws)) in x_taps.iter().enumerate() {
            let mut b = 0.0f32;
            let mut g = 0.0f32;
            let mut r = 0.0f32;
            for k in 0..4 {
                let sidx = row_src + idxs[k] * 4;
                let wt = ws[k];
                b += img.bgra[sidx] as f32 * wt;
                g += img.bgra[sidx + 1] as f32 * wt;
                r += img.bgra[sidx + 2] as f32 * wt;
            }
            let tidx = row_tmp + dx * 3;
            temp[tidx] = b;
            temp[tidx + 1] = g;
            temp[tidx + 2] = r;
        }
    }

    // Pass 2: vertical resize from temp (sh x dw x 3) -> out (dh x dw x 4 BGRA)
    let scale_y = sh as f32 / dh as f32;
    let mut out = vec![255u8; dw * dh * 4];
    for dy in 0..dh {
        let sy = (dy as f32 + 0.5) * scale_y - 0.5;
        let iy = sy.floor() as isize;
        let fy = sy - iy as f32;
        let mut idxs = [0usize; 4];
        let mut ws = [0.0f32; 4];
        let mut wsum = 0.0f32;
        for k in 0..4 {
            let p = (iy + k as isize - 1).clamp(0, sh as isize - 1) as usize;
            let wt = cubic_weight(fy - (k as f32 - 1.0));
            idxs[k] = p;
            ws[k] = wt;
            wsum += wt;
        }
        if wsum.abs() > 1e-6 {
            for wt in &mut ws {
                *wt /= wsum;
            }
        }
        let row_dst = dy * dw * 4;
        for dx in 0..dw {
            let mut b = 0.0f32;
            let mut g = 0.0f32;
            let mut r = 0.0f32;
            for k in 0..4 {
                let tidx = (idxs[k] * dw + dx) * 3;
                let wt = ws[k];
                b += temp[tidx] * wt;
                g += temp[tidx + 1] * wt;
                r += temp[tidx + 2] * wt;
            }
            let oidx = row_dst + dx * 4;
            out[oidx] = b.round().clamp(0.0, 255.0) as u8;
            out[oidx + 1] = g.round().clamp(0.0, 255.0) as u8;
            out[oidx + 2] = r.round().clamp(0.0, 255.0) as u8;
            out[oidx + 3] = 255;
        }
    }

    ScreenshotImage::new(dst_w, dst_h, out)
}

/// Pads all four sides of `img` with `pad` pixels of opaque `fill_bgra`.
pub fn pad_border(img: &ScreenshotImage, pad: u32, fill_bgra: [u8; 4]) -> ScreenshotImage {
    if pad == 0 || img.width == 0 || img.height == 0 {
        return img.clone();
    }
    let nw = img.width.saturating_add(pad.saturating_mul(2));
    let nh = img.height.saturating_add(pad.saturating_mul(2));
    let mut out = vec![0u8; nw as usize * nh as usize * 4];
    for px in out.chunks_exact_mut(4) {
        px.copy_from_slice(&[fill_bgra[0], fill_bgra[1], fill_bgra[2], 255]);
    }
    let src_stride = img.width as usize * 4;
    let dst_stride = nw as usize * 4;
    let pad_us = pad as usize;
    for y in 0..img.height as usize {
        let s0 = y * src_stride;
        let d0 = (y + pad_us) * dst_stride + pad_us * 4;
        if s0 + src_stride <= img.bgra.len() && d0 + src_stride <= out.len() {
            out[d0..d0 + src_stride].copy_from_slice(&img.bgra[s0..s0 + src_stride]);
            // Ensure alpha channel is strictly opaque (WinRT SoftwareBitmap expects valid alpha)
            for px in out[d0..d0 + src_stride].chunks_exact_mut(4) {
                px[3] = 255;
            }
        }
    }
    ScreenshotImage::new(nw, nh, out)
}

/// Applies optional dark-mode inversion, gentle low-contrast normalization, and a 3x3 unsharp mask
/// to make thin ClearType/anti-aliased text crisp for OCR engines.
pub fn enhance_for_ocr(img: &ScreenshotImage, invert: bool, sharpen_amount: f32) -> ScreenshotImage {
    let w = img.width as usize;
    let h = img.height as usize;
    if w == 0 || h == 0 || img.bgra.len() < w * h * 4 {
        return img.clone();
    }

    // Build luminance histogram to check if contrast normalization is beneficial
    let mut hist = [0u32; 256];
    let step = ((w * h) / 20_000).max(1);
    let mut sampled = 0u32;
    for p in (0..(w * h)).step_by(step) {
        let i = p * 4;
        let mut b = img.bgra[i];
        let mut g = img.bgra[i + 1];
        let mut r = img.bgra[i + 2];
        if invert {
            b = 255 - b;
            g = 255 - g;
            r = 255 - r;
        }
        let luma = ((54 * r as u32 + 183 * g as u32 + 19 * b as u32) >> 8).min(255) as usize;
        hist[luma] += 1;
        sampled += 1;
    }

    let lo_target = (sampled / 100).max(1);
    let hi_target = sampled.saturating_sub(lo_target);
    let mut acc = 0u32;
    let mut p_lo = 0u8;
    let mut p_hi = 255u8;
    for (v, &c) in hist.iter().enumerate() {
        acc += c;
        if acc >= lo_target {
            p_lo = v as u8;
            break;
        }
    }
    acc = 0;
    for (v, &c) in hist.iter().enumerate() {
        acc += c;
        if acc >= hi_target {
            p_hi = v as u8;
            break;
        }
    }
    // Stretch contrast gently if dynamic range is noticeably compressed (e.g., muted gray theme)
    let do_stretch = (p_hi as i32 - p_lo as i32) >= 24 && (p_lo > 12 || p_hi < 242);
    let mut lut = [0u8; 256];
    if do_stretch {
        let span = (p_hi - p_lo) as f32;
        for v in 0..256 {
            let norm = ((v as f32 - p_lo as f32) / span).clamp(0.0, 1.0);
            lut[v] = (norm * 255.0).round() as u8;
        }
    } else {
        for v in 0..256 {
            lut[v] = v as u8;
        }
    }

    let mut base = vec![255u8; w * h * 4];
    for i in (0..(w * h * 4)).step_by(4) {
        let (mut b, mut g, mut r) = (img.bgra[i], img.bgra[i + 1], img.bgra[i + 2]);
        if invert {
            b = 255 - b;
            g = 255 - g;
            r = 255 - r;
        }
        base[i] = lut[b as usize];
        base[i + 1] = lut[g as usize];
        base[i + 2] = lut[r as usize];
        base[i + 3] = 255;
    }

    if sharpen_amount <= 0.01 || w < 3 || h < 3 {
        return ScreenshotImage::new(img.width, img.height, base);
    }

    let k = sharpen_amount.clamp(0.0, 1.2);
    let mut out = base.clone();
    for y in 1..(h - 1) {
        let r_up = (y - 1) * w * 4;
        let r_mid = y * w * 4;
        let r_dn = (y + 1) * w * 4;
        for x in 1..(w - 1) {
            let xm = x * 4;
            let xl = xm - 4;
            let xr = xm + 4;
            for c in 0..3 {
                let center = base[r_mid + xm + c] as f32;
                let blur = (base[r_up + xl + c] as f32
                    + base[r_up + xm + c] as f32 * 2.0
                    + base[r_up + xr + c] as f32
                    + base[r_mid + xl + c] as f32 * 2.0
                    + center * 4.0
                    + base[r_mid + xr + c] as f32 * 2.0
                    + base[r_dn + xl + c] as f32
                    + base[r_dn + xm + c] as f32 * 2.0
                    + base[r_dn + xr + c] as f32)
                    * (1.0 / 16.0);
                let sharp = center + k * (center - blur);
                out[r_mid + xm + c] = sharp.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    ScreenshotImage::new(img.width, img.height, out)
}

/// Slices a tall image (`height > max_dim`) into overlapping horizontal bands so OCR never
/// needs to blurrily downscale long screenshots. Returns `(y_offset, tile_image)`.
pub fn slice_tall_with_overlap(
    img: &ScreenshotImage,
    max_tile_h: u32,
    overlap: u32,
) -> Vec<(u32, ScreenshotImage)> {
    let max_tile_h = max_tile_h.max(256);
    if img.height <= max_tile_h {
        return vec![(0, img.clone())];
    }
    let overlap = overlap.min(max_tile_h / 4);
    let step = (max_tile_h - overlap).max(128);
    let mut tiles = Vec::new();
    let mut y = 0u32;
    while y < img.height {
        let th = max_tile_h.min(img.height - y);
        if let Some(tile) = img.crop(Rect::new(0.0, y as f32, img.width as f32, th as f32)) {
            tiles.push((y, tile));
        }
        if y + th >= img.height {
            break;
        }
        y = y.saturating_add(step);
    }
    tiles
}

/// Computes an optimal upscaling factor for small/medium text crops so characters reach
/// `Windows.Media.Ocr`'s ~24-48px recognition sweet spot without exceeding `max_dim`.
/// Prefers clean integer multiples (`2.0x` / `3.0x`) to avoid fractional-scale stroke distortion.
pub fn recommended_winrt_upscale(w: u32, h: u32, max_dim: u32, pad: u32) -> f32 {
    if w == 0 || h == 0 {
        return 1.0;
    }
    let avail = max_dim.saturating_sub(pad * 2).max(256) as f32;
    let max_safe = (avail / w.max(h) as f32).min(3.0);
    if max_safe < 1.5 {
        return 1.0;
    }
    let min_side = w.min(h);
    let target: f32 = if min_side < 56 && max_safe >= 3.0 {
        3.0
    } else if min_side < 220 || w.max(h) < 900 {
        2.0
    } else {
        1.0
    };
    target.min(max_safe)
}
