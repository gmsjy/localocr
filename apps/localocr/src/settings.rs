use std::fs;
use std::path::PathBuf;

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use serde::{Deserialize, Serialize};

pub const HOTKEY_LABELS: [&str; 3] = ["Ctrl + Alt + O", "Ctrl + Shift + O", "Alt + Shift + O"];
pub const IDLE_OPTIONS: [u64; 5] = [30, 60, 90, 180, 300];
pub const THREAD_OPTIONS: [u32; 4] = [0, 4, 6, 8];
pub const GPU_LAYER_OPTIONS: [i32; 2] = [0, 99];
pub const EXPORT_OPTIONS: [&str; 4] = ["auto", "md", "html", "txt"];
const SETTINGS_VERSION: u8 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub settings_version: u8,
    pub hotkey_preset: u8,
    pub worker_idle_seconds: u64,
    pub launch_at_startup: bool,
    pub start_minimized: bool,
    pub quiet_feedback: bool,
    pub vlm_threads: u32,
    pub gpu_layers: i32,
    pub default_export: String,
    pub screenshot_quick_return: bool,
    pub text_quick_copy: bool,
    pub text_quick_setup_done: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            settings_version: SETTINGS_VERSION,
            hotkey_preset: 0,
            worker_idle_seconds: 180,
            launch_at_startup: true,
            start_minimized: true,
            quiet_feedback: true,
            vlm_threads: 0,
            gpu_layers: 0,
            default_export: "auto".to_string(),
            screenshot_quick_return: true,
            text_quick_copy: true,
            text_quick_setup_done: false,
        }
    }
}

impl AppSettings {
    pub fn load() -> Self {
        let mut migrated = false;
        let mut settings = config_path()
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|content| {
                let parsed = toml::from_str::<Self>(&content).ok()?;
                let table = toml::from_str::<toml::Table>(&content).ok()?;
                if table.contains_key("settings_version") {
                    Some(parsed)
                } else {
                    let mut settings = parsed;
                    let has_daily_preferences = table.contains_key("launch_at_startup")
                        || table.contains_key("quiet_feedback");
                    if has_daily_preferences {
                        settings.settings_version = SETTINGS_VERSION;
                    } else {
                        settings.migrate_legacy_defaults();
                    }
                    migrated = true;
                    Some(settings)
                }
            })
            .unwrap_or_default();
        if migrated {
            settings.normalize();
            let _ = settings.save();
        }
        if let Some(value) = env_u64("LOCALOCR_WORKER_IDLE_SECONDS") {
            settings.worker_idle_seconds = value;
        }
        if let Some(value) = env_u32("LOCALOCR_VLM_THREADS") {
            settings.vlm_threads = value;
        }
        if let Some(value) = env_i32("LOCALOCR_VLM_GPU_LAYERS") {
            settings.gpu_layers = value;
        }
        settings.normalize();
        settings
    }

    fn migrate_legacy_defaults(&mut self) {
        if self.worker_idle_seconds == 90 {
            self.worker_idle_seconds = 180;
        }
        self.settings_version = SETTINGS_VERSION;
    }

    pub fn normalize(&mut self) {
        self.hotkey_preset = self.hotkey_preset.min(HOTKEY_LABELS.len() as u8 - 1);
        self.worker_idle_seconds = IDLE_OPTIONS
            .iter()
            .copied()
            .min_by_key(|value| value.abs_diff(self.worker_idle_seconds))
            .unwrap_or(180);
        self.vlm_threads = THREAD_OPTIONS
            .iter()
            .copied()
            .min_by_key(|value| value.abs_diff(self.vlm_threads))
            .unwrap_or(0);
        self.gpu_layers = if self.gpu_layers > 0 { 99 } else { 0 };
        if !EXPORT_OPTIONS.contains(&self.default_export.as_str()) {
            self.default_export = "auto".to_string();
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let path = config_path().ok_or("无法确定配置目录")?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("创建配置目录失败：{error}"))?;
        }
        let content = toml::to_string_pretty(self).map_err(|error| error.to_string())?;
        let temporary = path.with_extension("toml.tmp");
        fs::write(&temporary, content).map_err(|error| format!("写入配置失败：{error}"))?;
        fs::rename(&temporary, &path).map_err(|error| format!("提交配置失败：{error}"))
    }

    pub fn hotkey_index(&self) -> i32 {
        i32::from(self.hotkey_preset)
    }

    pub fn idle_index(&self) -> i32 {
        option_index(&IDLE_OPTIONS, self.worker_idle_seconds)
    }

    pub fn threads_index(&self) -> i32 {
        option_index(&THREAD_OPTIONS, self.vlm_threads)
    }

    pub fn gpu_index(&self) -> i32 {
        option_index(&GPU_LAYER_OPTIONS, self.gpu_layers)
    }

    pub fn export_index(&self) -> i32 {
        EXPORT_OPTIONS
            .iter()
            .position(|value| *value == self.default_export)
            .unwrap_or(0) as i32
    }

    pub fn export_extension(&self) -> Option<&'static str> {
        match self.default_export.as_str() {
            "md" => Some("md"),
            "html" => Some("html"),
            "txt" => Some("txt"),
            _ => None,
        }
    }

    pub fn quick_return_index(&self) -> i32 {
        if self.screenshot_quick_return { 0 } else { 1 }
    }

    pub fn text_quick_copy_index(&self) -> i32 {
        if self.text_quick_copy { 0 } else { 1 }
    }

    pub fn launch_at_startup_index(&self) -> i32 {
        if self.launch_at_startup { 0 } else { 1 }
    }

    pub fn start_minimized_index(&self) -> i32 {
        if self.start_minimized { 0 } else { 1 }
    }

    pub fn quiet_feedback_index(&self) -> i32 {
        if self.quiet_feedback { 0 } else { 1 }
    }
}

pub fn hotkey_spec(index: u8) -> (Modifiers, Code) {
    match index {
        1 => (Modifiers::CONTROL | Modifiers::SHIFT, Code::KeyO),
        2 => (Modifiers::ALT | Modifiers::SHIFT, Code::KeyO),
        _ => (Modifiers::CONTROL | Modifiers::ALT, Code::KeyO),
    }
}

pub fn hotkey(index: u8) -> HotKey {
    let (modifiers, code) = hotkey_spec(index);
    HotKey::new(Some(modifiers), code)
}

fn option_index<T: Copy + Eq>(options: &[T], value: T) -> i32 {
    options
        .iter()
        .position(|option| *option == value)
        .unwrap_or(0) as i32
}

fn config_path() -> Option<PathBuf> {
    if cfg!(windows) {
        if let Some(base) = std::env::var_os("APPDATA") {
            return Some(PathBuf::from(base).join("LocalOCR").join("config.toml"));
        }
    }
    if let Some(base) = std::env::var_os("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(base).join("localocr").join("config.toml"));
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join(".config").join("localocr").join("config.toml"))
}

fn env_u64(key: &str) -> Option<u64> {
    std::env::var(key).ok()?.parse().ok()
}

fn env_u32(key: &str) -> Option<u32> {
    std::env::var(key).ok()?.parse().ok()
}

fn env_i32(key: &str) -> Option<i32> {
    std::env::var(key).ok()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::{AppSettings, hotkey_spec};

    #[test]
    fn defaults_and_toml_round_trip_are_stable() {
        let settings = AppSettings::default();
        let encoded = toml::to_string_pretty(&settings).unwrap();
        let decoded = toml::from_str::<AppSettings>(&encoded).unwrap();
        assert_eq!(decoded, settings);
        assert_eq!(settings.export_extension(), None);
        let legacy = toml::from_str::<AppSettings>("hotkey_preset = 1").unwrap();
        assert!(legacy.screenshot_quick_return);
        assert!(legacy.text_quick_copy);
        assert!(legacy.launch_at_startup);
        assert!(legacy.start_minimized);
        assert!(legacy.quiet_feedback);
        assert_eq!(legacy.worker_idle_seconds, 180);
    }

    #[test]
    fn normalizes_values_to_supported_presets() {
        let mut settings = AppSettings {
            settings_version: 0,
            hotkey_preset: 9,
            worker_idle_seconds: 75,
            vlm_threads: 5,
            gpu_layers: 30,
            default_export: "pdf".to_string(),
            screenshot_quick_return: false,
            ..AppSettings::default()
        };
        settings.normalize();
        assert_eq!(settings.hotkey_preset, 2);
        assert_eq!(settings.worker_idle_seconds, 60);
        assert_eq!(settings.vlm_threads, 4);
        assert_eq!(settings.gpu_layers, 99);
        assert_eq!(settings.default_export, "auto");
        assert!(!settings.screenshot_quick_return);
        assert_ne!(hotkey_spec(0), hotkey_spec(1));
    }

    #[test]
    fn legacy_idle_default_is_migrated_to_daily_responsiveness() {
        let mut settings = AppSettings {
            worker_idle_seconds: 90,
            ..AppSettings::default()
        };
        settings.migrate_legacy_defaults();
        assert_eq!(settings.worker_idle_seconds, 180);
        assert_eq!(settings.settings_version, 1);

        let mut explicit = AppSettings {
            worker_idle_seconds: 60,
            ..AppSettings::default()
        };
        explicit.migrate_legacy_defaults();
        assert_eq!(explicit.worker_idle_seconds, 60);
    }
}
