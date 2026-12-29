use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{quick_frame_hash, ScreenshotImage};

const MAX_RACK_ITEMS: usize = 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RackCardKind {
    Image,
    Note,
    Text,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RackItem {
    pub id: u64,
    pub kind: RackCardKind,
    /// User-editable purpose caption ("给这张截图写一句用途")
    #[serde(default)]
    pub caption: String,
    /// Full body text for `Note` / `Text` cards
    #[serde(default)]
    pub text: String,
    /// Pastel sticky-note color index (0..4) for `Note` cards
    #[serde(default)]
    pub note_color: u8,
    /// Optional detected `#RRGGBB` color swatch for `Text` cards
    #[serde(default)]
    pub hex_color: Option<u32>,
    pub created_unix_ms: u64,
    pub width: u32,
    pub height: u32,
    #[serde(default = "default_aspect")]
    pub aspect: f32,
    #[serde(default)]
    pub content_hash: u64,
    #[serde(default)]
    pub full_file: Option<String>,
    #[serde(default)]
    pub thumb_file: Option<String>,
}

fn default_aspect() -> f32 {
    1.4
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RackIndex {
    next_id: u64,
    items: Vec<RackItem>,
}

/// Persistent storage for SnowAir-style Clothesline Rack items (`rack_items.json` + PNG thumbnails).
pub struct RackStore {
    base_dir: PathBuf,
    next_id: u64,
    items: Vec<RackItem>,
    thumbs: HashMap<u64, Option<ScreenshotImage>>,
}

impl RackStore {
    pub fn default_dir() -> PathBuf {
        std::env::var_os("APPDATA")
            .map(|p| PathBuf::from(p).join("Aitiy-RS").join("rack"))
            .unwrap_or_else(|| PathBuf::from("rack"))
    }

    pub fn load_or_new(base_dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(base_dir.join("thumbs"));
        let _ = fs::create_dir_all(base_dir.join("full"));
        let idx_path = base_dir.join("rack_items.json");
        let parsed: RackIndex = fs::read_to_string(&idx_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        let orig_len = parsed.items.len();
        let thumbs = HashMap::new();
        let mut valid_items = Vec::with_capacity(parsed.items.len());
        for item in parsed.items {
            if item.kind == RackCardKind::Image {
                let thumb_ok = item
                    .thumb_file
                    .as_ref()
                    .is_some_and(|tf| base_dir.join("thumbs").join(tf).is_file());
                if thumb_ok {
                    // Lazy-load thumbnails on demand instead of eagerly decoding up to 48 PNGs (~14.7 MB) at startup.
                    valid_items.push(item);
                } else {
                    if let Some(ref f) = item.full_file {
                        let _ = fs::remove_file(base_dir.join("full").join(f));
                    }
                    if let Some(ref t) = item.thumb_file {
                        let _ = fs::remove_file(base_dir.join("thumbs").join(t));
                    }
                }
            } else {
                valid_items.push(item);
            }
        }

        // Sweep genuinely orphaned rack_*.png files (>60s old) in full/ and thumbs/
        let ref_full: HashSet<&str> = valid_items
            .iter()
            .filter_map(|i| i.full_file.as_deref())
            .collect();
        let ref_thumbs: HashSet<&str> = valid_items
            .iter()
            .filter_map(|i| i.thumb_file.as_deref())
            .collect();
        let now_sys = SystemTime::now();
        for (sub, refs) in [("full", &ref_full), ("thumbs", &ref_thumbs)] {
            if let Ok(rd) = fs::read_dir(base_dir.join(sub)) {
                for entry in rd.flatten() {
                    let name = entry.file_name();
                    let s = name.to_string_lossy();
                    if s.starts_with("rack_") && s.ends_with(".png") && !refs.contains(s.as_ref()) {
                        let is_stale = entry
                            .metadata()
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .and_then(|t| now_sys.duration_since(t).ok())
                            .is_some_and(|age| age.as_secs() >= 60);
                        if is_stale {
                            let _ = fs::remove_file(entry.path());
                        }
                    }
                }
            }
        }

        let max_id = valid_items.iter().map(|i| i.id).max().unwrap_or(0);
        let store = Self {
            base_dir,
            next_id: parsed.next_id.max(max_id + 1).max(1),
            items: valid_items,
            thumbs,
        };
        if store.items.len() != orig_len {
            store.save_index();
        }
        store
    }

    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    pub fn items(&self) -> &[RackItem] {
        &self.items
    }

    pub fn thumb(&self, id: u64) -> Option<&ScreenshotImage> {
        self.thumbs.get(&id).and_then(|o| o.as_ref())
    }

    /// Lazily decodes and caches the thumbnail PNG for `id` on first visible paint.
    pub fn ensure_thumb(&mut self, id: u64) -> Option<&ScreenshotImage> {
        if !self.thumbs.contains_key(&id) {
            let loaded = self
                .items
                .iter()
                .find(|i| i.id == id)
                .and_then(|i| i.thumb_file.as_ref())
                .and_then(|tf| ScreenshotImage::load_png(&self.base_dir.join("thumbs").join(tf)).ok());
            self.thumbs.insert(id, loaded);
        }
        self.thumbs.get(&id).and_then(|o| o.as_ref())
    }

    /// Releases all decoded BGRA thumbnails from RAM while keeping on-disk files intact.
    pub fn clear_thumbnails(&mut self) {
        self.thumbs.clear();
    }

    pub fn full_path(&self, item: &RackItem) -> Option<PathBuf> {
        item.full_file
            .as_ref()
            .map(|f| self.base_dir.join("full").join(f))
    }

    pub fn load_full_image(&self, id: u64) -> Option<ScreenshotImage> {
        let item = self.items.iter().find(|i| i.id == id)?;
        if let Some(path) = self.full_path(item) {
            if let Ok(img) = ScreenshotImage::load_png(&path) {
                return Some(img);
            }
        }
        if let Some(cached) = self.thumbs.get(&id).and_then(|o| o.clone()) {
            return Some(cached);
        }
        item.thumb_file
            .as_ref()
            .and_then(|tf| ScreenshotImage::load_png(&self.base_dir.join("thumbs").join(tf)).ok())
    }

    /// Writes full PNG + crisp thumbnail on any thread and returns `(RackItem, thumb)`.
    pub fn write_image_files(
        base_dir: &Path,
        id: u64,
        img: &ScreenshotImage,
        caption: String,
    ) -> Result<(RackItem, ScreenshotImage), crate::ScreenshotError> {
        let _ = fs::create_dir_all(base_dir.join("thumbs"));
        let _ = fs::create_dir_all(base_dir.join("full"));
        let full_name = format!("rack_{id}.png");
        let thumb_name = format!("rack_{id}_thumb.png");
        let full_path = base_dir.join("full").join(&full_name);
        img.save_png(&full_path)?;
        let thumb = make_rack_thumb(img, 320, 240);
        if let Err(e) = thumb.save_png(&base_dir.join("thumbs").join(&thumb_name)) {
            let _ = fs::remove_file(&full_path);
            return Err(e);
        }
        let aspect = if img.height > 0 {
            (img.width as f32 / img.height as f32).clamp(0.45, 2.8)
        } else {
            1.4
        };
        let item = RackItem {
            id,
            kind: RackCardKind::Image,
            caption,
            text: String::new(),
            note_color: 0,
            hex_color: None,
            created_unix_ms: now_unix_ms(),
            width: img.width,
            height: img.height,
            aspect,
            content_hash: quick_frame_hash(&img.bgra),
            full_file: Some(full_name),
            thumb_file: Some(thumb_name),
        };
        Ok((item, thumb))
    }

    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Inserts an already-written image card (deduplicating against the latest card's hash).
    /// Returns the index where the item sits on the clothesline.
    pub fn insert_image_item(&mut self, item: RackItem, thumb: ScreenshotImage) -> usize {
        if let Some(pos) = self.items.iter().position(|e| {
            e.kind == RackCardKind::Image
                && e.width == item.width
                && e.height == item.height
                && e.content_hash == item.content_hash
                && item.content_hash != 0
        }) {
            // Clean up duplicate files we just wrote and move existing card to end (newest)
            self.delete_files_for(&item);
            let existing = self.items.remove(pos);
            self.items.push(existing);
            self.save_index();
            return self.items.len() - 1;
        }
        let id = item.id;
        self.next_id = self.next_id.max(id + 1);
        self.thumbs.insert(id, Some(thumb));
        self.items.push(item);
        self.enforce_limit();
        self.save_index();
        self.items.len() - 1
    }

    /// Synchronously hangs an image onto the clothesline (used in tests & small images).
    pub fn add_image(&mut self, img: &ScreenshotImage, caption: impl Into<String>) -> Option<usize> {
        let id = self.alloc_id();
        let (item, thumb) = Self::write_image_files(&self.base_dir, id, img, caption.into()).ok()?;
        Some(self.insert_image_item(item, thumb))
    }

    /// Hangs a new pastel Sticky Note card ("便签上绳") onto the clothesline.
    pub fn add_note(&mut self, text: impl Into<String>, note_color: u8) -> Option<usize> {
        let trimmed = text.into();
        if trimmed.trim().is_empty() {
            return None;
        }
        let id = self.alloc_id();
        self.items.push(RackItem {
            id,
            kind: RackCardKind::Note,
            caption: String::new(),
            text: trimmed,
            note_color: note_color % 4,
            hex_color: None,
            created_unix_ms: now_unix_ms(),
            width: 0,
            height: 0,
            aspect: 1.55,
            content_hash: 0,
            full_file: None,
            thumb_file: None,
        });
        self.enforce_limit();
        self.save_index();
        Some(self.items.len() - 1)
    }

    /// Hangs a text / link / color card onto the clothesline (deduplicating identical text).
    pub fn add_text(&mut self, text: impl Into<String>) -> Option<usize> {
        let body = text.into();
        if body.trim().is_empty() {
            return None;
        }
        if let Some(pos) = self
            .items
            .iter()
            .position(|e| e.kind == RackCardKind::Text && e.text == body)
        {
            let existing = self.items.remove(pos);
            self.items.push(existing);
            self.save_index();
            return Some(self.items.len() - 1);
        }
        let hex_color = parse_hex_color(body.trim());
        let id = self.alloc_id();
        self.items.push(RackItem {
            id,
            kind: RackCardKind::Text,
            caption: String::new(),
            text: body,
            note_color: 0,
            hex_color,
            created_unix_ms: now_unix_ms(),
            width: 0,
            height: 0,
            aspect: 1.44,
            content_hash: 0,
            full_file: None,
            thumb_file: None,
        });
        self.enforce_limit();
        self.save_index();
        Some(self.items.len() - 1)
    }

    pub fn set_caption(&mut self, id: u64, caption: String) -> bool {
        if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
            match item.kind {
                RackCardKind::Note => {
                    if caption.trim().is_empty() {
                        return false;
                    }
                    item.text = caption;
                }
                RackCardKind::Text => {
                    if caption.trim().is_empty() {
                        return false;
                    }
                    item.hex_color = parse_hex_color(caption.trim());
                    item.text = caption;
                }
                RackCardKind::Image => {
                    item.caption = caption;
                }
            }
            self.save_index();
            return true;
        }
        false
    }

    pub fn reorder(&mut self, from_idx: usize, to_idx: usize) -> bool {
        if from_idx >= self.items.len() || to_idx >= self.items.len() || from_idx == to_idx {
            return false;
        }
        let item = self.items.remove(from_idx);
        self.items.insert(to_idx, item);
        self.save_index();
        true
    }

    pub fn remove_at(&mut self, idx: usize) -> bool {
        if idx >= self.items.len() {
            return false;
        }
        let item = self.items.remove(idx);
        self.thumbs.remove(&item.id);
        self.delete_files_for(&item);
        self.save_index();
        true
    }

    pub fn remove_left_of(&mut self, idx: usize) -> usize {
        if idx == 0 || idx >= self.items.len() {
            return 0;
        }
        let removed: Vec<RackItem> = self.items.drain(0..idx).collect();
        let count = removed.len();
        for it in removed {
            self.thumbs.remove(&it.id);
            self.delete_files_for(&it);
        }
        self.save_index();
        count
    }

    pub fn remove_right_of(&mut self, idx: usize) -> usize {
        if idx + 1 >= self.items.len() {
            return 0;
        }
        let removed: Vec<RackItem> = self.items.drain((idx + 1)..).collect();
        let count = removed.len();
        for it in removed {
            self.thumbs.remove(&it.id);
            self.delete_files_for(&it);
        }
        self.save_index();
        count
    }

    pub fn keep_only(&mut self, idx: usize) -> usize {
        if idx >= self.items.len() {
            return 0;
        }
        let keep_id = self.items[idx].id;
        let mut removed = Vec::new();
        self.items.retain(|it| {
            if it.id == keep_id {
                true
            } else {
                removed.push(it.clone());
                false
            }
        });
        let count = removed.len();
        for it in removed {
            self.thumbs.remove(&it.id);
            self.delete_files_for(&it);
        }
        self.save_index();
        count
    }

    pub fn clear_all(&mut self) -> usize {
        let count = self.items.len();
        let removed = std::mem::take(&mut self.items);
        self.thumbs.clear();
        for it in removed {
            self.delete_files_for(&it);
        }
        self.save_index();
        count
    }

    fn enforce_limit(&mut self) {
        while self.items.len() > MAX_RACK_ITEMS {
            let old = self.items.remove(0);
            self.thumbs.remove(&old.id);
            self.delete_files_for(&old);
        }
    }

    fn delete_files_for(&self, item: &RackItem) {
        if let Some(ref f) = item.full_file {
            let _ = fs::remove_file(self.base_dir.join("full").join(f));
        }
        if let Some(ref t) = item.thumb_file {
            let _ = fs::remove_file(self.base_dir.join("thumbs").join(t));
        }
    }

    fn save_index(&self) {
        let _ = fs::create_dir_all(&self.base_dir);
        let idx = RackIndex {
            next_id: self.next_id,
            items: self.items.clone(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&idx) {
            let tmp = self.base_dir.join("rack_items.json.tmp");
            if fs::write(&tmp, json).is_ok() {
                let _ = fs::rename(&tmp, self.base_dir.join("rack_items.json"));
            }
        }
    }
}

fn make_rack_thumb(src: &ScreenshotImage, max_w: u32, max_h: u32) -> ScreenshotImage {
    let sw = src.width.max(1);
    let sh = src.height.max(1);
    let scale = (max_w as f32 / sw as f32)
        .min(max_h as f32 / sh as f32)
        .min(1.0);
    let tw = (sw as f32 * scale).round().max(1.0) as u32;
    let th = (sh as f32 * scale).round().max(1.0) as u32;
    let mut out = vec![0u8; (tw as usize) * (th as usize) * 4];
    for y in 0..(th as usize) {
        let sy = ((y as f32 / scale).floor() as usize).min((sh - 1) as usize);
        for x in 0..(tw as usize) {
            let sx = ((x as f32 / scale).floor() as usize).min((sw - 1) as usize);
            let si = (sy * sw as usize + sx) * 4;
            let di = (y * tw as usize + x) * 4;
            out[di..di + 4].copy_from_slice(&src.bgra[si..si + 4]);
        }
    }
    ScreenshotImage::new(tw, th, out)
}

fn parse_hex_color(s: &str) -> Option<u32> {
    let hex = s.strip_prefix('#').unwrap_or(s);
    if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        None
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rack_store_persists_reorders_captions_and_batch_removes() {
        let dir = std::env::temp_dir().join(format!("aitiy_rack_test_{}", now_unix_ms()));
        let _ = fs::remove_dir_all(&dir);
        let mut store = RackStore::load_or_new(dir.clone());

        let img = ScreenshotImage::new(64, 48, vec![200u8; 64 * 48 * 4]);
        let idx0 = store.add_image(&img, "主界面截图").unwrap();
        let idx1 = store.add_note("待办：检查接口", 1).unwrap();
        let idx2 = store.add_text("#38BDF8").unwrap();
        assert_eq!((idx0, idx1, idx2), (0, 1, 2));
        assert_eq!(store.items()[2].hex_color, Some(0x38BDF8));

        assert!(store.reorder(2, 0));
        assert_eq!(store.items()[0].kind, RackCardKind::Text);
        let img_id = store.items()[1].id;
        assert!(store.set_caption(img_id, "登录页设计稿".into()));

        // Reload from disk and verify full persistence
        let mut reloaded = RackStore::load_or_new(dir.clone());
        assert_eq!(reloaded.items().len(), 3);
        assert_eq!(reloaded.items()[1].caption, "登录页设计稿");
        assert!(reloaded.ensure_thumb(img_id).is_some());

        // Batch remove left of index 1 -> removes index 0
        assert_eq!(reloaded.remove_left_of(1), 1);
        assert_eq!(reloaded.items().len(), 2);
        // Keep only index 0 -> removes index 1
        assert_eq!(reloaded.keep_only(0), 1);
        assert_eq!(reloaded.items().len(), 1);
        assert_eq!(reloaded.clear_all(), 1);
        assert!(reloaded.items().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
