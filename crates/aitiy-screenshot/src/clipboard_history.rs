use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{quick_frame_hash, ScreenshotError, ScreenshotImage};

const MAX_CLIPBOARD_ITEMS: usize = 50;
const MAX_TEXT_BYTES: usize = 65_536;
const CLIP_THUMB_W: u32 = 120;
const CLIP_THUMB_H: u32 = 64;

static NEXT_CLIP_NONCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClipboardEntryKind {
    Text {
        text: String,
        preview: String,
        char_count: usize,
    },
    Image {
        file_name: String,
        width: u32,
        height: u32,
        #[serde(default)]
        hash: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardEntry {
    pub id: u64,
    pub created_at_secs: u64,
    #[serde(default)]
    pub pinned: bool,
    pub kind: ClipboardEntryKind,
}

impl ClipboardEntry {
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

fn make_text_preview(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_ws = false;
    for ch in raw.trim().chars() {
        if out.chars().count() >= 96 {
            out.push('…');
            break;
        }
        if ch == '\r' || ch == '\n' || ch == '\t' || ch == ' ' {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn next_clip_id() -> (u64, u64) {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let nonce = NEXT_CLIP_NONCE.fetch_add(1, Ordering::Relaxed);
    let id = now_ms.wrapping_mul(1000).wrapping_add(nonce % 1000);
    (id, now_ms / 1000)
}

/// Persistent clipboard history store supporting both Text and Images.
/// - Deduplicates repeated text/image copies and promotes them to the top.
/// - Supports pinning (`pinned = true`) so favorite snippets stay at the top and survive clear.
/// - Stores copied images on disk under `%APPDATA%\Aitiy-RS\clipboard\` with tiny 120x64 thumbnails in RAM.
pub struct ClipboardHistoryStore {
    base_dir: PathBuf,
    entries: Vec<ClipboardEntry>,
    thumbs: HashMap<u64, Option<ScreenshotImage>>,
    revision: std::cell::Cell<u64>,
}

impl ClipboardHistoryStore {
    pub fn default_dir() -> PathBuf {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            PathBuf::from(appdata).join("Aitiy-RS").join("clipboard")
        } else {
            PathBuf::from("clipboard")
        }
    }

    pub fn load_or_new(base_dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&base_dir);
        let index_path = base_dir.join("index.json");
        let mut entries: Vec<ClipboardEntry> = fs::read_to_string(&index_path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();

        entries.retain(|e| match &e.kind {
            ClipboardEntryKind::Text { text, .. } => !text.trim().is_empty(),
            ClipboardEntryKind::Image { file_name, .. } => base_dir.join(file_name).is_file(),
        });
        entries.truncate(MAX_CLIPBOARD_ITEMS);

        let mut store = Self {
            base_dir,
            entries,
            thumbs: HashMap::new(),
            revision: std::cell::Cell::new(1),
        };
        store.sort_pinned_first();
        store
    }

    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    pub fn entries(&self) -> &[ClipboardEntry] {
        &self.entries
    }

    pub fn revision(&self) -> u64 {
        self.revision.get()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entry_by_id(&self, id: u64) -> Option<&ClipboardEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Records a copied text snippet (deduplicating and bumping existing matches to the top).
    /// Returns `true` if history changed.
    pub fn record_text(&mut self, raw: &str) -> bool {
        if raw.trim().is_empty() {
            return false;
        }
        // Cap individual text entry at 64 KB on valid UTF-8 boundary
        let mut text = if raw.len() > MAX_TEXT_BYTES {
            let mut end = MAX_TEXT_BYTES;
            while end > 0 && !raw.is_char_boundary(end) {
                end -= 1;
            }
            raw[..end].to_string()
        } else {
            raw.to_string()
        };
        if text.is_empty() {
            return false;
        }

        let (id, now_secs) = next_clip_id();
        if let Some(pos) = self.entries.iter().position(|e| match &e.kind {
            ClipboardEntryKind::Text { text: existing, .. } => existing == &text,
            _ => false,
        }) {
            let mut existing = self.entries.remove(pos);
            existing.created_at_secs = now_secs;
            self.entries.insert(0, existing);
            self.sort_pinned_first();
            self.save_index();
            return true;
        }

        let char_count = text.chars().count();
        let preview = make_text_preview(&text);
        if text.len() > MAX_TEXT_BYTES {
            text.truncate(MAX_TEXT_BYTES);
        }
        self.entries.insert(
            0,
            ClipboardEntry {
                id,
                created_at_secs: now_secs,
                pinned: false,
                kind: ClipboardEntryKind::Text {
                    text,
                    preview,
                    char_count,
                },
            },
        );
        self.sort_pinned_first();
        self.prune_overflow();
        self.save_index();
        true
    }

    /// Saves a copied clipboard image to disk on a background thread and returns `(entry, thumb)`.
    pub fn write_image_to_disk(
        base_dir: &Path,
        image: &ScreenshotImage,
    ) -> Result<(ClipboardEntry, ScreenshotImage), ScreenshotError> {
        let (id, now_secs) = next_clip_id();
        let file_name = format!("clip_{id}.png");
        let full_path = base_dir.join(&file_name);
        image.save_png(&full_path)?;
        let thumb = image.make_thumbnail(CLIP_THUMB_W, CLIP_THUMB_H);
        let _ = thumb.save_png(&base_dir.join(format!("thumb_{file_name}")));
        let hash = quick_frame_hash(&image.bgra);
        let entry = ClipboardEntry {
            id,
            created_at_secs: now_secs,
            pinned: false,
            kind: ClipboardEntryKind::Image {
                file_name,
                width: image.width,
                height: image.height,
                hash,
            },
        };
        Ok((entry, thumb))
    }

    /// Inserts a background-recorded clipboard image, deduplicating against identical image hashes.
    pub fn insert_recorded_image(&mut self, entry: ClipboardEntry, thumb: ScreenshotImage) {
        let new_hash = match &entry.kind {
            ClipboardEntryKind::Image { hash, .. } => *hash,
            _ => 0,
        };
        let new_dims = match &entry.kind {
            ClipboardEntryKind::Image { width, height, .. } => (*width, *height),
            _ => (0, 0),
        };
        if new_hash != 0 {
            if let Some(pos) = self.entries.iter().position(|e| match &e.kind {
                ClipboardEntryKind::Image {
                    width,
                    height,
                    hash,
                    ..
                } => *hash == new_hash && (*width, *height) == new_dims,
                _ => false,
            }) {
                // Remove newly written duplicate PNG and thumbnail, then bump existing entry to top
                if let ClipboardEntryKind::Image { file_name, .. } = &entry.kind {
                    let _ = fs::remove_file(self.base_dir.join(file_name));
                    let _ = fs::remove_file(self.base_dir.join(format!("thumb_{file_name}")));
                }
                let mut existing = self.entries.remove(pos);
                existing.created_at_secs = entry.created_at_secs;
                self.entries.insert(0, existing);
                self.sort_pinned_first();
                self.save_index();
                return;
            }
        }

        let id = entry.id;
        self.entries.insert(0, entry);
        self.thumbs.insert(id, Some(thumb));
        self.sort_pinned_first();
        self.prune_overflow();
        self.save_index();
    }

    pub fn ensure_thumbnail(&mut self, id: u64) -> Option<&ScreenshotImage> {
        if !self.thumbs.contains_key(&id) {
            let file_name = match &self.entries.iter().find(|e| e.id == id)?.kind {
                ClipboardEntryKind::Image { file_name, .. } => file_name.clone(),
                ClipboardEntryKind::Text { .. } => return None,
            };
            let thumb_path = self.base_dir.join(format!("thumb_{file_name}"));
            let thumb = ScreenshotImage::load_png(&thumb_path).ok().or_else(|| {
                let shrunk = ScreenshotImage::load_png(&self.base_dir.join(&file_name))
                    .ok()
                    .map(|loaded| loaded.make_thumbnail(CLIP_THUMB_W, CLIP_THUMB_H))?;
                let _ = shrunk.save_png(&thumb_path);
                Some(shrunk)
            });
            // Negative-cache decode failures so missing/corrupt PNGs are never retried every repaint.
            self.thumbs.insert(id, thumb);
        }
        self.thumbs.get(&id).and_then(|o| o.as_ref())
    }

    pub fn toggle_pin(&mut self, id: u64) -> bool {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.pinned = !entry.pinned;
            self.sort_pinned_first();
            self.save_index();
            true
        } else {
            false
        }
    }

    pub fn remove(&mut self, id: u64) -> bool {
        if let Some(pos) = self.entries.iter().position(|e| e.id == id) {
            let removed = self.entries.remove(pos);
            self.thumbs.remove(&id);
            if let ClipboardEntryKind::Image { file_name, .. } = removed.kind {
                let _ = fs::remove_file(self.base_dir.join(&file_name));
                let _ = fs::remove_file(self.base_dir.join(format!("thumb_{file_name}")));
            }
            self.save_index();
            true
        } else {
            false
        }
    }

    /// Clears all non-pinned entries (preserving pinned favorites!).
    pub fn clear_unpinned(&mut self) {
        let mut kept = Vec::new();
        for e in self.entries.drain(..) {
            if e.pinned {
                kept.push(e);
            } else {
                self.thumbs.remove(&e.id);
                if let ClipboardEntryKind::Image { file_name, .. } = e.kind {
                    let _ = fs::remove_file(self.base_dir.join(&file_name));
                    let _ = fs::remove_file(self.base_dir.join(format!("thumb_{file_name}")));
                }
            }
        }
        self.entries = kept;
        self.save_index();
    }

    /// Releases decoded BGRA thumbnails from RAM while keeping on-disk images intact;
    /// thumbnails reload lazily when the History tab is opened again.
    pub fn clear_thumbnails(&mut self) {
        self.thumbs.clear();
    }

    fn sort_pinned_first(&mut self) {
        self.entries.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.created_at_secs.cmp(&a.created_at_secs))
        });
    }

    fn prune_overflow(&mut self) {
        while self.entries.len() > MAX_CLIPBOARD_ITEMS {
            // Drop oldest unpinned entry first
            if let Some(pos) = self.entries.iter().rposition(|e| !e.pinned) {
                let old = self.entries.remove(pos);
                self.thumbs.remove(&old.id);
                if let ClipboardEntryKind::Image { file_name, .. } = old.kind {
                    let _ = fs::remove_file(self.base_dir.join(&file_name));
                    let _ = fs::remove_file(self.base_dir.join(format!("thumb_{file_name}")));
                }
            } else {
                break;
            }
        }
    }

    fn save_index(&self) {
        self.revision.set(self.revision.get().wrapping_add(1));
        let _ = fs::create_dir_all(&self.base_dir);
        if let Ok(json) = serde_json::to_string_pretty(&self.entries) {
            let tmp = self.base_dir.join("index.json.tmp");
            let dst = self.base_dir.join("index.json");
            if fs::write(&tmp, json).is_ok() {
                let _ = fs::rename(&tmp, &dst);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_history_text_dedup_pin_and_image_roundtrip() {
        let dir = std::env::temp_dir().join("aitiy_rs_clip_hist_unit_test");
        let _ = fs::remove_dir_all(&dir);

        let mut store = ClipboardHistoryStore::load_or_new(dir.clone());
        assert!(store.record_text("hello world"));
        assert!(store.record_text("second item"));
        assert_eq!(store.len(), 2);

        // Pin first text item and verify it stays at top & survives clear_unpinned
        let first_id = store.entries()[1].id;
        assert!(store.toggle_pin(first_id));
        assert!(store.entries()[0].pinned);

        // Dedup check
        assert!(store.record_text("hello world"));
        assert_eq!(store.len(), 2);

        // Image record & reload check
        let img = ScreenshotImage::new(16, 12, vec![90u8; 16 * 12 * 4]);
        let (entry, thumb) = ClipboardHistoryStore::write_image_to_disk(&dir, &img).unwrap();
        let img_id = entry.id;
        store.insert_recorded_image(entry, thumb);
        assert_eq!(store.len(), 3);

        let mut reloaded = ClipboardHistoryStore::load_or_new(dir.clone());
        assert_eq!(reloaded.len(), 3);
        assert!(reloaded.ensure_thumbnail(img_id).is_some());

        reloaded.clear_unpinned();
        assert_eq!(reloaded.len(), 1);
        assert!(reloaded.entries()[0].pinned);

        let _ = fs::remove_dir_all(&dir);
    }
}
