pub mod clipboard_history;
pub mod history;
pub mod rack_store;
pub mod stitch;

pub use clipboard_history::{ClipboardEntry, ClipboardEntryKind, ClipboardHistoryStore};
pub use history::{HistoryEntry, HistoryKind, HistoryStore};
pub use rack_store::{RackCardKind, RackItem, RackStore};
pub use stitch::{quick_frame_hash, LongStitcher, ScrollDirection, StitchOutcome};

use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::Path;

use thiserror::Error;
use zui_core::Rect;

#[derive(Debug, Error)]
pub enum ScreenshotError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("PNG encode error: {0}")]
    Png(#[from] png::EncodingError),
    #[error("PNG decode error: {0}")]
    PngDecode(#[from] png::DecodingError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Top-down BGRA32 screenshot buffer.
#[derive(Debug, Clone)]
pub struct ScreenshotImage {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl ScreenshotImage {
    pub fn new(width: u32, height: u32, bgra: Vec<u8>) -> Self {
        Self {
            width,
            height,
            bgra,
        }
    }

    /// Crop a physical-pixel rectangle clamped to the image bounds.
    pub fn crop(&self, rect: Rect) -> Option<Self> {
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|n| n.checked_mul(4))?;
        if self.bgra.len() < expected {
            return None;
        }
        let x0 = (rect.x.round() as i32).clamp(0, self.width as i32) as u32;
        let y0 = (rect.y.round() as i32).clamp(0, self.height as i32) as u32;
        let x1 = (rect.right().round() as i32).clamp(0, self.width as i32) as u32;
        let y1 = (rect.bottom().round() as i32).clamp(0, self.height as i32) as u32;

        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let cw = x1 - x0;
        let ch = y1 - y0;
        let mut out = vec![0u8; (cw as usize) * (ch as usize) * 4];
        let src_stride = (self.width as usize) * 4;
        let dst_stride = (cw as usize) * 4;

        for row in 0..(ch as usize) {
            let sy = (y0 as usize) + row;
            let src_start = sy * src_stride + (x0 as usize) * 4;
            let dst_start = row * dst_stride;
            out[dst_start..dst_start + dst_stride]
                .copy_from_slice(&self.bgra[src_start..src_start + dst_stride]);
        }

        Some(Self {
            width: cw,
            height: ch,
            bgra: out,
        })
    }

    /// Generates a compact aspect-preserving BGRA thumbnail capped within `max_w x max_h`.
    pub fn make_thumbnail(&self, max_w: u32, max_h: u32) -> Self {
        let Some(expected) = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|n| n.checked_mul(4))
        else {
            return Self::new(0, 0, Vec::new());
        };
        if self.width == 0 || self.height == 0 || max_w == 0 || max_h == 0 || self.bgra.len() < expected {
            return Self::new(0, 0, Vec::new());
        }
        let scale = (max_w as f32 / self.width as f32)
            .min(max_h as f32 / self.height as f32)
            .min(1.0);
        let tw = (self.width as f32 * scale).round().max(1.0) as u32;
        let th = (self.height as f32 * scale).round().max(1.0) as u32;
        let mut out = vec![0u8; (tw as usize) * (th as usize) * 4];
        let sw = self.width as usize;

        for y in 0..(th as usize) {
            let sy = ((y as f32 / scale).floor() as usize).min((self.height - 1) as usize);
            for x in 0..(tw as usize) {
                let sx = ((x as f32 / scale).floor() as usize).min((self.width - 1) as usize);
                let si = (sy * sw + sx) * 4;
                let di = (y * (tw as usize) + x) * 4;
                out[di..di + 4].copy_from_slice(&self.bgra[si..si + 4]);
            }
        }
        Self::new(tw, th, out)
    }

    /// Save the BGRA32 image as a standard RGBA PNG file using row-by-row streaming
    /// (zero full-image duplicate memory allocation).
    pub fn save_png(&self, path: &Path) -> Result<(), ScreenshotError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let file = File::create(path)?;
        let w = BufWriter::new(file);
        let mut encoder = png::Encoder::new(w, self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        let mut stream = writer.stream_writer()?;

        let row_bytes = (self.width as usize) * 4;
        let mut rgba_row = vec![0u8; row_bytes];
        for row in self.bgra.chunks_exact(row_bytes).take(self.height as usize) {
            for (src, dst) in row.chunks_exact(4).zip(rgba_row.chunks_exact_mut(4)) {
                dst[0] = src[2]; // R
                dst[1] = src[1]; // G
                dst[2] = src[0]; // B
                dst[3] = src[3]; // A
            }
            stream.write_all(&rgba_row)?;
        }
        stream.finish()?;
        Ok(())
    }

    /// Loads a PNG file from disk into a top-down BGRA32 `ScreenshotImage`.
    pub fn load_png(path: &Path) -> Result<Self, ScreenshotError> {
        let file = File::open(path)?;
        let mut decoder = png::Decoder::new(BufReader::new(file));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info()?;
        let mut raw = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut raw)?;
        let w = info.width;
        let h = info.height;
        let expected_rgba = (w as usize) * (h as usize) * 4;
        if info.color_type == png::ColorType::Rgba && info.buffer_size() >= expected_rgba {
            // Fast in-place RGBA -> BGRA conversion: halves peak RAM (saves 16-48 MB per decode).
            raw.truncate(expected_rgba);
            for px in raw.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            return Ok(Self::new(w, h, raw));
        }

        let bytes = &raw[..info.buffer_size()];
        let mut bgra = vec![0u8; expected_rgba];

        match info.color_type {
            png::ColorType::Rgba => {
                for (src, dst) in bytes.chunks_exact(4).zip(bgra.chunks_exact_mut(4)) {
                    dst[0] = src[2];
                    dst[1] = src[1];
                    dst[2] = src[0];
                    dst[3] = src[3];
                }
            }
            png::ColorType::Rgb => {
                for (src, dst) in bytes.chunks_exact(3).zip(bgra.chunks_exact_mut(4)) {
                    dst[0] = src[2];
                    dst[1] = src[1];
                    dst[2] = src[0];
                    dst[3] = 255;
                }
            }
            png::ColorType::GrayscaleAlpha => {
                for (src, dst) in bytes.chunks_exact(2).zip(bgra.chunks_exact_mut(4)) {
                    dst[0] = src[0];
                    dst[1] = src[0];
                    dst[2] = src[0];
                    dst[3] = src[1];
                }
            }
            png::ColorType::Grayscale => {
                for (&g, dst) in bytes.iter().zip(bgra.chunks_exact_mut(4)) {
                    dst[0] = g;
                    dst[1] = g;
                    dst[2] = g;
                    dst[3] = 255;
                }
            }
            _ => {}
        }

        Ok(Self::new(w, h, bgra))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_extracts_exact_subregion() {
        let mut bgra = vec![0u8; 4 * 4 * 4];
        let idx = (1 * 4 + 2) * 4;
        bgra[idx..idx + 4].copy_from_slice(&[10, 20, 30, 255]);

        let img = ScreenshotImage::new(4, 4, bgra);
        let cropped = img.crop(Rect::new(2.0, 1.0, 2.0, 2.0)).unwrap();
        assert_eq!(cropped.width, 2);
        assert_eq!(cropped.height, 2);
        assert_eq!(&cropped.bgra[0..4], &[10, 20, 30, 255]);
    }

    #[test]
    fn png_save_and_load_roundtrip() {
        let mut bgra = vec![0u8; 4 * 3 * 4];
        bgra[0..4].copy_from_slice(&[12, 34, 56, 255]);
        bgra[4..8].copy_from_slice(&[200, 150, 100, 255]);
        let img = ScreenshotImage::new(4, 3, bgra);

        let path = std::env::temp_dir().join("aitiy_rs_test_roundtrip.png");
        img.save_png(&path).unwrap();
        let loaded = ScreenshotImage::load_png(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        assert_eq!(loaded.width, 4);
        assert_eq!(loaded.height, 3);
        assert_eq!(&loaded.bgra[0..8], &img.bgra[0..8]);
    }
}
