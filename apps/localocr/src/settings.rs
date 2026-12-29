use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::hotkey::{
    DEFAULT_ENGINE_HOTKEY, DEFAULT_HISTORY_HOTKEY, DEFAULT_QUICK_HOTKEY, canonical_hotkey,
};

pub const HOTKEY_LABELS: [&str; 3] = ["Ctrl + Alt + O", "Ctrl + Shift + O", "Alt + Shift + O"];
pub const IDLE_OPTIONS: [u64; 5] = [30, 60, 90, 180, 300];
pub const THREAD_OPTIONS: [u32; 4] = [0, 4, 6, 8];
pub const GPU_LAYER_OPTIONS: [i32; 3] = [0, 20, 99];
pub const EXPORT_OPTIONS: [&str; 4] = ["auto", "md", "html", "txt"];
pub const HISTORY_LIMIT_OPTIONS: [u32; 4] = [50, 100, 200, 500];
const SETTINGS_VERSION: u8 = 2;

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
    #[serde(default)]
    pub quick_hotkey: String,
    #[serde(default = "default_engine_hotkey")]
    pub engine_hotkey: String,
    #[serde(default = "default_history_hotkey")]
    pub history_hotkey: String,
    #[serde(default = "default_true")]
    pub auto_copy_results: bool,
    #[serde(default)]
    pub auto_paste_results: bool,
    #[serde(default)]
    pub record_clipboard_text: bool,
    #[serde(default)]
    pub history_paused: bool,
    #[serde(default = "default_history_limit")]
    pub history_limit: u32,
    #[serde(default = "default_engine_mode")]
    pub default_engine_mode: String,
}

fn default_engine_hotkey() -> String {
    DEFAULT_ENGINE_HOTKEY.to_string()
}

fn default_history_hotkey() -> String {
    DEFAULT_HISTORY_HOTKEY.to_string()
}

fn default_true() -> bool {
    true
}

fn default_history_limit() -> u32 {
    200
}

fn default_engine_mode() -> String {
    "auto".to_string()
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            settings_version: SETTINGS_VERSION,
            hotkey_preset: 0,
            worker_idle_seconds: 180,
            launch_at_startup: false,
            start_minimized: true,
            quiet_feedback: true,
            vlm_threads: 0,
            gpu_layers: 0,
            default_export: "auto".to_string(),
            screenshot_quick_return: true,
            text_quick_copy: true,
            text_quick_setup_done: false,
            quick_hotkey: DEFAULT_QUICK_HOTKEY.to_string(),
            engine_hotkey: DEFAULT_ENGINE_HOTKEY.to_string(),
            history_hotkey: DEFAULT_HISTORY_HOTKEY.to_string(),
            auto_copy_results: true,
            auto_paste_results: false,
            record_clipboard_text: false,
            history_paused: false,
            history_limit: 200,
            default_engine_mode: default_engine_mode(),
        }
    }
}

impl AppSettings {
    pub fn load() -> Self {
        Self::load_with(|| {
            let _ = crate::autostart::remove_if_points_to_current_exe();
        })
    }

    fn load_with(clear_autostart: impl FnOnce()) -> Self {
        let mut migrated = false;
        let mut clear_silent_autostart = false;
        let mut settings = config_path()
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|content| {
                let (parsed, clear_autostart) = Self::parse_migrated(&content)?;
                clear_silent_autostart = clear_autostart;
                migrated = true;
                Some(parsed)
            })
            .unwrap_or_default();
        if migrated {
            settings.normalize();
            let _ = settings.save();
        }
        if clear_silent_autostart {
            clear_autostart();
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

    fn parse_migrated(content: &str) -> Option<(Self, bool)> {
        let mut parsed = toml::from_str::<Self>(content).ok()?;
        let table = toml::from_str::<toml::Table>(content).ok()?;
        if table.contains_key("settings_version") && parsed.settings_version >= SETTINGS_VERSION {
            return Some((parsed, false));
        }
        let clear_autostart = parsed.launch_at_startup;
        parsed.launch_at_startup = false;
        parsed.migrate_legacy_defaults();
        Some((parsed, clear_autostart))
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
        self.gpu_layers = GPU_LAYER_OPTIONS
            .iter()
            .copied()
            .min_by_key(|value| value.abs_diff(self.gpu_layers))
            .unwrap_or(0);
        if !EXPORT_OPTIONS.contains(&self.default_export.as_str()) {
            self.default_export = "auto".to_string();
        }
        self.normalize_hotkeys();
        self.history_limit = HISTORY_LIMIT_OPTIONS
            .iter()
            .copied()
            .min_by_key(|value| value.abs_diff(self.history_limit))
            .unwrap_or(200);
        if !matches!(
            self.default_engine_mode.as_str(),
            "text" | "auto" | "formula" | "table" | "handwriting"
        ) {
            self.default_engine_mode = "auto".to_string();
        }
    }

    fn normalize_hotkeys(&mut self) {
        let legacy_quick = match self.hotkey_preset {
            1 => "Ctrl+Shift+O",
            2 => "Alt+Shift+O",
            _ => DEFAULT_QUICK_HOTKEY,
        };
        let candidates = [
            (&mut self.quick_hotkey, legacy_quick),
            (&mut self.engine_hotkey, DEFAULT_ENGINE_HOTKEY),
            (&mut self.history_hotkey, DEFAULT_HISTORY_HOTKEY),
        ];
        let mut used: Vec<String> = Vec::new();
        let fallbacks = [
            DEFAULT_QUICK_HOTKEY,
            DEFAULT_ENGINE_HOTKEY,
            DEFAULT_HISTORY_HOTKEY,
            "Ctrl+Alt+Q",
            "Ctrl+Shift+H",
            "Alt+Shift+H",
        ];
        let mut result = Vec::new();
        for (slot, fallback) in candidates {
            let initial = if slot.trim().is_empty() {
                fallback
            } else {
                slot.trim()
            };
            let mut resolved = canonical_hotkey(initial).unwrap_or_else(|_| fallback.to_string());
            if used.contains(&resolved) {
                if let Some(alt) = fallbacks
                    .iter()
                    .map(|s| s.to_string())
                    .find(|candidate| !used.contains(candidate))
                {
                    resolved = alt;
                }
            }
            used.push(resolved.clone());
            result.push(resolved);
        }
        self.quick_hotkey = result[0].clone();
        self.engine_hotkey = result[1].clone();
        self.history_hotkey = result[2].clone();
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
    use super::AppSettings;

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
        assert!(!legacy.launch_at_startup);
        assert!(legacy.start_minimized);
        assert!(legacy.quiet_feedback);
        assert_eq!(legacy.worker_idle_seconds, 180);
        assert!(!settings.launch_at_startup);
        assert_eq!(settings.settings_version, 2);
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
        assert_eq!(settings.gpu_layers, 20);
        assert_eq!(settings.default_export, "auto");
        assert!(!settings.screenshot_quick_return);
        assert_ne!(settings.quick_hotkey, settings.engine_hotkey);
        assert_ne!(settings.engine_hotkey, settings.history_hotkey);
    }

    #[test]
    fn legacy_idle_default_is_migrated_to_daily_responsiveness() {
        let mut settings = AppSettings {
            worker_idle_seconds: 90,
            ..AppSettings::default()
        };
        settings.migrate_legacy_defaults();
        assert_eq!(settings.worker_idle_seconds, 180);
        assert_eq!(settings.settings_version, 2);
        assert!(!settings.launch_at_startup);

        let mut explicit = AppSettings {
            worker_idle_seconds: 60,
            ..AppSettings::default()
        };
        explicit.migrate_legacy_defaults();
        assert_eq!(explicit.worker_idle_seconds, 60);
    }

    #[test]
    fn migrates_v1_autostart_to_opt_in_and_preserves_v2_choice() {
        let (v1, clear_v1) = AppSettings::parse_migrated(
            "settings_version = 1\nlaunch_at_startup = true\nworker_idle_seconds = 60\n",
        )
        .unwrap();
        assert!(!v1.launch_at_startup);
        assert!(clear_v1);
        assert_eq!(v1.worker_idle_seconds, 60);
        assert_eq!(v1.settings_version, 2);

        let (v2, clear_v2) =
            AppSettings::parse_migrated("settings_version = 2\nlaunch_at_startup = true\n")
                .unwrap();
        assert!(v2.launch_at_startup);
        assert_eq!(v2.settings_version, 2);
        assert!(!clear_v2);

        let (legacy, clear_legacy) =
            AppSettings::parse_migrated("launch_at_startup = true\nworker_idle_seconds = 90\n")
                .unwrap();
        assert!(!legacy.launch_at_startup);
        assert!(clear_legacy);
        assert_eq!(legacy.worker_idle_seconds, 180);
        assert_eq!(legacy.settings_version, 2);
    }

    #[test]
    fn v2_without_new_fields_keeps_autostart_and_defaults_to_three_distinct_hotkeys() {
        let (mut parsed, clear) =
            AppSettings::parse_migrated("settings_version = 2\nlaunch_at_startup = true\n")
                .unwrap();
        assert!(!clear);
        assert!(parsed.launch_at_startup);
        parsed.normalize();
        assert_eq!(parsed.quick_hotkey, "Ctrl+Alt+O");
        assert_eq!(parsed.engine_hotkey, "Ctrl+Shift+O");
        assert_eq!(parsed.history_hotkey, "Ctrl+Alt+H");
        assert!(!parsed.record_clipboard_text);
        assert!(parsed.auto_copy_results);
    }
}
