use aitiy_ocr::postprocess::{join_line_words, merge_tiled_lines, score_ocr_quality, WordBox};
use aitiy_ocr::preprocess::{
    enhance_for_ocr, estimate_border_color_and_luma, is_dark_background, pad_border,
    recommended_winrt_upscale, resize_bicubic, slice_tall_with_overlap,
};
use aitiy_ocr::{OcrEngine, OcrError, OcrResult};
use aitiy_screenshot::ScreenshotImage;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine as WinRtOcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

struct ComMtaGuard(bool);

impl ComMtaGuard {
    fn init() -> Self {
        let ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        Self(ok)
    }
}

impl Drop for ComMtaGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Zero-dependency local offline OCR powered by Windows 10/11 `Windows.Media.Ocr` with a full
/// precision preprocessing & layout-reconstruction pipeline:
/// - Catmull-Rom bicubic upscaling for small/100%-DPI text
/// - Edge-matched border padding so edge-touching text is never dropped
/// - Unsharp sharpening & gentle contrast normalization
/// - Dark-theme auto-inversion with dual-pass quality selection
/// - Overlap tiling for tall screenshots (no blurry downscaling)
/// - Word-box geometry reconstruction preserving `\n` newlines while stripping WinRT CJK spaces
pub struct Win32OcrEngine;

impl Win32OcrEngine {
    fn create_engine() -> Result<WinRtOcrEngine, OcrError> {
        if let Ok(eng) = WinRtOcrEngine::TryCreateFromUserProfileLanguages() {
            return Ok(eng);
        }
        // Fallback: prefer Simplified Chinese, then English, then any installed language pack
        if let Ok(langs) = WinRtOcrEngine::AvailableRecognizerLanguages() {
            let count = langs.Size().unwrap_or(0);
            let mut preferred = None;
            let mut fallback_en = None;
            let mut first_any = None;
            for i in 0..count {
                if let Ok(lang) = langs.GetAt(i) {
                    let tag = lang
                        .LanguageTag()
                        .map(|s| s.to_string().to_ascii_lowercase())
                        .unwrap_or_default();
                    if first_any.is_none() {
                        first_any = Some(lang.clone());
                    }
                    if tag.starts_with("zh-hans") || tag == "zh-cn" || tag.starts_with("zh") {
                        preferred = Some(lang);
                        break;
                    } else if tag.starts_with("en") && fallback_en.is_none() {
                        fallback_en = Some(lang);
                    }
                }
            }
            for candidate in [preferred, fallback_en, first_any].into_iter().flatten() {
                if let Ok(eng) = WinRtOcrEngine::TryCreateFromLanguage(&candidate) {
                    return Ok(eng);
                }
            }
        }
        Err(OcrError::Unavailable(
            "WinRT OcrEngine unavailable (no Windows OCR language pack installed)".into(),
        ))
    }

    fn recognize_single_bitmap(
        engine: &WinRtOcrEngine,
        img: &ScreenshotImage,
    ) -> Result<Vec<String>, OcrError> {
        let ibuffer = CryptographicBuffer::CreateFromByteArray(&img.bgra)
            .map_err(|e| OcrError::Failed(format!("CreateFromByteArray failed: {e}")))?;

        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &ibuffer,
            BitmapPixelFormat::Bgra8,
            img.width as i32,
            img.height as i32,
        )
        .map_err(|e| OcrError::Failed(format!("SoftwareBitmap failed: {e}")))?;

        let result = engine
            .RecognizeAsync(&bitmap)
            .map_err(|e| OcrError::Failed(format!("RecognizeAsync start failed: {e}")))?
            .get()
            .map_err(|e| OcrError::Failed(format!("RecognizeAsync wait failed: {e}")))?;

        let mut lines_with_y: Vec<(f32, String)> = Vec::new();
        if let Ok(line_list) = result.Lines() {
            let line_count = line_list.Size().unwrap_or(0);
            for i in 0..line_count {
                let Ok(line) = line_list.GetAt(i) else {
                    continue;
                };
                let mut words = Vec::new();
                let mut min_y = f32::MAX;
                if let Ok(word_list) = line.Words() {
                    let word_count = word_list.Size().unwrap_or(0);
                    for j in 0..word_count {
                        if let Ok(w) = word_list.GetAt(j) {
                            let text = w.Text().map(|s| s.to_string()).unwrap_or_default();
                            if text.is_empty() {
                                continue;
                            }
                            let rect = w.BoundingRect().unwrap_or_default();
                            min_y = min_y.min(rect.Y);
                            words.push(WordBox {
                                text,
                                x: rect.X,
                                y: rect.Y,
                                width: rect.Width,
                                height: rect.Height,
                            });
                        }
                    }
                }
                let reconstructed = if !words.is_empty() {
                    join_line_words(&words)
                } else {
                    let raw = line.Text().map(|s| s.to_string()).unwrap_or_default();
                    aitiy_ocr::postprocess::clean_cjk_spacing(&raw)
                };
                if !reconstructed.is_empty() {
                    let sort_y = if min_y.is_finite() { min_y } else { i as f32 * 20.0 };
                    lines_with_y.push((sort_y, reconstructed));
                }
            }
        }

        lines_with_y.sort_by(|a, b| a.0.total_cmp(&b.0));
        let lines: Vec<String> = lines_with_y.into_iter().map(|(_, s)| s).collect();
        if lines.is_empty() {
            if let Ok(raw) = result.Text() {
                let cleaned = aitiy_ocr::postprocess::clean_cjk_spacing(&raw.to_string());
                if !cleaned.is_empty() {
                    return Ok(vec![cleaned]);
                }
            }
        }
        Ok(lines)
    }

    fn recognize_tile_enhanced(
        engine: &WinRtOcrEngine,
        tile: &ScreenshotImage,
        max_dim: u32,
    ) -> Result<Vec<String>, OcrError> {
        let pad = 28u32;
        let (border_bgra, _) = estimate_border_color_and_luma(tile);
        let dark = is_dark_background(tile);

        // Shrink only if wider than max_dim (tall images are already tiled upstream)
        let bounded = if tile.width > max_dim.saturating_sub(pad * 2)
            || tile.height > max_dim.saturating_sub(pad * 2)
        {
            let lim = max_dim.saturating_sub(pad * 2).max(256);
            let ratio = (lim as f32 / tile.width as f32).min(lim as f32 / tile.height as f32);
            let nw = ((tile.width as f32 * ratio).round() as u32).max(1);
            let nh = ((tile.height as f32 * ratio).round() as u32).max(1);
            resize_bicubic(tile, nw, nh)
        } else {
            let scale = recommended_winrt_upscale(tile.width, tile.height, max_dim, pad);
            if scale > 1.05 {
                let nw = ((tile.width as f32 * scale).round() as u32).min(max_dim - pad * 2);
                let nh = ((tile.height as f32 * scale).round() as u32).min(max_dim - pad * 2);
                resize_bicubic(tile, nw, nh)
            } else {
                tile.clone()
            }
        };

        let padded = pad_border(&bounded, pad, border_bgra);

        // Pass 1: primary enhanced image (Catmull-Rom bicubic already sharpens cleanly;
        // invert to dark-on-light when dark background is detected!)
        let pass1_img = enhance_for_ocr(&padded, dark, 0.0);
        let pass1_lines = Self::recognize_single_bitmap(engine, &pass1_img)?;
        let score1 = score_ocr_quality(&pass1_lines);

        // Pass 2: dual-pass best-pick for dark themes OR when pass 1 returned empty/weak output
        let should_try_pass2 = dark || pass1_lines.is_empty() || score1 < 8.0;
        if should_try_pass2 {
            let pass2_img = enhance_for_ocr(&padded, !dark, if dark { 0.0 } else { 0.25 });
            if let Ok(pass2_lines) = Self::recognize_single_bitmap(engine, &pass2_img) {
                let score2 = score_ocr_quality(&pass2_lines);
                if score2 > score1 + 1.0 {
                    return Ok(pass2_lines);
                }
            }
        }

        // Pass 3: if still empty on a very small/tight crop, try a clean unsharpened padded pass
        if pass1_lines.is_empty() {
            if let Ok(raw_lines) = Self::recognize_single_bitmap(engine, &padded) {
                if !raw_lines.is_empty() {
                    return Ok(raw_lines);
                }
            }
        }

        Ok(pass1_lines)
    }
}

impl OcrEngine for Win32OcrEngine {
    fn name(&self) -> &'static str {
        "原生增强 (Windows OCR)"
    }

    fn recognize(&self, image: &ScreenshotImage) -> Result<OcrResult, OcrError> {
        if image.width == 0 || image.height == 0 {
            return Err(OcrError::Failed("empty image".into()));
        }

        // Ensure COM MTA is initialized on worker threads and uninitialized AFTER WinRT objects drop
        let _com_guard = ComMtaGuard::init();

        let max_dim = WinRtOcrEngine::MaxImageDimension().unwrap_or(2600).max(512);
        let engine = Self::create_engine()?;

        // For tall screenshots (e.g. long captures), slice with overlap instead of downscaling blurry!
        let max_tile_h = max_dim.saturating_sub(80).min(1800);
        let tiles = slice_tall_with_overlap(image, max_tile_h, 140);

        let mut tile_results = Vec::with_capacity(tiles.len());
        for (_, tile) in tiles {
            let lines = Self::recognize_tile_enhanced(&engine, &tile, max_dim)?;
            tile_results.push(lines);
        }

        let lines = merge_tiled_lines(&tile_results);
        let text = lines.join("\n");

        Ok(OcrResult {
            text,
            lines,
            engine_name: self.name().into(),
        })
    }
}
