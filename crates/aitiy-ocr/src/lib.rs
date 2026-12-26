use std::path::PathBuf;

use aitiy_screenshot::ScreenshotImage;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum OcrError {
    #[error("OCR backend unavailable: {0}")]
    Unavailable(String),
    #[error("OCR recognition failed: {0}")]
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct OcrResult {
    pub text: String,
    pub lines: Vec<String>,
}

/// Pluggable local OCR engine trait.
/// Supports Windows built-in WinRT OCR (`Windows.Media.Ocr`) and future ONNX Runtime (PP-OCR) models.
pub trait OcrEngine {
    fn name(&self) -> &'static str;
    fn recognize(&self, image: &ScreenshotImage) -> Result<OcrResult, OcrError>;
}

/// Model storage metadata matching original Aitiy's `https://aitiy.com/models/ocr/` layout.
pub struct OcrModelStore {
    pub local_dir: PathBuf,
    pub remote_base_url: String,
}

impl Default for OcrModelStore {
    fn default() -> Self {
        let local_dir = std::env::var_os("APPDATA")
            .map(|p| PathBuf::from(p).join("Aitiy-RS").join("models").join("ocr"))
            .unwrap_or_else(|| PathBuf::from("models").join("ocr"));
        Self {
            local_dir,
            remote_base_url: "https://aitiy.com/models/ocr/".to_string(),
        }
    }
}
