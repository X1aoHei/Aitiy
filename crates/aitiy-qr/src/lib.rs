use aitiy_screenshot::ScreenshotImage;
use qrcode::{Color as QrColor, QrCode};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum QrError {
    #[error("QR encode failed: {0}")]
    Encode(String),
    #[error("no QR code detected in image")]
    NotFound,
}

/// Decodes all QR codes found inside a BGRA32 image buffer.
pub fn decode_qr_from_bgra(img: &ScreenshotImage) -> Result<Vec<String>, QrError> {
    if img.width == 0 || img.height == 0 {
        return Err(QrError::NotFound);
    }
    let w = img.width as usize;
    let h = img.height as usize;
    let Some(expected) = w.checked_mul(h).and_then(|n| n.checked_mul(4)) else {
        return Err(QrError::NotFound);
    };
    if img.bgra.len() < expected {
        return Err(QrError::NotFound);
    }

    let mut luma = Vec::with_capacity(w * h);
    for px in img.bgra[..expected].chunks_exact(4) {
        let b = px[0] as u32;
        let g = px[1] as u32;
        let r = px[2] as u32;
        let y = ((r * 77 + g * 150 + b * 29) >> 8) as u8;
        luma.push(y);
    }

    let mut prepared = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| luma[y * w + x]);
    let grids = prepared.detect_grids();
    let mut results = Vec::new();
    for grid in grids {
        if let Ok((_meta, content)) = grid.decode() {
            if !content.is_empty() {
                results.push(content);
            }
        }
    }

    if results.is_empty() {
        Err(QrError::NotFound)
    } else {
        Ok(results)
    }
}

/// Generates a crisp high-contrast BGRA32 QR code image with quiet zone margin.
pub fn generate_qr_bgra(text: &str, module_px: u32) -> Result<ScreenshotImage, QrError> {
    let code = QrCode::new(text.as_bytes()).map_err(|e| QrError::Encode(e.to_string()))?;
    let modules = code.width() as u32;
    let quiet = 3u32;
    let scale = module_px.max(2);
    let total_modules = modules + quiet * 2;
    let size = total_modules * scale;

    let mut bgra = vec![255u8; (size as usize) * (size as usize) * 4];
    for my in 0..modules {
        for mx in 0..modules {
            if code[(mx as usize, my as usize)] == QrColor::Dark {
                let px0 = (mx + quiet) * scale;
                let py0 = (my + quiet) * scale;
                for dy in 0..scale {
                    let y = (py0 + dy) as usize;
                    for dx in 0..scale {
                        let x = (px0 + dx) as usize;
                        let idx = (y * (size as usize) + x) * 4;
                        bgra[idx] = 15;     // B
                        bgra[idx + 1] = 23; // G
                        bgra[idx + 2] = 42; // R
                        bgra[idx + 3] = 255;
                    }
                }
            }
        }
    }
    Ok(ScreenshotImage::new(size, size, bgra))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_generate_and_decode_roundtrip() {
        let img = generate_qr_bgra("https://aitiy.com", 6).unwrap();
        let decoded = decode_qr_from_bgra(&img).unwrap();
        assert_eq!(decoded, vec!["https://aitiy.com"]);
    }
}
