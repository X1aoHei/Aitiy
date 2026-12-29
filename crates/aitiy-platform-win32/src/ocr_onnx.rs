use std::collections::VecDeque;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aitiy_config::OcrEngineMode;
use aitiy_ocr::postprocess::{join_line_words, merge_tiled_lines, WordBox};
use aitiy_ocr::preprocess::{
    estimate_border_color_and_luma, pad_border, resize_bicubic, slice_tall_with_overlap,
};
use aitiy_ocr::{
    OcrEngine, OcrError, OcrModelStore, OcrResult, PPOCR_DET_URLS, PPOCR_REC_URLS,
};
use aitiy_screenshot::ScreenshotImage;
use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;
use tracing::{info, warn};
use zui_core::Rect;

use crate::instance::trim_process_working_set;
use crate::ocr_winrt::Win32OcrEngine;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PPOCR_IDLE_EVICT_SECS: u64 = 30;

static ORT_ENV: Mutex<Option<Arc<Environment>>> = Mutex::new(None);
static PPOCR_CACHE: Mutex<Option<CachedPpOcr>> = Mutex::new(None);
static PPOCR_REAPER_RUNNING: AtomicBool = AtomicBool::new(false);

struct CachedPpOcr {
    model_dir: PathBuf,
    det: Session,
    rec: Session,
    charset: Vec<String>,
    last_used: Instant,
}

/// Locates a usable `onnxruntime.dll` (custom model dir -> executable dir -> Windows 11 System32).
pub fn find_onnxruntime_dll(store: &OcrModelStore) -> Option<PathBuf> {
    let custom = store.custom_ort_dll_path();
    if custom.is_file() {
        return Some(custom);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let beside = dir.join("onnxruntime.dll");
            if beside.is_file() {
                return Some(beside);
            }
        }
    }
    let sys32 = PathBuf::from(r"C:\Windows\System32\onnxruntime.dll");
    if sys32.is_file() {
        return Some(sys32);
    }
    None
}

fn ensure_ort_initialized(store: &OcrModelStore) -> Result<Arc<Environment>, OcrError> {
    let mut guard = ORT_ENV
        .lock()
        .map_err(|_| OcrError::Unavailable("ORT 环境锁异常".into()))?;
    if let Some(ref env) = *guard {
        return Ok(Arc::clone(env));
    }
    let Some(dll_path) = find_onnxruntime_dll(store) else {
        return Err(OcrError::Unavailable(
            "未找到 onnxruntime.dll（Windows 11 自带，Win10 可将其放入模型目录）".into(),
        ));
    };
    let env = ort::init_from(&dll_path)
        .map_err(|e| {
            OcrError::Unavailable(format!(
                "加载 onnxruntime.dll ({}) 失败: {e}",
                dll_path.display()
            ))
        })?
        .with_name("aitiy-ocr")
        .build()
        .map_err(|e| OcrError::Unavailable(format!("初始化 ONNX Runtime 环境失败: {e}")))?;
    info!(dll = %dll_path.display(), "Initialized ONNX Runtime dynamically (API 17)");
    let arc = Arc::new(env);
    *guard = Some(Arc::clone(&arc));
    Ok(arc)
}

fn load_rec_charset(rec: &Session, model_dir: &Path) -> Result<Vec<String>, OcrError> {
    let mut raw_dict: Option<String> = None;

    if let Ok(meta) = rec.metadata() {
        for key in ["character", "dictionary", "dict"] {
            if let Some(val) = meta.custom(key) {
                if !val.trim().is_empty() {
                    raw_dict = Some(val);
                    break;
                }
            }
        }
    }

    if raw_dict.is_none() {
        for fname in ["ppocr_v5_dict.txt", "ppocr_keys_v1.txt", "dict.txt"] {
            let p = model_dir.join(fname);
            if let Ok(txt) = std::fs::read_to_string(&p) {
                if !txt.trim().is_empty() {
                    raw_dict = Some(txt);
                    break;
                }
            }
        }
    }

    let Some(dict_text) = raw_dict else {
        return Err(OcrError::Failed(
            "PP-OCR 识别模型缺少内置字典，且模型目录中未找到 ppocr_keys_v1.txt".into(),
        ));
    };

    // Index 0 is reserved for CTC blank token; append space at the end per PaddleOCR/RapidOCR spec.
    let mut charset = Vec::with_capacity(20_000);
    charset.push(String::new());
    for line in dict_text.lines() {
        charset.push(line.trim_end_matches('\r').to_string());
    }
    if charset.last().map(String::as_str) != Some(" ") {
        charset.push(" ".into());
    }
    Ok(charset)
}

fn ensure_sessions_loaded<'a>(
    guard: &'a mut Option<CachedPpOcr>,
    store: &OcrModelStore,
) -> Result<&'a mut CachedPpOcr, OcrError> {
    let need_reload = match guard.as_ref() {
        Some(c) => c.model_dir != store.local_dir,
        None => true,
    };
    if need_reload {
        if !store.is_ppocr_ready() {
            return Err(OcrError::Unavailable(format!(
                "尚未下载 PP-OCRv4 模型至 {}",
                store.local_dir.display()
            )));
        }
        let env = ensure_ort_initialized(store)?;
        // Cap to 2 threads and disable ORT memory-pattern pre-allocation & thread spinning
        // to keep peak RAM low while maintaining ~60ms warm inference.
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 2))
            .unwrap_or(2);

        let build_low_ram = |path: PathBuf, tag: &str| -> Result<Session, OcrError> {
            Session::builder(&env)
                .map_err(|e| OcrError::Failed(format!("ORT {tag} builder failed: {e}")))?
                .with_intra_threads(threads)
                .map_err(|e| OcrError::Failed(format!("ORT {tag} threads failed: {e}")))?
                .with_memory_pattern(false)
                .map_err(|e| OcrError::Failed(format!("ORT {tag} mem pattern failed: {e}")))?
                .with_config_entry("session.intra_op.allow_spinning", "0")
                .map_err(|e| OcrError::Failed(format!("ORT {tag} spinning config failed: {e}")))?
                .commit_from_file(path)
                .map_err(|e| OcrError::Failed(format!("加载 {tag} 模型失败: {e}")))
        };

        let det = build_low_ram(store.det_model_path(), "det")?;
        let rec = build_low_ram(store.rec_model_path(), "rec")?;

        let charset = load_rec_charset(&rec, &store.local_dir)?;
        info!(
            chars = charset.len(),
            dir = %store.local_dir.display(),
            "Loaded PaddleOCR PP-OCRv4 ONNX sessions (low-RAM mode)"
        );
        *guard = Some(CachedPpOcr {
            model_dir: store.local_dir.clone(),
            det,
            rec,
            charset,
            last_used: Instant::now(),
        });
    }
    let cached = guard
        .as_mut()
        .ok_or_else(|| OcrError::Unavailable("PP-OCRv4 session missing".into()))?;
    cached.last_used = Instant::now();
    Ok(cached)
}

/// Clears cached ONNX sessions (e.g. after downloading fresh models or to reclaim RAM).
pub fn clear_ppocr_session_cache() {
    if let Ok(mut g) = PPOCR_CACHE.lock() {
        *g = None;
    }
}

/// Evicts cached PP-OCRv4 ONNX sessions if idle for at least `max_idle`, freeing ~80-120 MB RAM.
/// Returns `true` if a cached session was dropped.
pub fn evict_ppocr_if_idle(max_idle: Duration) -> bool {
    let evicted = if let Ok(mut g) = PPOCR_CACHE.lock() {
        if g.as_ref().is_some_and(|c| c.last_used.elapsed() >= max_idle) {
            *g = None;
            true
        } else {
            false
        }
    } else {
        false
    };
    if evicted {
        info!("Evicted idle PP-OCRv4 ONNX sessions to reclaim RAM");
        trim_process_working_set();
    }
    evicted
}

fn arm_ppocr_idle_reaper() {
    if PPOCR_REAPER_RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(|| {
        let idle_limit = Duration::from_secs(PPOCR_IDLE_EVICT_SECS);
        loop {
            std::thread::sleep(Duration::from_secs(10));
            let mut evicted = false;
            let should_exit = if let Ok(mut g) = PPOCR_CACHE.lock() {
                match g.as_ref() {
                    None => {
                        PPOCR_REAPER_RUNNING.store(false, Ordering::Release);
                        true
                    }
                    Some(c) if c.last_used.elapsed() >= idle_limit => {
                        *g = None;
                        evicted = true;
                        PPOCR_REAPER_RUNNING.store(false, Ordering::Release);
                        true
                    }
                    Some(_) => false,
                }
            } else {
                PPOCR_REAPER_RUNNING.store(false, Ordering::Release);
                true
            };
            if evicted {
                info!("Evicted idle PP-OCRv4 ONNX sessions to reclaim RAM");
                trim_process_working_set();
            }
            if should_exit {
                break;
            }
        }
    });
}

#[derive(Debug, Clone, Copy)]
struct DetBox {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

impl DetBox {
    fn width(self) -> u32 {
        self.x1.saturating_sub(self.x0)
    }
    fn height(self) -> u32 {
        self.y1.saturating_sub(self.y0)
    }
    fn center_y(self) -> f32 {
        (self.y0 + self.y1) as f32 * 0.5
    }
}

/// Extracts expanded text bounding boxes from a DBNet probability map `[h * w]` (`0.0..=1.0`).
fn extract_dbnet_boxes(
    prob: &[f32],
    map_w: usize,
    map_h: usize,
    src_w: u32,
    src_h: u32,
    thresh: f32,
    box_thresh: f32,
    unclip_ratio: f32,
) -> Vec<DetBox> {
    if map_w == 0 || map_h == 0 || prob.len() < map_w * map_h {
        return Vec::new();
    }
    let mut visited = vec![0u8; map_w * map_h];
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    let mut boxes = Vec::new();

    let sx = src_w as f32 / map_w as f32;
    let sy = src_h as f32 / map_h as f32;

    for y in 0..map_h {
        for x in 0..map_w {
            let idx = y * map_w + x;
            if visited[idx] != 0 || prob[idx] < thresh {
                continue;
            }
            visited[idx] = 1;
            queue.clear();
            queue.push_back((x, y));

            let mut min_x = x;
            let mut max_x = x;
            let mut min_y = y;
            let mut max_y = y;
            let mut count = 0u32;
            let mut score_sum = 0.0f64;

            while let Some((cx, cy)) = queue.pop_front() {
                let ci = cy * map_w + cx;
                count += 1;
                score_sum += prob[ci] as f64;
                if cx < min_x {
                    min_x = cx;
                }
                if cx > max_x {
                    max_x = cx;
                }
                if cy < min_y {
                    min_y = cy;
                }
                if cy > max_y {
                    max_y = cy;
                }

                // 4-connected neighbors
                if cx > 0 {
                    let ni = cy * map_w + (cx - 1);
                    if visited[ni] == 0 && prob[ni] >= thresh {
                        visited[ni] = 1;
                        queue.push_back((cx - 1, cy));
                    }
                }
                if cx + 1 < map_w {
                    let ni = cy * map_w + (cx + 1);
                    if visited[ni] == 0 && prob[ni] >= thresh {
                        visited[ni] = 1;
                        queue.push_back((cx + 1, cy));
                    }
                }
                if cy > 0 {
                    let ni = (cy - 1) * map_w + cx;
                    if visited[ni] == 0 && prob[ni] >= thresh {
                        visited[ni] = 1;
                        queue.push_back((cx, cy - 1));
                    }
                }
                if cy + 1 < map_h {
                    let ni = (cy + 1) * map_w + cx;
                    if visited[ni] == 0 && prob[ni] >= thresh {
                        visited[ni] = 1;
                        queue.push_back((cx, cy + 1));
                    }
                }
            }

            let bw = (max_x - min_x + 1) as f32;
            let bh = (max_y - min_y + 1) as f32;
            if count < 8 || bw < 3.0 || bh < 3.0 {
                continue;
            }
            let mean_score = (score_sum / count as f64) as f32;
            if mean_score < box_thresh {
                continue;
            }

            // DBNet unclip expansion: distance = area * unclip_ratio / perimeter
            let area = bw * bh;
            let perim = 2.0 * (bw + bh);
            let expand = (area * unclip_ratio / perim).clamp(1.5, bh.max(bw) * 0.65);

            // Slightly wider horizontal padding preserves leading/trailing punctuation and glyphs
            let exp_x = expand * 1.15;
            let exp_y = expand * 0.95;

            let x0 = ((min_x as f32 - exp_x).max(0.0) * sx).floor() as u32;
            let y0 = ((min_y as f32 - exp_y).max(0.0) * sy).floor() as u32;
            let x1 = (((max_x + 1) as f32 + exp_x).min(map_w as f32) * sx)
                .ceil()
                .min(src_w as f32) as u32;
            let y1 = (((max_y + 1) as f32 + exp_y).min(map_h as f32) * sy)
                .ceil()
                .min(src_h as f32) as u32;

            if x1 > x0 + 3 && y1 > y0 + 3 {
                boxes.push(DetBox { x0, y0, x1, y1 });
            }
        }
    }

    boxes
}

/// Groups boxes into visual lines (top-to-bottom, left-to-right within each row).
fn group_boxes_into_rows(mut boxes: Vec<DetBox>) -> Vec<Vec<DetBox>> {
    if boxes.is_empty() {
        return Vec::new();
    }
    boxes.sort_by(|a, b| a.center_y().total_cmp(&b.center_y()));

    let mut rows: Vec<Vec<DetBox>> = Vec::new();
    for b in boxes {
        let mut placed = false;
        for row in rows.iter_mut().rev().take(3) {
            let row_cy =
                row.iter().map(|r| r.center_y()).sum::<f32>() / row.len().max(1) as f32;
            let row_h = (row.iter().map(|r| r.height() as f32).sum::<f32>()
                / row.len().max(1) as f32)
                .max(8.0);
            let tol = (row_h.min(b.height() as f32) * 0.58).max(6.0);
            if (b.center_y() - row_cy).abs() <= tol {
                row.push(b);
                placed = true;
                break;
            }
        }
        if !placed {
            rows.push(vec![b]);
        }
    }

    rows.sort_by(|a, b| {
        let ay = a.iter().map(|r| r.center_y()).sum::<f32>() / a.len().max(1) as f32;
        let by = b.iter().map(|r| r.center_y()).sum::<f32>() / b.len().max(1) as f32;
        ay.total_cmp(&by)
    });
    for row in &mut rows {
        row.sort_by_key(|r| r.x0);
    }
    rows
}

fn ctc_greedy_decode(logits: &[f32], seq_len: usize, num_classes: usize, charset: &[String]) -> (String, f32) {
    if seq_len == 0 || num_classes == 0 || logits.len() < seq_len * num_classes {
        return (String::new(), 0.0);
    }
    let mut text = String::new();
    let mut prev_idx = 0usize;
    let mut conf_sum = 0.0f32;
    let mut conf_cnt = 0u32;

    for t in 0..seq_len {
        let row = &logits[t * num_classes..(t + 1) * num_classes];
        let mut best_i = 0usize;
        let mut best_v = f32::NEG_INFINITY;
        for (i, &v) in row.iter().enumerate() {
            if v > best_v {
                best_v = v;
                best_i = i;
            }
        }
        if best_i != 0 && best_i != prev_idx {
            if let Some(tok) = charset.get(best_i) {
                text.push_str(tok);
                conf_sum += best_v;
                conf_cnt += 1;
            }
        }
        prev_idx = best_i;
    }

    let avg_conf = if conf_cnt > 0 {
        conf_sum / conf_cnt as f32
    } else {
        0.0
    };
    (text, avg_conf)
}

fn run_det(det: &mut Session, img: &ScreenshotImage) -> Result<Vec<DetBox>, OcrError> {
    let max_side = 1536.0f32;
    let min_side_boost = 320.0f32;
    let orig_max = img.width.max(img.height) as f32;
    let mut scale = 1.0f32;
    if orig_max > max_side {
        scale = max_side / orig_max;
    } else if orig_max < min_side_boost {
        scale = (min_side_boost / orig_max).min(2.5);
    }

    let rw = (((img.width as f32 * scale) / 32.0).round().max(1.0) as u32) * 32;
    let rh = (((img.height as f32 * scale) / 32.0).round().max(1.0) as u32) * 32;
    let resized = resize_bicubic(img, rw, rh);

    let w = rw as usize;
    let h = rh as usize;
    let plane = w * h;
    let mut input = vec![0.0f32; 3 * plane];
    // ImageNet normalization (BGR channels matching RapidOCR / PaddleOCR ONNX convention)
    const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
    const STD: [f32; 3] = [0.229, 0.224, 0.225];
    for i in 0..plane {
        let p = i * 4;
        let b = resized.bgra[p] as f32 / 255.0;
        let g = resized.bgra[p + 1] as f32 / 255.0;
        let r = resized.bgra[p + 2] as f32 / 255.0;
        input[i] = (b - MEAN[0]) / STD[0];
        input[plane + i] = (g - MEAN[1]) / STD[1];
        input[2 * plane + i] = (r - MEAN[2]) / STD[2];
    }

    let tensor = Tensor::from_array(([1usize, 3, h, w], input))
        .map_err(|e| OcrError::Failed(format!("det tensor build failed: {e}")))?;

    let outputs = det
        .run(ort::inputs![tensor])
        .map_err(|e| OcrError::Failed(format!("det inference failed: {e}")))?;
    let (shape, data) = outputs[0]
        .try_extract_tensor::<f32>()
        .map_err(|e| OcrError::Failed(format!("det output extract failed: {e}")))?;

    let (out_h, out_w) = if shape.len() == 4 {
        (shape[2] as usize, shape[3] as usize)
    } else if shape.len() == 3 {
        (shape[1] as usize, shape[2] as usize)
    } else {
        (h, w)
    };

    Ok(extract_dbnet_boxes(
        data,
        out_w,
        out_h,
        img.width,
        img.height,
        0.30,
        0.50,
        1.55,
    ))
}

fn run_rec(
    rec: &mut Session,
    charset: &[String],
    crop: &ScreenshotImage,
) -> Result<(String, f32), OcrError> {
    if crop.width == 0 || crop.height == 0 {
        return Ok((String::new(), 0.0));
    }
    let target_h = 48u32;
    let ratio = crop.width as f32 / crop.height as f32;
    let target_w = ((target_h as f32 * ratio).round() as u32).clamp(16, 2048);
    let resized = resize_bicubic(crop, target_w, target_h);

    let w = target_w as usize;
    let h = target_h as usize;
    let plane = w * h;
    let mut input = vec![0.0f32; 3 * plane];
    for i in 0..plane {
        let p = i * 4;
        input[i] = (resized.bgra[p] as f32 / 255.0 - 0.5) / 0.5;
        input[plane + i] = (resized.bgra[p + 1] as f32 / 255.0 - 0.5) / 0.5;
        input[2 * plane + i] = (resized.bgra[p + 2] as f32 / 255.0 - 0.5) / 0.5;
    }

    let tensor = Tensor::from_array(([1usize, 3, h, w], input))
        .map_err(|e| OcrError::Failed(format!("rec tensor build failed: {e}")))?;

    let outputs = rec
        .run(ort::inputs![tensor])
        .map_err(|e| OcrError::Failed(format!("rec inference failed: {e}")))?;
    let (shape, data) = outputs[0]
        .try_extract_tensor::<f32>()
        .map_err(|e| OcrError::Failed(format!("rec output extract failed: {e}")))?;

    if shape.len() < 3 {
        return Err(OcrError::Failed(format!("unexpected rec shape: {:?}", shape)));
    }
    let seq_len = shape[1] as usize;
    let num_classes = shape[2] as usize;
    Ok(ctc_greedy_decode(data, seq_len, num_classes, charset))
}

/// High-accuracy local offline OCR engine powered by PaddleOCR PP-OCRv5 Mobile ONNX models
/// running on dynamically loaded ONNX Runtime (`onnxruntime.dll`).
pub struct PaddleOnnxOcrEngine {
    store: OcrModelStore,
}

impl PaddleOnnxOcrEngine {
    pub fn new(store: OcrModelStore) -> Self {
        Self { store }
    }

    fn recognize_tile(
        cached: &mut CachedPpOcr,
        tile: &ScreenshotImage,
    ) -> Result<Vec<String>, OcrError> {
        let (border_bgra, _) = estimate_border_color_and_luma(tile);
        let pad = 16u32;
        let padded = pad_border(tile, pad, border_bgra);

        let mut boxes = run_det(&mut cached.det, &padded)?;
        // Tight single-line fallback: if det found no boxes on a small crop, recognize directly!
        if boxes.is_empty() && tile.height <= 96 {
            boxes.push(DetBox {
                x0: pad.saturating_sub(4),
                y0: pad.saturating_sub(4),
                x1: (pad + tile.width + 4).min(padded.width),
                y1: (pad + tile.height + 4).min(padded.height),
            });
        }

        let rows = group_boxes_into_rows(boxes);
        let mut lines = Vec::with_capacity(rows.len());

        for row in rows {
            let mut row_words = Vec::with_capacity(row.len());
            for b in row {
                let Some(crop) = padded.crop(Rect::new(
                    b.x0 as f32,
                    b.y0 as f32,
                    b.width() as f32,
                    b.height() as f32,
                )) else {
                    continue;
                };
                let (txt, conf) = run_rec(&mut cached.rec, &cached.charset, &crop)?;
                let trimmed = txt.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if trimmed.chars().count() == 1 && conf < 0.45 {
                    continue;
                }
                row_words.push(WordBox {
                    text: trimmed.to_string(),
                    x: b.x0 as f32,
                    y: b.y0 as f32,
                    width: b.width() as f32,
                    height: b.height() as f32,
                });
            }
            let line = join_line_words(&row_words);
            if !line.is_empty() {
                lines.push(line);
            }
        }
        Ok(lines)
    }
}

impl OcrEngine for PaddleOnnxOcrEngine {
    fn name(&self) -> &'static str {
        "PP-OCRv4 (高精度离线)"
    }

    fn recognize(&self, image: &ScreenshotImage) -> Result<OcrResult, OcrError> {
        if image.width == 0 || image.height == 0 {
            return Err(OcrError::Failed("empty image".into()));
        }

        let mut guard = PPOCR_CACHE
            .lock()
            .map_err(|_| OcrError::Failed("PP-OCRv4 cache lock poisoned".into()))?;
        let cached = ensure_sessions_loaded(&mut guard, &self.store)?;

        // Slice very tall screenshots with overlap so DBNet never downscales text into blur
        let tiles = slice_tall_with_overlap(image, 1400, 120);
        let mut tile_results = Vec::with_capacity(tiles.len());
        let infer_res: Result<(), OcrError> = (|| {
            for (_, tile) in tiles {
                tile_results.push(Self::recognize_tile(cached, &tile)?);
            }
            Ok(())
        })();
        cached.last_used = Instant::now();
        drop(guard);
        // Always arm the idle reaper once sessions are loaded, even if inference errored.
        arm_ppocr_idle_reaper();
        infer_res?;

        let lines = merge_tiled_lines(&tile_results);
        let text = lines.join("\n");
        Ok(OcrResult {
            text,
            lines,
            engine_name: self.name().into(),
        })
    }
}

/// Unified OCR entry point respecting the user's configured `OcrEngineMode` with automatic
/// graceful fallback to enhanced `Win32OcrEngine` if PP-OCRv5 models or DLL are unavailable.
pub fn recognize_with_mode(
    image: &ScreenshotImage,
    mode: OcrEngineMode,
    store: &OcrModelStore,
) -> Result<OcrResult, OcrError> {
    match mode {
        OcrEngineMode::WinRt => Win32OcrEngine.recognize(image),
        OcrEngineMode::Auto | OcrEngineMode::PaddleOnnx => {
            if store.is_ppocr_ready() {
                match PaddleOnnxOcrEngine::new(store.clone()).recognize(image) {
                    Ok(res) if !res.text.trim().is_empty() => return Ok(res),
                    Ok(_) => {
                        warn!("PP-OCRv5 returned empty text, falling back to enhanced WinRT OCR");
                    }
                    Err(e) => {
                        warn!(error = %e, "PP-OCRv5 failed, falling back to enhanced WinRT OCR");
                    }
                }
            }
            Win32OcrEngine.recognize(image)
        }
    }
}

fn download_file_with_mirrors(urls: &[&str], dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建模型目录失败 ({}): {e}", parent.display()))?;
    }
    let tmp = dst.with_extension("onnx.tmp");
    let mut last_err = String::from("无可用下载地址");

    for url in urls {
        let _ = std::fs::remove_file(&tmp);
        let status = Command::new("curl.exe")
            .args([
                "-fsSL",
                "--connect-timeout",
                "15",
                "--max-time",
                "180",
                "--retry",
                "2",
                "-o",
            ])
            .arg(&tmp)
            .arg(url)
            .creation_flags(CREATE_NO_WINDOW)
            .status();

        match status {
            Ok(st) if st.success() => {
                let len = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
                if len > 1_000_000 {
                    let _ = std::fs::remove_file(dst);
                    std::fs::rename(&tmp, dst)
                        .map_err(|e| format!("写入模型文件失败 ({}): {e}", dst.display()))?;
                    return Ok(());
                }
                last_err = format!("下载文件过小 ({len} B): {url}");
            }
            Ok(st) => {
                last_err = format!("curl 退出码 {:?}: {url}", st.code());
            }
            Err(e) => {
                last_err = format!("启动 curl.exe 失败: {e}");
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(last_err)
}

/// Downloads PP-OCRv5 mobile detection (~4.8 MB) and recognition (~16.6 MB) ONNX models
/// into `store.local_dir` (default `D:\Aitiy-Models\ocr`) using ModelScope with HuggingFace fallback.
pub fn download_ppocr_models(store: &OcrModelStore) -> Result<(), String> {
    let det_path = store.det_model_path();
    let rec_path = store.rec_model_path();

    let det_ok = std::fs::metadata(&det_path)
        .map(|m| m.is_file() && m.len() > 1_000_000)
        .unwrap_or(false);
    if !det_ok {
        download_file_with_mirrors(PPOCR_DET_URLS, &det_path)?;
    }

    let rec_ok = std::fs::metadata(&rec_path)
        .map(|m| m.is_file() && m.len() > 1_000_000)
        .unwrap_or(false);
    if !rec_ok {
        download_file_with_mirrors(PPOCR_REC_URLS, &rec_path)?;
    }

    clear_ppocr_session_cache();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctc_greedy_decoder_collapses_repeats_and_blanks() {
        let charset = vec![
            "".into(),
            "中".into(),
            "文".into(),
            "A".into(),
            " ".into(),
        ];
        // Sequence: [blank, 中, 中, blank, 文, A, A]
        let seq = [0, 1, 1, 0, 2, 3, 3];
        let mut logits = vec![0.0f32; seq.len() * charset.len()];
        for (t, &cls) in seq.iter().enumerate() {
            logits[t * charset.len() + cls] = 0.95;
        }
        let (text, conf) = ctc_greedy_decode(&logits, seq.len(), charset.len(), &charset);
        assert_eq!(text, "中文A");
        assert!(conf > 0.9);
    }

    #[test]
    fn dbnet_extracts_and_groups_two_rows() {
        let map_w = 100usize;
        let map_h = 60usize;
        let mut prob = vec![0.0f32; map_w * map_h];
        // Row 1 box left & right
        for y in 8..16 {
            for x in 10..30 {
                prob[y * map_w + x] = 0.9;
            }
            for x in 50..75 {
                prob[y * map_w + x] = 0.85;
            }
        }
        // Row 2 box
        for y in 36..44 {
            for x in 15..60 {
                prob[y * map_w + x] = 0.92;
            }
        }
        let boxes = extract_dbnet_boxes(&prob, map_w, map_h, 200, 120, 0.30, 0.50, 1.5);
        assert_eq!(boxes.len(), 3);
        let rows = group_boxes_into_rows(boxes);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].len(), 2);
        assert!(rows[0][0].x0 < rows[0][1].x0);
        assert_eq!(rows[1].len(), 1);
    }

    #[test]
    #[ignore = "downloads ~21MB PP-OCRv5 models and runs live WinRT + ONNX Runtime inference"]
    fn live_ocr_engines_benchmark() {
        use crate::text_raster::draw_text_onto_bgra;
        use zui_core::Color;

        fn make_card(bg: [u8; 4], fg: Color, lines: &[&str]) -> ScreenshotImage {
            let w = 640u32;
            let h = 110u32;
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            for px in bgra.chunks_exact_mut(4) {
                px.copy_from_slice(&bg);
            }
            let mut img = ScreenshotImage::new(w, h, bgra);
            for (i, line) in lines.iter().enumerate() {
                draw_text_onto_bgra(
                    &mut img,
                    line,
                    20,
                    18 + (i as i32) * 38,
                    600,
                    32,
                    18,
                    false,
                    false,
                    fg,
                );
            }
            img
        }

        let light = make_card(
            [255, 255, 255, 255],
            Color::from_hex(0x141414),
            &[
                "Aitiy 截图文字识别测试 2026",
                "精准度优化：中英文混排与换行保持",
            ],
        );
        let dark = make_card(
            [30, 30, 30, 255],
            Color::from_hex(0xE6EBF0),
            &[
                "fn recognize(img: &Image) -> Result",
                "支持深色代码界面高精度识别 100%",
            ],
        );

        let t0 = std::time::Instant::now();
        let w_light = Win32OcrEngine.recognize(&light).expect("WinRT light");
        println!(
            "[WinRT Light {:?}]\n{}\n---",
            t0.elapsed(),
            w_light.text
        );
        let t1 = std::time::Instant::now();
        let w_dark = Win32OcrEngine.recognize(&dark).expect("WinRT dark");
        println!(
            "[WinRT Dark {:?}]\n{}\n---",
            t1.elapsed(),
            w_dark.text
        );

        let store = OcrModelStore::default();
        println!("Downloading / verifying PP-OCRv4 models in {}...", store.local_dir.display());
        download_ppocr_models(&store).expect("download PP-OCRv4 models");
        assert!(store.is_ppocr_ready(), "PP-OCRv4 models should be ready");

        let paddle = PaddleOnnxOcrEngine::new(store);
        let t2 = std::time::Instant::now();
        let p_light = paddle.recognize(&light).expect("PP-OCRv4 light");
        println!(
            "[PP-OCRv4 Light (cold) {:?}]\n{}\n---",
            t2.elapsed(),
            p_light.text
        );
        let t3 = std::time::Instant::now();
        let p_dark = paddle.recognize(&dark).expect("PP-OCRv4 dark");
        println!(
            "[PP-OCRv4 Dark (warm) {:?}]\n{}\n---",
            t3.elapsed(),
            p_dark.text
        );

        assert!(w_light.text.contains("截图") || w_light.text.contains("Aitiy"));
        assert!(p_light.text.contains("截图") && p_light.text.contains("2026"));
        assert!(p_dark.text.contains("深色") && p_dark.text.contains("recognize"));
    }
}
