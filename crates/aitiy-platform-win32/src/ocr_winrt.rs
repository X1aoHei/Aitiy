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

/// Zero-dependency local offline OCR using Windows 10/11 built-in `Windows.Media.Ocr`.
pub struct Win32OcrEngine;

impl OcrEngine for Win32OcrEngine {
    fn name(&self) -> &'static str {
        "Windows.Media.Ocr (Native)"
    }

    fn recognize(&self, image: &ScreenshotImage) -> Result<OcrResult, OcrError> {
        if image.width == 0 || image.height == 0 {
            return Err(OcrError::Failed("empty image".into()));
        }

        // Ensure COM MTA is initialized on worker threads and uninitialized AFTER WinRT objects drop
        let _com_guard = ComMtaGuard::init();

        let max_dim = WinRtOcrEngine::MaxImageDimension().unwrap_or(2600).max(256);
        let scaled;
        let target: &ScreenshotImage = if image.width > max_dim || image.height > max_dim {
            scaled = image.make_thumbnail(max_dim, max_dim);
            &scaled
        } else {
            image
        };

        let engine = WinRtOcrEngine::TryCreateFromUserProfileLanguages()
            .map_err(|e| OcrError::Unavailable(format!("WinRT OcrEngine unavailable: {e}")))?;

        let ibuffer = CryptographicBuffer::CreateFromByteArray(&target.bgra)
            .map_err(|e| OcrError::Failed(format!("CreateFromByteArray failed: {e}")))?;

        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &ibuffer,
            BitmapPixelFormat::Bgra8,
            target.width as i32,
            target.height as i32,
        )
        .map_err(|e| OcrError::Failed(format!("SoftwareBitmap failed: {e}")))?;

        let result = engine
            .RecognizeAsync(&bitmap)
            .map_err(|e| OcrError::Failed(format!("RecognizeAsync start failed: {e}")))?
            .get()
            .map_err(|e| OcrError::Failed(format!("RecognizeAsync wait failed: {e}")))?;

        let text = result
            .Text()
            .map_err(|e| OcrError::Failed(format!("Result.Text failed: {e}")))?
            .to_string();

        let mut lines = Vec::new();
        if let Ok(line_list) = result.Lines() {
            if let Ok(count) = line_list.Size() {
                for i in 0..count {
                    if let Ok(line) = line_list.GetAt(i) {
                        if let Ok(lt) = line.Text() {
                            lines.push(lt.to_string());
                        }
                    }
                }
            }
        }

        Ok(OcrResult { text, lines })
    }
}
