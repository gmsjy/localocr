use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use image::{DynamicImage, ImageFormat, RgbaImage};
use serde::{Deserialize, Serialize};

pub const MAX_STORED_IMAGE_SIDE: u32 = 1600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryFilter {
    All = 0,
    Favorites = 1,
    Ocr = 2,
    Clipboard = 3,
}

impl HistoryFilter {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Favorites,
            2 => Self::Ocr,
            3 => Self::Clipboard,
            _ => Self::All,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryItem {
    pub id: String,
    pub text: String,
    /// Optional structured HTML table markup for Excel/Word pasting (survives restarts).
    #[serde(default)]
    pub table_html: Option<String>,
    pub mode_key: String,
    pub mode_label: String,
    pub engine: String,
    pub created_at: u64,
    pub is_ocr: bool,
    pub pinned: bool,
    pub image_path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewHistoryEntry {
    pub text: String,
    pub table_html: Option<String>,
    pub mode_key: String,
    pub mode_label: String,
    pub engine: String,
    pub is_ocr: bool,
    pub image: Option<RgbaImage>,
}

pub struct HistoryStore {
    root: PathBuf,
    state: Mutex<StoreState>,
}

struct StoreState {
    items: Vec<HistoryItem>,
    counter: u64,
}

impl HistoryStore {
    pub fn open(root: PathBuf) -> Self {
        let images_dir = root.join("images");
        let _ = fs::create_dir_all(&images_dir);
        let json_path = root.join("history.json");
        let items = fs::read_to_string(&json_path)
            .ok()
            .and_then(|text| serde_json::from_str::<Vec<HistoryItem>>(&text).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|item| !item.text.trim().is_empty())
            .collect::<Vec<_>>();
        let mut referenced: BTreeSet<PathBuf> = items
            .iter()
            .filter_map(|item| item.image_path.as_ref().map(PathBuf::from))
            .collect();
        if let Ok(entries) = fs::read_dir(&images_dir) {
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
                {
                    referenced.insert(path);
                }
            }
        }
        if let Ok(entries) = fs::read_dir(&images_dir) {
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
                    && !referenced.contains(&path)
                {
                    let _ = fs::remove_file(&path);
                }
            }
        }
        let counter = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(1);
        Self {
            root,
            state: Mutex::new(StoreState { items, counter }),
        }
    }

    pub fn default_dir() -> PathBuf {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata).join("LocalOCR").join("history");
        }
        std::env::temp_dir().join("LocalOCR-history")
    }

    pub fn add(&self, entry: NewHistoryEntry, limit: u32) -> Option<String> {
        let trimmed = normalize_clipboard_text(&entry.text);
        if trimmed.trim().is_empty() {
            return None;
        }
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());

        if let Some(existing_idx) = state.items.iter().position(|item| {
            if entry.is_ocr {
                item.is_ocr && normalize_clipboard_text(&item.text) == trimmed
            } else {
                !item.is_ocr && normalize_clipboard_text(&item.text) == trimmed
            }
        }) {
            let mut existing = state.items.remove(existing_idx);
            if entry.is_ocr {
                // Upgrade latest text/label/engine for OCR items, while keeping an existing image
                // if the new one wasn't captured (e.g. re-copy from result box).
                existing.text = entry.text;
                existing.table_html = entry.table_html.or(existing.table_html);
                existing.mode_key = entry.mode_key;
                existing.mode_label = entry.mode_label;
                existing.engine = entry.engine;
            }
            existing.created_at = now_millis();
            if let Some(image) = &entry.image {
                let image_path =
                    save_history_image(&self.root, &entry_key(&existing, state.counter), image)
                        .ok();
                let old_path = existing.image_path.take();
                existing.image_path = image_path.or(old_path.clone());
                if let Some(old) = old_path {
                    if existing.image_path.as_deref() != Some(old.as_str()) {
                        remove_image_if_unreferenced(&state.items, &old);
                    }
                }
            }
            let id = existing.id.clone();
            state.items.insert(0, existing);
            self.evict_locked(&mut state, limit);
            let _ = self.persist_locked(&state);
            return Some(id);
        }

        state.counter = state.counter.saturating_add(1);
        let id = format!("h-{}-{}", now_millis(), state.counter);
        let image_path = entry
            .image
            .as_ref()
            .and_then(|img| save_history_image(&self.root, &id, img).ok());
        let item = HistoryItem {
            id: id.clone(),
            text: entry.text,
            table_html: entry.table_html,
            mode_key: entry.mode_key,
            mode_label: entry.mode_label,
            engine: entry.engine,
            created_at: now_millis(),
            is_ocr: entry.is_ocr,
            pinned: false,
            image_path,
        };
        state.items.insert(0, item);
        self.evict_locked(&mut state, limit);
        let _ = self.persist_locked(&state);
        Some(id)
    }

    fn evict_locked(&self, state: &mut StoreState, limit: u32) {
        let limit = limit.max(10) as usize;
        if state.items.len() <= limit {
            return;
        }
        // Pinned items are kept first; only unpinned items beyond the budget are evicted.
        let unpinned_count = state.items.iter().filter(|item| !item.pinned).count();
        let budget_for_unpinned = limit.saturating_sub(state.items.len() - unpinned_count);
        let mut remaining_unpinned = budget_for_unpinned;
        let mut keep = Vec::with_capacity(state.items.len());
        let mut removed_paths = Vec::new();
        for item in state.items.drain(..) {
            if item.pinned {
                keep.push(item);
            } else if remaining_unpinned > 0 {
                remaining_unpinned -= 1;
                keep.push(item);
            } else {
                if let Some(p) = item.image_path {
                    removed_paths.push(p);
                }
            }
        }
        // Preserve newest-first order among pinned/unpinned by sorting by created_at desc.
        keep.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        state.items = keep;
        let kept_paths: BTreeSet<&str> = state
            .items
            .iter()
            .filter_map(|i| i.image_path.as_deref())
            .collect();
        for path in removed_paths {
            if !kept_paths.contains(path.as_str()) {
                let _ = fs::remove_file(path);
            }
        }
    }

    pub fn toggle_pin(&self, id: &str) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(item) = state.items.iter_mut().find(|item| item.id == id) {
            item.pinned = !item.pinned;
            let pinned = item.pinned;
            let _ = self.persist_locked(&state);
            return pinned;
        }
        false
    }

    pub fn update_text(&self, id: &str, new_text: &str) -> bool {
        if new_text.trim().is_empty() {
            return false;
        }
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(item) = state.items.iter_mut().find(|item| item.id == id) {
            item.text = new_text.to_string();
            let _ = self.persist_locked(&state);
            return true;
        }
        false
    }

    pub fn update_recognition(
        &self,
        id: &str,
        new_text: &str,
        table_html: Option<String>,
        mode_key: &str,
        mode_label: &str,
        engine: &str,
    ) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(item) = state.items.iter_mut().find(|item| item.id == id) {
            item.text = new_text.to_string();
            item.table_html = table_html;
            item.mode_key = mode_key.to_string();
            item.mode_label = mode_label.to_string();
            item.engine = engine.to_string();
            item.is_ocr = true;
            item.created_at = now_millis();
            let _ = self.persist_locked(&state);
            return true;
        }
        false
    }

    pub fn delete(&self, id: &str) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let pos = state.items.iter().position(|item| item.id == id);
        if let Some(pos) = pos {
            let removed = state.items.remove(pos);
            if let Some(path) = removed.image_path {
                remove_image_if_unreferenced(&state.items, &path);
            }
            let _ = self.persist_locked(&state);
            return true;
        }
        false
    }

    pub fn clear_unpinned(&self) -> usize {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let before = state.items.len();
        let mut removed_paths = Vec::new();
        state.items.retain(|item| {
            if item.pinned {
                true
            } else {
                if let Some(p) = &item.image_path {
                    removed_paths.push(p.clone());
                }
                false
            }
        });
        for path in removed_paths {
            remove_image_if_unreferenced(&state.items, &path);
        }
        let removed = before - state.items.len();
        let _ = self.persist_locked(&state);
        removed
    }

    pub fn clear_all(&self) -> usize {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let count = state.items.len();
        let images_dir = self.root.join("images");
        state.items.clear();
        if images_dir.is_dir() {
            let _ = fs::remove_dir_all(&images_dir);
        }
        let _ = fs::create_dir_all(&images_dir);
        let _ = self.persist_locked(&state);
        count
    }

    pub fn get(&self, id: &str) -> Option<HistoryItem> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.items.iter().find(|item| item.id == id).cloned()
    }

    pub fn list_filtered(&self, query: &str, filter: HistoryFilter) -> Vec<HistoryItem> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let needle = query.trim().to_lowercase();
        state
            .items
            .iter()
            .filter(|item| match filter {
                HistoryFilter::All => true,
                HistoryFilter::Favorites => item.pinned,
                HistoryFilter::Ocr => item.is_ocr,
                HistoryFilter::Clipboard => !item.is_ocr,
            })
            .filter(|item| {
                if needle.is_empty() {
                    return true;
                }
                item.text.to_lowercase().contains(&needle)
                    || item.mode_label.to_lowercase().contains(&needle)
                    || item.engine.to_lowercase().contains(&needle)
            })
            .cloned()
            .collect()
    }

    pub fn count_all(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .items
            .len()
    }

    pub fn save_all_now(&self) {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let _ = self.persist_locked(&state);
    }

    fn persist_locked(&self, state: &StoreState) -> std::io::Result<()> {
        fs::create_dir_all(&self.root)?;
        let payload = serde_json::to_string_pretty(&state.items)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        let tmp = self.root.join("history.json.tmp");
        fs::write(&tmp, payload)?;
        fs::rename(tmp, self.root.join("history.json"))
    }
}

fn entry_key(item: &HistoryItem, counter: u64) -> String {
    format!("{}-{}", item.id, counter)
}

fn remove_image_if_unreferenced(items: &[HistoryItem], path: &str) {
    if !items
        .iter()
        .any(|item| item.image_path.as_deref() == Some(path))
    {
        let _ = fs::remove_file(path);
    }
}

pub fn save_history_image(root: &Path, key: &str, image: &RgbaImage) -> std::io::Result<String> {
    let images_dir = root.join("images");
    fs::create_dir_all(&images_dir)?;
    let scaled: DynamicImage = DynamicImage::ImageRgba8(image.clone());
    let bounded = if image.width() > MAX_STORED_IMAGE_SIDE || image.height() > MAX_STORED_IMAGE_SIDE
    {
        scaled.thumbnail(MAX_STORED_IMAGE_SIDE, MAX_STORED_IMAGE_SIDE)
    } else {
        scaled
    };
    let safe_key: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let path = images_dir.join(format!("{safe_key}.png"));
    bounded
        .save_with_format(&path, ImageFormat::Png)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    Ok(path.to_string_lossy().into_owned())
}

pub fn normalize_clipboard_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_string()
}

pub fn relative_time_label(timestamp_ms: u64, now_ms: u64) -> String {
    if timestamp_ms == 0 {
        return "刚刚".to_string();
    }
    let diff_secs = now_ms.saturating_sub(timestamp_ms) / 1000;
    if diff_secs < 45 {
        "刚刚".to_string()
    } else if diff_secs < 3600 {
        format!("{} 分钟前", diff_secs / 60)
    } else if diff_secs < 86_400 {
        format!("{} 小时前", diff_secs / 3600)
    } else if diff_secs < 7 * 86_400 {
        format!("{} 天前", diff_secs / 86_400)
    } else {
        format!("{} 天前", diff_secs / 86_400)
    }
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    fn temp_store_root(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "localocr-history-test-{name}-{}-{}",
            std::process::id(),
            TEST_COUNTER.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn ocr_entry(text: &str) -> NewHistoryEntry {
        NewHistoryEntry {
            text: text.to_string(),
            table_html: None,
            mode_key: "text".into(),
            mode_label: "文字识别".into(),
            engine: "PP-OCRv6".into(),
            is_ocr: true,
            image: None,
        }
    }

    #[test]
    fn deduplicates_same_ocr_text_and_persists_across_reopen() {
        let root = temp_store_root("dedupe");
        {
            let store = HistoryStore::open(root.clone());
            assert!(store.add(ocr_entry(" hello world "), 100).is_some());
            assert!(store.add(ocr_entry("hello world\n"), 100).is_some());
            assert_eq!(store.count_all(), 1);
        }
        {
            let reopened = HistoryStore::open(root.clone());
            assert_eq!(reopened.count_all(), 1);
            let list = reopened.list_filtered("HELLO", HistoryFilter::Ocr);
            assert_eq!(list.len(), 1);
            assert_eq!(reopened.list_filtered("x", HistoryFilter::All).len(), 0);
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn pinned_items_survive_limit_eviction_and_clear_unpinned() {
        let root = temp_store_root("pin");
        let store = HistoryStore::open(root.clone());
        let first = store.add(ocr_entry("first-pinned"), 50).unwrap();
        assert!(store.toggle_pin(&first));
        for i in 0..80 {
            store.add(ocr_entry(&format!("entry-{i}")), 50);
        }
        assert!(store.get(&first).is_some());
        assert!(store.count_all() <= 50);

        let removed = store.clear_unpinned();
        assert!(removed > 0);
        assert_eq!(store.count_all(), 1);
        assert_eq!(store.list_filtered("", HistoryFilter::Favorites).len(), 1);

        assert!(store.delete(&first));
        assert_eq!(store.count_all(), 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn stores_images_and_cleans_orphans() {
        let root = temp_store_root("images");
        let id;
        {
            let store = HistoryStore::open(root.clone());
            let mut entry = ocr_entry("with image");
            entry.image = Some(RgbaImage::from_pixel(
                32,
                24,
                image::Rgba([200, 120, 30, 255]),
            ));
            id = store.add(entry, 100).unwrap();
            let item = store.get(&id).unwrap();
            let path = PathBuf::from(item.image_path.unwrap());
            assert!(path.exists());
        }
        {
            let reopened = HistoryStore::open(root.clone());
            let item = reopened.get(&id).unwrap();
            let path = PathBuf::from(item.image_path.clone().unwrap());
            assert!(path.exists());
            reopened.delete(&id);
            assert!(!path.exists());
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn relative_time_formatting_is_human_readable() {
        assert_eq!(relative_time_label(1000, 120_000), "1 分钟前");
        assert_eq!(relative_time_label(1000, 4000), "刚刚");
    }
}
