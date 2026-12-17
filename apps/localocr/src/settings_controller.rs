use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;

use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use localocr_core::RuntimeManager;
use slint::{ComponentHandle, Weak};

use crate::autostart;
use crate::settings::{
    AppSettings, EXPORT_OPTIONS, GPU_LAYER_OPTIONS, IDLE_OPTIONS, THREAD_OPTIONS, hotkey,
};
use crate::worker_process::{WorkerHandle, WorkerTuning};
use crate::{AppWindow, SettingsWindow};

pub struct HotkeyController {
    manager: Mutex<Option<GlobalHotKeyManager>>,
    active_id: Arc<AtomicU32>,
    current_preset: AtomicU8,
}

impl HotkeyController {
    pub fn new(ui: Weak<AppWindow>) -> Self {
        let active_id = Arc::new(AtomicU32::new(0));
        let listener_id = Arc::clone(&active_id);
        let _ = thread::Builder::new()
            .name("localocr-hotkey".to_string())
            .spawn(move || {
                let receiver = GlobalHotKeyEvent::receiver();
                while let Ok(event) = receiver.recv() {
                    if event.state == HotKeyState::Pressed
                        && listener_id.load(Ordering::Acquire) == event.id
                        && ui
                            .upgrade_in_event_loop(|ui| ui.invoke_capture_requested())
                            .is_err()
                    {
                        break;
                    }
                }
            });
        Self {
            manager: Mutex::new(None),
            active_id,
            current_preset: AtomicU8::new(0),
        }
    }

    pub fn apply(&self, preset: u8) -> Result<(), String> {
        let previous = self.current_preset.load(Ordering::Acquire);
        let candidate = hotkey(preset);
        let candidate_id = candidate.id();
        let mut manager = self
            .manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.active_id.store(0, Ordering::Release);
        *manager = None;
        let next = GlobalHotKeyManager::new().map_err(|error| error.to_string())?;
        if let Err(error) = next.register(candidate) {
            if let Ok(restored) = GlobalHotKeyManager::new() {
                let previous_hotkey = hotkey(previous);
                if restored.register(previous_hotkey).is_ok() {
                    self.active_id
                        .store(previous_hotkey.id(), Ordering::Release);
                    *manager = Some(restored);
                }
            }
            return Err(error.to_string());
        }
        *manager = Some(next);
        self.active_id.store(candidate_id, Ordering::Release);
        self.current_preset.store(preset, Ordering::Release);
        Ok(())
    }
}

#[derive(Clone)]
pub struct SettingsController {
    ui: Weak<SettingsWindow>,
    settings: Arc<RwLock<AppSettings>>,
    worker: WorkerHandle,
    hotkeys: Arc<HotkeyController>,
    runtimes_dir: PathBuf,
}

impl SettingsController {
    pub fn new(
        ui: Weak<SettingsWindow>,
        settings: Arc<RwLock<AppSettings>>,
        worker: WorkerHandle,
        hotkeys: Arc<HotkeyController>,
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
                let _ = window.hide();
            }
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        let worker = self.worker.clone();
        let hotkeys = Arc::clone(&self.hotkeys);
        window.on_hotkey_selected(move |index| {
            let next = index.clamp(0, 2) as u8;
            let Some(window) = ui.upgrade() else {
                return;
            };
            if let Err(error) = hotkeys.apply(next) {
                let snapshot = settings
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                sync_window(&window, &snapshot);
                window.set_status_text(format!("快捷键注册失败：{error}").into());
                return;
            }
            let snapshot = update_settings(&settings, |value| value.hotkey_preset = next);
            sync_window(&window, &snapshot);
            window.set_status_text(saved_message(&snapshot).into());
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        let worker_for_idle = worker.clone();
        window.on_idle_selected(move |index| {
            let seconds = IDLE_OPTIONS[index.clamp(0, IDLE_OPTIONS.len() as i32 - 1) as usize];
            let snapshot = update_settings(&settings, |value| {
                value.worker_idle_seconds = seconds;
            });
            worker_for_idle.update_runtime(worker_tuning(&snapshot));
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
        let worker_for_threads = worker.clone();
        window.on_threads_selected(move |index| {
            let threads = THREAD_OPTIONS[index.clamp(0, THREAD_OPTIONS.len() as i32 - 1) as usize];
            let snapshot = update_settings(&settings, |value| value.vlm_threads = threads);
            worker_for_threads.update_runtime(worker_tuning(&snapshot));
            finish_update(ui.upgrade(), &snapshot);
        });

        let ui = self.ui.clone();
        let settings = Arc::clone(&self.settings);
        let worker_for_gpu = worker;
        let runtimes_dir = self.runtimes_dir.clone();
        window.on_gpu_selected(move |index| {
            let layers =
                GPU_LAYER_OPTIONS[index.clamp(0, GPU_LAYER_OPTIONS.len() as i32 - 1) as usize];
            let snapshot = update_settings(&settings, |value| value.gpu_layers = layers);
            worker_for_gpu.update_runtime(worker_tuning(&snapshot));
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
        Ok(()) => "设置已保存，下次启动继续生效".to_string(),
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
    window.set_hotkey_index(settings.hotkey_index());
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
