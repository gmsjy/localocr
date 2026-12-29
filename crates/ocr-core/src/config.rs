use std::env;
use std::path::PathBuf;

use crate::RecognitionMode;

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub models_dir: PathBuf,
    pub runtimes_dir: PathBuf,
    pub text_threads: usize,
    pub text_det_max_side: u32,
    pub text_det_max_pixels: u64,
    pub text_det_adaptive: bool,
    pub text_execution_provider: TextExecutionProvider,
    pub vlm: VlmConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextExecutionProvider {
    Cpu,
    DirectMl,
}

impl AppConfig {
    pub fn from_env() -> Self {
        Self {
            models_dir: default_models_dir(),
            runtimes_dir: default_runtimes_dir(),
            text_threads: env::var("LOCALOCR_TEXT_THREADS")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .filter(|value| *value > 0)
                .unwrap_or_else(default_text_threads),
            text_det_max_side: normalize_text_det_side(env_parse(
                "LOCALOCR_TEXT_DET_MAX_SIDE",
                1280,
            )),
            text_det_max_pixels: normalize_text_det_pixels(env_parse(
                "LOCALOCR_TEXT_DET_MAX_PIXELS",
                1_400_000,
            )),
            text_det_adaptive: env::var_os("LOCALOCR_TEXT_DET_MAX_SIDE").is_none()
                && env::var_os("LOCALOCR_TEXT_DET_MAX_PIXELS").is_none()
                && env::var("LOCALOCR_TEXT_DET_ADAPTIVE")
                    .map(|v| v != "0")
                    .unwrap_or(true),
            text_execution_provider: parse_text_execution_provider(
                &env::var("LOCALOCR_TEXT_EP").unwrap_or_default(),
            ),
            vlm: VlmConfig::from_env(),
        }
    }
}

fn parse_text_execution_provider(value: &str) -> TextExecutionProvider {
    match value.trim().to_ascii_lowercase().as_str() {
        "directml" | "direct-ml" | "dml" => TextExecutionProvider::DirectMl,
        _ => TextExecutionProvider::Cpu,
    }
}

fn default_text_threads() -> usize {
    std::thread::available_parallelism()
        .map(|count| count.get().clamp(1, 4))
        .unwrap_or(2)
}

pub fn adaptive_text_det_limits(width: u32, height: u32) -> (u32, u64) {
    let (longest, shortest) = (width.max(height), width.min(height));
    if longest == 0 || shortest == 0 {
        return (1280, 1_400_000);
    }
    if shortest < 160 && longest <= 900 {
        return (640, 409_600);
    }
    if shortest < 480 && longest < 900 {
        return (640, 409_600);
    }
    if shortest < 480 {
        return (736, 541_696);
    }
    if u64::from(width) * u64::from(height) <= 700_000 && longest <= 960 {
        return (960, 921_600);
    }
    (1280, 1_400_000)
}

fn normalize_text_det_side(value: u32) -> u32 {
    value.clamp(320, 4096)
}

fn normalize_text_det_pixels(value: u64) -> u64 {
    value.clamp(160_000, 16_777_216)
}

#[derive(Debug, Clone)]
pub struct VlmConfig {
    pub endpoint: String,
    pub model: String,
    pub api_key: Option<String>,
    pub timeout_seconds: u64,
    pub max_tokens: u32,
    pub text_prompt: String,
    pub formula_prompt: String,
    pub table_prompt: String,
    pub handwriting_prompt: String,
    pub managed_startup: bool,
    pub health_timeout_seconds: u64,
    pub gpu_layers: Option<i32>,
    pub threads: Option<u32>,
    pub image_max_side: u32,
    pub image_max_pixels: u64,
}

impl VlmConfig {
    pub fn from_env() -> Self {
        let explicit_endpoint = env::var("LOCALOCR_VLM_URL")
            .ok()
            .filter(|value| !value.trim().is_empty());
        Self {
            endpoint: explicit_endpoint
                .clone()
                .unwrap_or_else(|| "http://127.0.0.1:8080/v1/chat/completions".to_string()),
            model: env_string("LOCALOCR_VLM_MODEL", "local-model"),
            api_key: env::var("LOCALOCR_VLM_API_KEY")
                .ok()
                .filter(|value| !value.trim().is_empty()),
            timeout_seconds: env_parse("LOCALOCR_VLM_TIMEOUT_SECONDS", 180),
            max_tokens: env_parse("LOCALOCR_VLM_MAX_TOKENS", 4096),
            text_prompt: env_string("LOCALOCR_PROMPT_TEXT", "OCR:"),
            formula_prompt: env_string("LOCALOCR_PROMPT_FORMULA", "Formula Recognition:"),
            table_prompt: env_string("LOCALOCR_PROMPT_TABLE", "Table Recognition:"),
            handwriting_prompt: env_string("LOCALOCR_PROMPT_HANDWRITING", "OCR:"),
            managed_startup: explicit_endpoint.is_none(),
            health_timeout_seconds: env_parse("LOCALOCR_VLM_START_TIMEOUT_SECONDS", 120),
            gpu_layers: env::var("LOCALOCR_VLM_GPU_LAYERS")
                .ok()
                .and_then(|value| value.parse::<i32>().ok()),
            threads: env::var("LOCALOCR_VLM_THREADS")
                .ok()
                .and_then(|value| value.parse::<u32>().ok())
                .filter(|value| *value > 0),
            image_max_side: env_parse::<u32>("LOCALOCR_VLM_MAX_SIDE", 2048).clamp(320, 8192),
            image_max_pixels: env_parse::<u64>("LOCALOCR_VLM_MAX_PIXELS", 4_000_000)
                .clamp(160_000, 33_554_432),
        }
    }

    pub fn prompt_for(&self, mode: RecognitionMode) -> &str {
        match mode {
            RecognitionMode::Text => &self.text_prompt,
            RecognitionMode::Formula => &self.formula_prompt,
            RecognitionMode::Table => &self.table_prompt,
            RecognitionMode::Handwriting => &self.handwriting_prompt,
            RecognitionMode::Auto => &self.text_prompt,
        }
    }
}

fn default_runtimes_dir() -> PathBuf {
    if let Some(path) = env::var_os("LOCALOCR_RUNTIME_DIR") {
        return PathBuf::from(path);
    }

    if cfg!(windows) {
        if let Some(base) = env::var_os("LOCALAPPDATA") {
            return PathBuf::from(base).join("LocalOCR").join("runtimes");
        }
    }

    if let Some(base) = env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(base).join("localocr").join("runtimes");
    }

    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("localocr")
            .join("runtimes");
    }

    env::temp_dir().join("localocr").join("runtimes")
}

fn env_string(key: &str, default: &str) -> String {
    env::var(key)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn env_parse<T>(key: &str, default: T) -> T
where
    T: std::str::FromStr,
{
    env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn default_models_dir() -> PathBuf {
    if let Some(path) = env::var_os("LOCALOCR_MODEL_DIR") {
        return PathBuf::from(path);
    }

    if cfg!(windows) {
        if let Some(base) = env::var_os("LOCALAPPDATA") {
            return PathBuf::from(base).join("LocalOCR").join("models");
        }
    }

    if cfg!(target_os = "macos") {
        if let Some(home) = env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("LocalOCR")
                .join("models");
        }
    }

    if let Some(base) = env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(base).join("localocr").join("models");
    }

    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("localocr")
            .join("models");
    }

    env::temp_dir().join("localocr").join("models")
}

#[cfg(test)]
mod tests {
    use super::{
        TextExecutionProvider, VlmConfig, adaptive_text_det_limits, default_text_threads,
        normalize_text_det_pixels, normalize_text_det_side, parse_text_execution_provider,
    };
    use crate::RecognitionMode;

    #[test]
    fn paddle_prompts_are_task_specific() {
        let config = VlmConfig {
            endpoint: String::new(),
            model: String::new(),
            api_key: None,
            timeout_seconds: 1,
            max_tokens: 1,
            text_prompt: "OCR:".into(),
            formula_prompt: "Formula Recognition:".into(),
            table_prompt: "Table Recognition:".into(),
            handwriting_prompt: "OCR:".into(),
            managed_startup: false,
            health_timeout_seconds: 1,
            gpu_layers: None,
            threads: None,
            image_max_side: 2048,
            image_max_pixels: 4_000_000,
        };

        assert_eq!(config.prompt_for(RecognitionMode::Text), "OCR:");
        assert_eq!(
            config.prompt_for(RecognitionMode::Formula),
            "Formula Recognition:"
        );
        assert_eq!(
            config.prompt_for(RecognitionMode::Table),
            "Table Recognition:"
        );
        assert_eq!(config.prompt_for(RecognitionMode::Handwriting), "OCR:");
    }

    #[test]
    fn text_detection_limits_have_safe_bounds() {
        assert!((1..=4).contains(&default_text_threads()));
        assert_eq!(normalize_text_det_side(10), 320);
        assert_eq!(normalize_text_det_side(9000), 4096);
        assert_eq!(normalize_text_det_pixels(10), 160_000);
        assert_eq!(normalize_text_det_pixels(99_000_000), 16_777_216);
        assert_eq!(adaptive_text_det_limits(1200, 220), (736, 541696));
        assert_eq!(adaptive_text_det_limits(362, 78), (640, 409600));
        assert_eq!(adaptive_text_det_limits(323, 430), (640, 409600));
        assert_eq!(adaptive_text_det_limits(800, 600), (960, 921600));
        assert_eq!(adaptive_text_det_limits(1080, 1440), (1280, 1400000));
        assert_eq!(adaptive_text_det_limits(0, 0), (1280, 1400000));
    }

    #[test]
    fn parses_directml_alias_and_falls_back_to_cpu() {
        assert_eq!(
            parse_text_execution_provider("DirectML"),
            TextExecutionProvider::DirectMl
        );
        assert_eq!(
            parse_text_execution_provider("dml"),
            TextExecutionProvider::DirectMl
        );
        assert_eq!(
            parse_text_execution_provider("cuda"),
            TextExecutionProvider::Cpu
        );
        assert_eq!(
            parse_text_execution_provider(""),
            TextExecutionProvider::Cpu
        );
    }
}
