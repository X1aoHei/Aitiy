pub mod postprocess;
pub mod preprocess;

use std::path::{Path, PathBuf};

use aitiy_screenshot::ScreenshotImage;
use thiserror::Error;

pub const PPOCR_DET_FILENAME: &str = "ch_PP-OCRv4_det_mobile.onnx";
pub const PPOCR_REC_FILENAME: &str = "ch_PP-OCRv4_rec_mobile.onnx";

/// Ordered mirror URLs for PP-OCRv4 mobile detection model (ONNX IR v8, ~4.7 MB).
pub const PPOCR_DET_URLS: &[&str] = &[
    "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/master/onnx/PP-OCRv4/det/ch_PP-OCRv4_det_mobile.onnx",
    "https://huggingface.co/RapidAI/RapidOCR/resolve/main/onnx/PP-OCRv4/det/ch_PP-OCRv4_det_mobile.onnx",
];

/// Ordered mirror URLs for PP-OCRv4 mobile recognition model with embedded dictionary (ONNX IR v8, ~10.8 MB).
pub const PPOCR_REC_URLS: &[&str] = &[
    "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/master/onnx/PP-OCRv4/rec/ch_PP-OCRv4_rec_mobile.onnx",
    "https://huggingface.co/RapidAI/RapidOCR/resolve/main/onnx/PP-OCRv4/rec/ch_PP-OCRv4_rec_mobile.onnx",
];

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
    pub engine_name: String,
}

/// Pluggable local OCR engine trait.
/// Supports enhanced Windows built-in WinRT OCR (`Windows.Media.Ocr`) and local ONNX Runtime
/// PaddleOCR PP-OCRv5 models.
pub trait OcrEngine {
    fn name(&self) -> &'static str;
    fn recognize(&self, image: &ScreenshotImage) -> Result<OcrResult, OcrError>;
}

/// Local storage metadata for optional offline PaddleOCR PP-OCRv5 ONNX models.
/// Prefers `D:\Aitiy-Models\ocr` when `D:\` is present, falling back to `%APPDATA%\Aitiy-RS\models\ocr`.
#[derive(Debug, Clone)]
pub struct OcrModelStore {
    pub local_dir: PathBuf,
}

impl OcrModelStore {
    pub fn det_model_path(&self) -> PathBuf {
        self.local_dir.join(PPOCR_DET_FILENAME)
    }

    pub fn rec_model_path(&self) -> PathBuf {
        self.local_dir.join(PPOCR_REC_FILENAME)
    }

    pub fn custom_ort_dll_path(&self) -> PathBuf {
        self.local_dir.join("onnxruntime.dll")
    }

    /// Returns `true` when both PP-OCRv5 ONNX model files exist and are non-truncated (> 1 MB).
    pub fn is_ppocr_ready(&self) -> bool {
        let det_ok = std::fs::metadata(self.det_model_path())
            .map(|m| m.is_file() && m.len() > 1_000_000)
            .unwrap_or(false);
        let rec_ok = std::fs::metadata(self.rec_model_path())
            .map(|m| m.is_file() && m.len() > 1_000_000)
            .unwrap_or(false);
        det_ok && rec_ok
    }
}

impl Default for OcrModelStore {
    fn default() -> Self {
        let local_dir = if Path::new(r"D:\").exists() {
            PathBuf::from(r"D:\Aitiy-Models\ocr")
        } else {
            std::env::var_os("APPDATA")
                .map(|p| PathBuf::from(p).join("Aitiy-RS").join("models").join("ocr"))
                .unwrap_or_else(|| PathBuf::from("models").join("ocr"))
        };
        Self { local_dir }
    }
}
