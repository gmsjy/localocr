use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

use localocr_core::RecognitionMode;
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel, Weak};

use crate::controller::AppController;
use crate::copy_formats::{
    TablePayload, table_payload_for_copy, table_payload_from_text, text_contains_latex,
    to_clean_latex, to_typst_math,
};
use crate::history::{HistoryFilter, HistoryStore, now_millis, relative_time_label};
use crate::paste::{self, PasteAttempt};
use crate::settings::AppSettings;
use crate::settings_controller::update_settings;
use crate::{HistoryRow, HistoryWindow, schedule_fit_window_to_work_area};

pub const HISTORY_WINDOW_TITLE: &str = "LocalOCR · 历史与剪贴板";

pub(crate) struct HistoryUiState {
    selected_id: String,
    target_window: Option<isize>,
}

#[derive(Clone)]
pub struct HistoryController {
    window: Weak<HistoryWindow>,
    store: Arc<HistoryStore>,
    controller: AppController,
    settings: Arc<RwLock<AppSettings>>,
    state: Arc<Mutex<HistoryUiState>>,
}

impl HistoryController {
    pub fn new(
        window: Weak<HistoryWindow>,
        store: Arc<HistoryStore>,
        controller: AppController,
        settings: Arc<RwLock<AppSettings>>,
    ) -> Self {
        Self::with_state(
            window,
            store,
            controller,
            settings,
            Arc::new(Mutex::new(HistoryUiState {
                selected_id: String::new(),
                target_window: None,
            })),
        )
    }

    pub fn shared_state(&self) -> Arc<Mutex<HistoryUiState>> {
        Arc::clone(&self.state)
    }

    pub fn with_state(
        window: Weak<HistoryWindow>,
        store: Arc<HistoryStore>,
        controller: AppController,
        settings: Arc<RwLock<AppSettings>>,
        state: Arc<Mutex<HistoryUiState>>,
    ) -> Self {
        Self {
            window,
            store,
            controller,
            settings,
            state,
        }
    }

    pub fn on_open_settings<F>(&self, mut callback: F)
    where
        F: FnMut() + 'static,
    {
        if let Some(window) = self.window.upgrade() {
            window.on_open_settings_requested(move || callback());
        }
    }

    pub fn wire(&self, window: &HistoryWindow) {
        window
            .window()
            .on_close_requested(|| slint::CloseRequestResponse::HideWindow);

        let weak = self.window.clone();
        window.on_hide_requested(move || {
            if let Some(window) = weak.upgrade() {
                let _ = window.hide();
            }
        });

        let me = self.clone();
        window.on_query_changed(move |_query| {
            me.refresh_list(None);
        });

        let me = self.clone();
        window.on_filter_changed(move |_index| {
            me.refresh_list(None);
        });

        let me = self.clone();
        window.on_row_selected(move |index| {
            me.load_detail_for_index(index, false);
        });

        let me = self.clone();
        window.on_paste_selected(move || {
            me.copy_current(true);
        });

        let me = self.clone();
        window.on_copy_selected(move || {
            me.copy_current(false);
        });

        let me = self.clone();
        window.on_copy_table_selected(move || {
            me.copy_table_current(false);
        });

        let me = self.clone();
        window.on_copy_latex_selected(move || {
            me.copy_formula_variant(true);
        });

        let me = self.clone();
        window.on_copy_typst_selected(move || {
            me.copy_formula_variant(false);
        });

        let me = self.clone();
        window.on_toggle_pin_selected(move || {
            let id = me.current_id();
            if !id.is_empty() {
                me.store.toggle_pin(&id);
                me.refresh_list(Some(&id));
            }
        });

        let me = self.clone();
        window.on_delete_selected(move || {
            let id = me.current_id();
            if !id.is_empty() {
                me.store.delete(&id);
                me.refresh_list(Some("__next__"));
            }
        });

        let me = self.clone();
        window.on_save_text(move |text| {
            let id = me.current_id();
            if !id.is_empty() && !text.trim().is_empty() {
                me.store.update_text(&id, &text);
                if let Some(window) = me.window.upgrade() {
                    window.set_detail_original_text(text);
                    window.set_status_text("已保存文本修改".into());
                }
                me.refresh_rows_only();
            }
        });

        let me = self.clone();
        window.on_rerun_selected(move |mode_key| {
            let id = me.current_id();
            let Some(mode) = RecognitionMode::from_key(mode_key.as_str()) else {
                return;
            };
            if id.is_empty() {
                return;
            }
            me.controller.retry_history_entry(&id, mode, false);
            if let Some(window) = me.window.upgrade() {
                window.set_status_text(
                    format!(
                        "正在用「{}」识别留存原图，完成后自动复制并更新本条…",
                        mode.label()
                    )
                    .into(),
                );
            }
        });

        let me = self.clone();
        window.on_clear_unpinned(move || {
            let removed = me.store.clear_unpinned();
            me.refresh_list(None);
            if let Some(window) = me.window.upgrade() {
                window.set_status_text(format!("已清除 {removed} 条未收藏记录").into());
            }
        });

        let me = self.clone();
        window.on_clear_all(move || {
            me.store.clear_all();
            me.refresh_list(None);
            if let Some(window) = me.window.upgrade() {
                window.set_status_text("已清空全部历史记录".into());
            }
        });

        let me = self.clone();
        window.on_toggle_pause(move || {
            let snapshot = update_settings(&me.settings, |value| {
                value.history_paused = !value.history_paused;
            });
            let _ = snapshot.save();
            if let Some(window) = me.window.upgrade() {
                window.set_paused(snapshot.history_paused);
                window.set_status_text(
                    if snapshot.history_paused {
                        "已暂停记录新的历史条目"
                    } else {
                        "已恢复自动记录"
                    }
                    .into(),
                );
            }
        });
    }

    pub fn open_or_toggle(&self) {
        if let Some(window) = self.window.upgrade() {
            if window.window().is_visible() {
                let _ = window.hide();
                return;
            }
        }
        self.open();
    }

    pub fn open(&self) {
        let target = paste::external_foreground_window();
        if let Ok(mut state) = self.state.lock() {
            state.target_window = target;
        }
        self.refresh_list(Some("__first__"));
        if let Some(window) = self.window.upgrade() {
            let paused = self
                .settings
                .read()
                .map(|s| s.history_paused)
                .unwrap_or(false);
            window.set_paused(paused);
            window.set_status_text("".into());
            let _ = window.show();
            window.window().set_minimized(false);
            schedule_fit_window_to_work_area(HISTORY_WINDOW_TITLE);
            self.refresh_list(Some("__first__"));
            window.set_nav_focus_pulse(window.get_nav_focus_pulse() + 1);
        }
    }

    pub fn refresh_if_visible(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window.window().is_visible() {
            let current = self.current_id();
            self.refresh_list(Some(&current));
            let paused = self
                .settings
                .read()
                .map(|s| s.history_paused)
                .unwrap_or(false);
            window.set_paused(paused);
        }
    }

    fn current_id(&self) -> String {
        self.state
            .lock()
            .map(|s| s.selected_id.clone())
            .unwrap_or_default()
    }

    fn refresh_rows_only(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let items = self.filtered_items(&window);
        let count = self.store.count_all();
        let rows: Vec<HistoryRow> = items.iter().map(make_history_row).collect();
        window.set_rows(ModelRc::new(VecModel::from(rows)));
        window.set_count_label(format!("显示 {} 条 · 共留存 {} 条", items.len(), count).into());
    }

    fn filtered_items(&self, window: &HistoryWindow) -> Vec<crate::history::HistoryItem> {
        self.store.list_filtered(
            &window.get_query(),
            HistoryFilter::from_index(window.get_filter_index()),
        )
    }

    fn refresh_list(&self, preferred_id: Option<&str>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let items = self.filtered_items(&window);
        let count = self.store.count_all();
        let mut next_selected_id = preferred_id.unwrap_or("").to_string();
        if next_selected_id == "__next__" {
            next_selected_id = items.get(1).map(|i| i.id.clone()).unwrap_or_default();
        } else if next_selected_id == "__first__" {
            next_selected_id = items.first().map(|i| i.id.clone()).unwrap_or_default();
        } else if !next_selected_id.is_empty() && !items.iter().any(|i| i.id == next_selected_id) {
            next_selected_id = items.first().map(|i| i.id.clone()).unwrap_or_default();
        }
        if preferred_id.is_none() {
            let previous = self.current_id();
            if !previous.is_empty() && items.iter().any(|i| i.id == previous) {
                next_selected_id = previous;
            }
        }

        let index = items
            .iter()
            .position(|item| item.id == next_selected_id)
            .map(|i| i as i32)
            .unwrap_or(-1);
        if let Ok(mut state) = self.state.lock() {
            state.selected_id = next_selected_id.clone();
        }
        let rows: Vec<HistoryRow> = items.iter().map(make_history_row).collect();
        window.set_rows(ModelRc::new(VecModel::from(rows)));
        window.set_count_label(format!("显示 {} 条 · 共留存 {} 条", items.len(), count).into());
        window.set_selected_index(index);
        self.load_detail_by_id(&next_selected_id);
    }

    fn load_detail_for_index(&self, index: i32, force_reload_text: bool) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let items = self.filtered_items(&window);
        let Some(item) = (index >= 0).then(|| items.get(index as usize)).flatten() else {
            if let Ok(mut state) = self.state.lock() {
                state.selected_id.clear();
            }
            window.set_selected_id("".into());
            window.set_detail_text("".into());
            window.set_detail_original_text("".into());
            window.set_selected_has_table(false);
            window.set_selected_has_formula(false);
            return;
        };
        if let Ok(mut state) = self.state.lock() {
            state.selected_id = item.id.clone();
        }
        window.set_selected_index(index);
        self.apply_detail(&window, item, force_reload_text);
    }

    fn load_detail_by_id(&self, id: &str) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if id.is_empty() {
            window.set_selected_id("".into());
            window.set_detail_text("".into());
            window.set_detail_original_text("".into());
            window.set_selected_has_image(false);
            window.set_selected_can_rerun(false);
            window.set_selected_image(Image::default());
            window.set_selected_meta("".into());
            return;
        }
        let items = self.filtered_items(&window);
        if let Some(item) = items.iter().find(|i| i.id == id) {
            self.apply_detail(&window, item, false);
        }
    }

    fn apply_detail(
        &self,
        window: &HistoryWindow,
        item: &crate::history::HistoryItem,
        force_reload_text: bool,
    ) {
        let same_item = window.get_selected_id().as_str() == item.id.as_str();
        window.set_selected_id(item.id.clone().into());
        let dirty = window.get_detail_text() != window.get_detail_original_text();
        if force_reload_text || !same_item || !dirty {
            window.set_detail_text(item.text.clone().into());
            window.set_detail_original_text(item.text.clone().into());
        }
        window.set_selected_pinned(item.pinned);
        window.set_selected_mode_key(item.mode_key.clone().into());
        let has_table = item
            .table_html
            .as_ref()
            .is_some_and(|fragment| !fragment.trim().is_empty())
            || table_payload_from_text(&item.text).is_some();
        window.set_selected_has_table(has_table);
        window.set_selected_has_formula(
            item.mode_key == "formula" || text_contains_latex(&item.text),
        );
        let has_image = item
            .image_path
            .as_ref()
            .is_some_and(|p| std::path::Path::new(p).is_file());
        window.set_selected_has_image(has_image);
        window.set_selected_can_rerun(has_image);
        window.set_selected_meta(
            format!(
                "{} · {} · {}",
                item.mode_label,
                item.engine,
                relative_time_label(item.created_at, now_millis())
            )
            .into(),
        );
        if has_image {
            if let Some(path) = item.image_path.as_deref() {
                window.set_selected_image(load_preview_image(path));
            }
        } else {
            window.set_selected_image(Image::default());
        }
    }

    fn copy_current(&self, and_paste: bool) {
        let id = self.current_id();
        if id.is_empty() {
            return;
        }
        if self
            .window
            .upgrade()
            .is_some_and(|w| w.get_selected_has_table())
        {
            self.copy_table_current(and_paste);
            return;
        }
        let text = self
            .window
            .upgrade()
            .map(|w| w.get_detail_text().to_string())
            .filter(|t| !t.trim().is_empty())
            .or_else(|| self.store.get(&id).map(|item| item.text));
        let Some(text) = text else {
            return;
        };
        let table_payload =
            table_payload_for_copy(&text, self.current_table_html(&text).as_deref());
        let paste_result = match &table_payload {
            Some(payload) => paste::set_clipboard_table(&payload.html_fragment, &payload.tsv),
            None => paste::set_clipboard_text(&text),
        };
        if let Err(error) = paste_result {
            if let Some(window) = self.window.upgrade() {
                window.set_status_text(error.into());
            }
            return;
        }
        if !and_paste {
            if let Some(window) = self.window.upgrade() {
                window.set_status_text("已复制到剪贴板".into());
            }
            return;
        }
        self.paste_text_into_target(
            &text,
            table_payload.as_ref().map(|p| p.html_fragment.as_str()),
        );
    }

    fn paste_text_into_target(&self, _text: &str, table_html_fragment: Option<&str>) {
        let target = self
            .state
            .lock()
            .ok()
            .and_then(|s| s.target_window)
            .filter(|hwnd| paste::is_window_alive(*hwnd));
        if let Some(window) = self.window.upgrade() {
            let _ = window.hide();
        }
        let weak = self.window.clone();
        let is_table = table_html_fragment.is_some();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            let attempt = paste::paste_into_target(target);
            let message = match attempt {
                PasteAttempt::Sent if is_table => "表格已粘贴到原窗口",
                PasteAttempt::Sent => "已粘贴到原窗口",
                PasteAttempt::NoTargetWindow | PasteAttempt::TargetNotForeground => {
                    "已复制到剪贴板（原窗口已不可用，请手动粘贴）"
                }
            };
            let _ = weak.upgrade_in_event_loop(move |window| {
                window.set_status_text(message.into());
            });
        });
    }

    fn current_table_html(&self, text: &str) -> Option<String> {
        let id = self.current_id();
        if let Some(stored) = self
            .store
            .get(&id)
            .and_then(|item| item.table_html)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(stored);
        }
        table_payload_from_text(text).map(|p| p.html_fragment)
    }

    fn copy_table_current(&self, and_paste: bool) {
        let text = self.current_text_for_copy();
        if text.is_empty() {
            return;
        }
        let dirty = self
            .window
            .upgrade()
            .is_some_and(|w| w.get_detail_text() != w.get_detail_original_text());
        let stored_html = if dirty {
            None
        } else {
            self.current_table_html(&text)
        };
        let payload =
            table_payload_for_copy(&text, stored_html.as_deref()).unwrap_or(TablePayload {
                html_fragment: String::new(),
                tsv: text.clone(),
            });
        match paste::set_clipboard_table(&payload.html_fragment, &payload.tsv) {
            Ok(()) => {
                if !and_paste {
                    if let Some(window) = self.window.upgrade() {
                        window.set_status_text(
                            "已复制为表格（保留边框与合并格），在 Excel / Word 中 Ctrl+V 即可"
                                .into(),
                        );
                    }
                    return;
                }
                self.paste_text_into_target(&text, Some(&payload.html_fragment));
            }
            Err(error) => {
                if let Some(window) = self.window.upgrade() {
                    window.set_status_text(format!("表格复制失败：{error}").into());
                }
            }
        }
    }

    fn current_text_for_copy(&self) -> String {
        let id = self.current_id();
        self.window
            .upgrade()
            .map(|w| w.get_detail_text().to_string())
            .filter(|t| !t.trim().is_empty())
            .or_else(|| self.store.get(&id).map(|item| item.text))
            .unwrap_or_default()
    }

    fn copy_formula_variant(&self, latex: bool) {
        let text = self.current_text_for_copy();
        if text.trim().is_empty() {
            return;
        }
        let converted = if latex {
            to_clean_latex(&text)
        } else {
            to_typst_math(&text)
        };
        match paste::set_clipboard_text(&converted) {
            Ok(()) => {
                if let Some(window) = self.window.upgrade() {
                    window.set_status_text(
                        if latex {
                            "已复制 LaTeX 公式（不含 $$），可粘贴到 Word 公式框（Alt+=）"
                        } else {
                            "已复制 Typst 公式（$ ... $），可粘贴到 Typst 文档"
                        }
                        .into(),
                    );
                }
            }
            Err(error) => {
                if let Some(window) = self.window.upgrade() {
                    window.set_status_text(format!("复制失败：{error}").into());
                }
            }
        }
    }
}

fn make_history_row(item: &crate::history::HistoryItem) -> HistoryRow {
    HistoryRow {
        id: item.id.clone().into(),
        preview: preview_text(&item.text).into(),
        mode_label: item.mode_label.clone().into(),
        time_label: relative_time_label(item.created_at, now_millis()).into(),
        pinned: item.pinned,
        is_ocr: item.is_ocr,
        has_image: item.image_path.is_some(),
    }
}

fn preview_text(text: &str) -> String {
    let preview_lines = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| {
            // Skip markdown table separator rows like |---|---|
            !(line.contains('-')
                && line
                    .trim_matches(|c: char| c == '|' || c == '-' || c == ':' || c.is_whitespace())
                    .is_empty())
        })
        .take(2)
        .map(|line| {
            if line.starts_with('|') {
                line.trim_matches('|')
                    .split('|')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join("  ·  ")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>();
    let source = if preview_lines.is_empty() {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    } else {
        preview_lines.join("  ·  ")
    };
    let flattened = source.split_whitespace().collect::<Vec<_>>().join(" ");
    if flattened.chars().count() > 82 {
        let truncated: String = flattened.chars().take(82).collect();
        format!("{truncated}…")
    } else {
        flattened
    }
}

fn load_preview_image(path: &str) -> Image {
    let Ok(image) = image::open(path) else {
        return Image::default();
    };
    let thumbnail = image.thumbnail(1000, 1000).to_rgba8();
    let (width, height) = thumbnail.dimensions();
    let buffer =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(thumbnail.as_raw(), width, height);
    Image::from_rgba8(buffer)
}
