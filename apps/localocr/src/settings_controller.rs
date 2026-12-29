use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use localocr_core::RuntimeManager;
use slint::{ComponentHandle, Weak};

use crate::SettingsWindow;
use crate::autostart;
use crate::hotkey::{HotkeyService, canonical_hotkey};
use crate::settings::{
    AppSettings, EXPORT_OPTIONS, GPU_LAYER_OPTIONS, HISTORY_LIMIT_OPTIONS, IDLE_OPTIONS,
    THREAD_OPTIONS,
};
use crate::worker_process::{WorkerHandle, WorkerTuning};

#[derive(Clone)]
pub struct SettingsController {
    ui: Weak<SettingsWindow>,
    settings: Arc<RwLock<AppSettings>>,
    worker: WorkerHandle,
    hotkeys: Arc<HotkeyService>,
    runtimes_dir: PathBuf,
}

impl SettingsController {
    pub fn new(
        ui: Weak<SettingsWindow>,
        settings: Arc<RwLock<AppSettings>>,
        worker: WorkerHandle,
        hotkeys: Arc<HotkeyService>,
        runtimes_dir: PathBuf,
    ) -> Self {
        Self {
            ui,
            settings,
            worker,
            hotkeys,
            runtimes_dir,
        }
    }

    pub fn refresh(&self, window: &SettingsWindow) {
        let settings = self
            .settings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        sync_window(window, &settings);
    }

    pub fn wire(&self, window: &SettingsWindow) {
        let ui_for_close = self.ui.clone();
        window.on_close_requested(move || {
            if let Some(window) = ui_for_close.upgrade() {
                window.set_listening_slot(-1);
                let _ = window.hide();
            }
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        let hotkeys = Arc::clone(&self.hotkeys);
        window.on_shortcut_recorded(move |slot, combo| {
            let Some(window) = ui.upgrade() else {
                return;
            };
            let current = settings
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let mut triple = [
                current.quick_hotkey.clone(),
                current.engine_hotkey.clone(),
                current.history_hotkey.clone(),
            ];
            let candidate = match canonical_hotkey(combo.as_str()) {
                Ok(value) => value,
                Err(error) => {
                    sync_window(&window, &current);
                    window.set_status_text(error.into());
                    return;
                }
            };
            let idx = (slot as usize).min(2);
            triple[idx] = candidate;
            match hotkeys.apply(&triple[0], &triple[1], &triple[2]) {
                Ok(labels) => {
                    let snapshot = update_settings(&settings, |value| {
                        value.quick_hotkey = labels[0].clone();
                        value.engine_hotkey = labels[1].clone();
                        value.history_hotkey = labels[2].clone();
                        value.hotkey_preset = 0;
                    });
                    sync_window(&window, &snapshot);
                    window.set_status_text(saved_message(&snapshot).into());
                }
                Err(error) => {
                    sync_window(&window, &current);
                    window.set_status_text(format!("快捷键修改失败：{error}").into());
                }
            }
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        window.on_default_engine_selected(move |index| {
            let modes = ["text", "auto", "formula", "table", "handwriting"];
            let mode = modes[index.clamp(0, 4) as usize];
            let snapshot = update_settings(&settings, |value| {
                value.default_engine_mode = mode.to_string();
            });
            finish_update(ui.upgrade(), &snapshot);
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        window.on_auto_copy_selected(move |index| {
            let enabled = index == 0;
            let snapshot = update_settings(&settings, |value| value.auto_copy_results = enabled);
            finish_update(ui.upgrade(), &snapshot);
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        window.on_auto_paste_selected(move |index| {
            let enabled = index == 0;
            let snapshot = update_settings(&settings, |value| {
                value.auto_paste_results = enabled;
                if enabled {
                    value.auto_copy_results = true;
                }
            });
            finish_update(ui.upgrade(), &snapshot);
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        window.on_record_clipboard_selected(move |index| {
            let enabled = index == 0;
            let snapshot =
                update_settings(&settings, |value| value.record_clipboard_text = enabled);
            finish_update_with_note(
                ui.upgrade(),
                &snapshot,
                enabled.then_some("；现在外部复制的文字也会进入历史"),
            );
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        window.on_history_limit_selected(move |index| {
            let limit = HISTORY_LIMIT_OPTIONS
                [index.clamp(0, HISTORY_LIMIT_OPTIONS.len() as i32 - 1) as usize];
            let snapshot = update_settings(&settings, |value| value.history_limit = limit);
            finish_update(ui.upgrade(), &snapshot);
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        let worker = self.worker.clone();
        window.on_idle_selected(move |index| {
            let seconds = IDLE_OPTIONS[index.clamp(0, IDLE_OPTIONS.len() as i32 - 1) as usize];
            let snapshot = update_settings(&settings, |value| {
                value.worker_idle_seconds = seconds;
            });
            worker.update_runtime(worker_tuning(&snapshot));
            finish_update(ui.upgrade(), &snapshot);
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        window.on_launch_startup_selected(move |index| {
            let enabled = index == 0;
            if let Err(error) = autostart::apply(enabled) {
                if let Some(window) = ui.upgrade() {
                    let snapshot = settings
                        .read()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone();
                    sync_window(&window, &snapshot);
                    window.set_status_text(format!("开机启动设置失败：{error}").into());
                }
                return;
            }
            let snapshot = update_settings(&settings, |value| value.launch_at_startup = enabled);
            finish_update(ui.upgrade(), &snapshot);
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        window.on_start_minimized_selected(move |index| {
            let enabled = index == 0;
            let snapshot = update_settings(&settings, |value| value.start_minimized = enabled);
            finish_update(ui.upgrade(), &snapshot);
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        window.on_quiet_feedback_selected(move |index| {
            let enabled = index == 0;
            let snapshot = update_settings(&settings, |value| value.quiet_feedback = enabled);
            finish_update(ui.upgrade(), &snapshot);
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        let worker = self.worker.clone();
        window.on_threads_selected(move |index| {
            let threads = THREAD_OPTIONS[index.clamp(0, THREAD_OPTIONS.len() as i32 - 1) as usize];
            let snapshot = update_settings(&settings, |value| value.vlm_threads = threads);
            worker.update_runtime(worker_tuning(&snapshot));
            finish_update(ui.upgrade(), &snapshot);
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        let worker = self.worker.clone();
        let runtimes_dir = self.runtimes_dir.clone();
        window.on_gpu_selected(move |index| {
            let layers =
                GPU_LAYER_OPTIONS[index.clamp(0, GPU_LAYER_OPTIONS.len() as i32 - 1) as usize];
            let snapshot = update_settings(&settings, |value| value.gpu_layers = layers);
            worker.update_runtime(worker_tuning(&snapshot));
            let warning = (layers > 0 && !vulkan_runtime_available(&runtimes_dir))
                .then_some("；未检测到 Vulkan 运行时，实际会回退到 CPU");
            finish_update_with_note(ui.upgrade(), &snapshot, warning);
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        window.on_export_selected(move |index| {
            let format = EXPORT_OPTIONS[index.clamp(0, EXPORT_OPTIONS.len() as i32 - 1) as usize];
            let snapshot = update_settings(&settings, |value| {
                value.default_export = format.to_string();
            });
            finish_update(ui.upgrade(), &snapshot);
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        window.on_quick_return_selected(move |index| {
            let enabled = index.clamp(0, 1) == 0;
            let snapshot = update_settings(&settings, |value| {
                value.screenshot_quick_return = enabled;
            });
            finish_update(ui.upgrade(), &snapshot);
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        window.on_text_quick_copy_selected(move |index| {
            let enabled = index.clamp(0, 1) == 0;
            let snapshot = update_settings(&settings, |value| {
                value.text_quick_copy = enabled;
            });
            finish_update(ui.upgrade(), &snapshot);
        });
    }
}

pub(crate) fn update_settings<F>(settings: &Arc<RwLock<AppSettings>>, update: F) -> AppSettings
where
    F: FnOnce(&mut AppSettings),
{
    let mut guard = settings
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    update(&mut guard);
    guard.normalize();
    guard.clone()
}

fn worker_tuning(settings: &AppSettings) -> WorkerTuning {
    WorkerTuning {
        idle_seconds: settings.worker_idle_seconds,
        vlm_threads: settings.vlm_threads,
        gpu_layers: settings.gpu_layers,
    }
}

fn saved_message(settings: &AppSettings) -> String {
    match settings.save() {
        Ok(()) => "设置已保存并立即生效".to_string(),
        Err(error) => format!("设置已应用，但保存失败：{error}"),
    }
}

fn finish_update(window: Option<SettingsWindow>, settings: &AppSettings) {
    finish_update_with_note(window, settings, None);
}

fn finish_update_with_note(
    window: Option<SettingsWindow>,
    settings: &AppSettings,
    note: Option<&str>,
) {
    if let Some(window) = window {
        sync_window(&window, settings);
        let mut message = saved_message(settings);
        if let Some(note) = note {
            message.push_str(note);
        }
        window.set_status_text(message.into());
    }
}

fn vulkan_runtime_available(runtimes_dir: &Path) -> bool {
    if std::env::var_os("LOCALOCR_LLAMA_SERVER").is_some() {
        return true;
    }
    RuntimeManager::new(runtimes_dir)
        .ok()
        .and_then(|manager| manager.installed_runtime("llama-cpp-vulkan"))
        .is_some()
}

fn sync_window(window: &SettingsWindow, settings: &AppSettings) {
    window.set_quick_hotkey_text(settings.quick_hotkey.clone().into());
    window.set_engine_hotkey_text(settings.engine_hotkey.clone().into());
    window.set_history_hotkey_text(settings.history_hotkey.clone().into());
    window.set_listening_slot(-1);
    window.set_default_engine_index(match settings.default_engine_mode.as_str() {
        "text" => 0,
        "formula" => 2,
        "table" => 3,
        "handwriting" => 4,
        _ => 1,
    });
    window.set_auto_copy_index(if settings.auto_copy_results { 0 } else { 1 });
    window.set_auto_paste_index(if settings.auto_paste_results { 0 } else { 1 });
    window.set_record_clipboard_index(if settings.record_clipboard_text { 0 } else { 1 });
    window.set_history_limit_index(
        HISTORY_LIMIT_OPTIONS
            .iter()
            .position(|v| *v == settings.history_limit)
            .unwrap_or(2) as i32,
    );
    window.set_idle_index(settings.idle_index());
    window.set_threads_index(settings.threads_index());
    window.set_gpu_index(settings.gpu_index());
    window.set_export_index(settings.export_index());
    window.set_quick_return_index(settings.quick_return_index());
    window.set_text_quick_copy_index(settings.text_quick_copy_index());
    window.set_launch_startup_index(settings.launch_at_startup_index());
    window.set_start_minimized_index(settings.start_minimized_index());
    window.set_quiet_feedback_index(settings.quiet_feedback_index());
}
