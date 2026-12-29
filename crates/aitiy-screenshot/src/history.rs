use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{ScreenshotError, ScreenshotImage};

const MAX_HISTORY_ITEMS: usize = 30;
const THUMB_MAX_W: u32 = 160;
const THUMB_MAX_H: u32 = 96;

static NEXT_ID_NONCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryKind {
    Screenshot,
    LongScreenshot,
    Pin,
}

impl HistoryKind {
    pub fn label(self) -> &'static str {
        match self {
            HistoryKind::Screenshot => "截图",
            HistoryKind::LongScreenshot => "长截图",
            HistoryKind::Pin => "贴图",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: u64,
    pub kind: HistoryKind,
    pub width: u32,
    pub height: u32,
    pub created_at_secs: u64,
    pub file_name: String,
    pub screen_x: Option<i32>,
    pub screen_y: Option<i32>,
}

impl HistoryEntry {
    /// Human-readable relative/wall label such as `09:42` or `刚刚`.
    pub fn display_time(&self, now_secs: u64) -> String {
        let diff = now_secs.saturating_sub(self.created_at_secs);
        if diff < 60 {
            "刚刚".into()
        } else if diff < 3600 {
            format!("{}分钟前", diff / 60)
        } else if diff < 86_400 {
            format!("{}小时前", diff / 3600)
        } else {
            format!("{}天前", diff / 86_400)
        }
    }
}

/// Disk-backed screenshot & pin history store.
/// Keeps only tiny `160x96` thumbnails in RAM (< 1.2 MB for 30 entries) while full-resolution
/// PNGs are persisted under `%APPDATA%\Aitiy-RS\history\` and loaded on demand.
pub struct HistoryStore {
    base_dir: PathBuf,
    entries: Vec<HistoryEntry>,
    thumbs: HashMap<u64, Option<ScreenshotImage>>,
    revision: std::cell::Cell<u64>,
}

impl HistoryStore {
    pub fn default_dir() -> PathBuf {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            PathBuf::from(appdata).join("Aitiy-RS").join("history")
        } else {
            PathBuf::from("history")
        }
    }

    pub fn load_or_new(base_dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&base_dir);
        let index_path = base_dir.join("index.json");
        let mut entries: Vec<HistoryEntry> = fs::read_to_string(&index_path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();

        let orig_len = entries.len();
        // Keep only entries whose backing PNG still exists on disk
        entries.retain(|e| base_dir.join(&e.file_name).is_file());
        if entries.len() > MAX_HISTORY_ITEMS {
            for old in entries.drain(MAX_HISTORY_ITEMS..) {
                let _ = fs::remove_file(base_dir.join(&old.file_name));
                let _ = fs::remove_file(base_dir.join(format!("thumb_{}", old.file_name)));
            }
        }

        // Sweep genuinely orphaned item_*.png and thumb_item_*.png files left by earlier crashed runs (>60s old)
        let referenced: HashSet<&str> = entries.iter().map(|e| e.file_name.as_str()).collect();
        let now_sys = SystemTime::now();
        if let Ok(rd) = fs::read_dir(&base_dir) {
            for entry in rd.flatten() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                let base_name = name_str.strip_prefix("thumb_").unwrap_or(&name_str);
                if base_name.starts_with("item_")
                    && base_name.ends_with(".png")
                    && !referenced.contains(base_name)
                {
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

        let store = Self {
            base_dir,
            entries,
            thumbs: HashMap::new(),
            revision: std::cell::Cell::new(1),
        };
        if store.entries.len() != orig_len {
            store.save_index();
        }
        store
    }

    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    pub fn revision(&self) -> u64 {
        self.revision.get()
    }

    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Saves `image` to `base_dir` as PNG and builds a lightweight thumbnail.
    /// Designed to be called from a background thread so the UI thread never blocks on PNG encoding!
    pub fn write_entry_to_disk(
        base_dir: &Path,
        kind: HistoryKind,
        image: &ScreenshotImage,
        screen_pos: Option<(i32, i32)>,
    ) -> Result<(HistoryEntry, ScreenshotImage), ScreenshotError> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let nonce = NEXT_ID_NONCE.fetch_add(1, Ordering::Relaxed);
        let id = now_ms.wrapping_mul(1000).wrapping_add(nonce % 1000);
        let created_at_secs = now_ms / 1000;
        let file_name = format!("item_{id}.png");
        let full_path = base_dir.join(&file_name);

        image.save_png(&full_path)?;
        let thumb = image.make_thumbnail(THUMB_MAX_W, THUMB_MAX_H);
        let _ = thumb.save_png(&base_dir.join(format!("thumb_{file_name}")));
        let entry = HistoryEntry {
            id,
            kind,
            width: image.width,
            height: image.height,
            created_at_secs,
            file_name,
            screen_x: screen_pos.map(|p| p.0),
            screen_y: screen_pos.map(|p| p.1),
        };
        Ok((entry, thumb))
    }

    /// Inserts a newly recorded entry at the front, prunes beyond `MAX_HISTORY_ITEMS`, and saves `index.json`.
    pub fn insert_recorded(&mut self, entry: HistoryEntry, thumb: ScreenshotImage) {
        let id = entry.id;
        self.entries.insert(0, entry);
        self.thumbs.insert(id, Some(thumb));

        while self.entries.len() > MAX_HISTORY_ITEMS {
            if let Some(old) = self.entries.pop() {
                self.thumbs.remove(&old.id);
                let _ = fs::remove_file(self.base_dir.join(&old.file_name));
                let _ = fs::remove_file(self.base_dir.join(format!("thumb_{}", old.file_name)));
            }
        }
        self.save_index();
    }

    /// Returns cached thumbnail, lazily loading the persisted tiny thumbnail PNG first (~0.2ms)
    /// and falling back to full PNG decode + one-time thumbnail backfill for legacy entries.
    /// Caches decode failures as `None` so corrupt/deleted PNGs never stall every `WM_PAINT`.
    pub fn ensure_thumbnail(&mut self, id: u64) -> Option<&ScreenshotImage> {
        if !self.thumbs.contains_key(&id) {
            let file_name = self.entries.iter().find(|e| e.id == id)?.file_name.clone();
            let thumb_path = self.base_dir.join(format!("thumb_{file_name}"));
            let thumb = ScreenshotImage::load_png(&thumb_path).ok().or_else(|| {
                let full_path = self.base_dir.join(&file_name);
                let shrunk = ScreenshotImage::load_png(&full_path)
                    .ok()
                    .map(|loaded| loaded.make_thumbnail(THUMB_MAX_W, THUMB_MAX_H))?;
                let _ = shrunk.save_png(&thumb_path);
                Some(shrunk)
            });
            self.thumbs.insert(id, thumb);
        }
        self.thumbs.get(&id).and_then(|opt| opt.as_ref())
    }

    /// Loads the full-resolution BGRA image from disk for re-pinning or copying.
    pub fn load_full_image(&self, id: u64) -> Result<ScreenshotImage, ScreenshotError> {
        let entry = self
            .entries
            .iter()
            .find(|e| e.id == id)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "entry not found"))?;
        ScreenshotImage::load_png(&self.base_dir.join(&entry.file_name))
    }

    pub fn entry_by_id(&self, id: u64) -> Option<&HistoryEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn remove(&mut self, id: u64) -> bool {
        if let Some(pos) = self.entries.iter().position(|e| e.id == id) {
            let removed = self.entries.remove(pos);
            self.thumbs.remove(&id);
            let _ = fs::remove_file(self.base_dir.join(&removed.file_name));
            let _ = fs::remove_file(self.base_dir.join(format!("thumb_{}", removed.file_name)));
            self.save_index();
            true
        } else {
            false
        }
    }

    pub fn clear(&mut self) {
        for e in self.entries.drain(..) {
            let _ = fs::remove_file(self.base_dir.join(&e.file_name));
            let _ = fs::remove_file(self.base_dir.join(format!("thumb_{}", e.file_name)));
        }
        self.thumbs.clear();
        self.save_index();
    }

    /// Releases decoded BGRA thumbnails from RAM while keeping the on-disk index intact;
    /// thumbnails reload lazily when the History tab is opened again.
    pub fn clear_thumbnails(&mut self) {
        self.thumbs.clear();
    }

    fn save_index(&self) {
        self.revision.set(self.revision.get().wrapping_add(1));
        let _ = fs::create_dir_all(&self.base_dir);
        if let Ok(json) = serde_json::to_string_pretty(&self.entries) {
            let tmp = self.base_dir.join("index.json.tmp");
            if fs::write(&tmp, &json).is_ok() {
                if fs::rename(&tmp, self.base_dir.join("index.json")).is_err() {
                    let _ = fs::remove_file(&tmp);
                    let _ = fs::write(self.base_dir.join("index.json"), json);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_store_records_reloads_and_deletes() {
        let dir = std::env::temp_dir().join("aitiy_rs_history_unit_test");
        let _ = fs::remove_dir_all(&dir);

        let img = ScreenshotImage::new(20, 10, vec![128u8; 20 * 10 * 4]);
        let (entry, thumb) =
            HistoryStore::write_entry_to_disk(&dir, HistoryKind::Pin, &img, Some((100, 200)))
                .unwrap();
        let id = entry.id;

        let mut store = HistoryStore::load_or_new(dir.clone());
        store.insert_recorded(entry, thumb);
        assert_eq!(store.len(), 1);

        // Reload from disk in a fresh HistoryStore
        let mut reloaded = HistoryStore::load_or_new(dir.clone());
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded.entries()[0].kind, HistoryKind::Pin);
        assert!(reloaded.ensure_thumbnail(id).is_some());

        let full = reloaded.load_full_image(id).unwrap();
        assert_eq!(full.width, 20);
        assert_eq!(full.height, 10);

        assert!(reloaded.remove(id));
        assert!(reloaded.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
