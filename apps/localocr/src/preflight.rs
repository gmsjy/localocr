use std::path::Path;

use localocr_core::models::{ModelManager, PADDLEOCR_VL_PACKAGE_ID};
use localocr_core::{
    AppConfig, LayoutModelManager, PADDLE_LAYOUT_MODEL_ID, PPOCRV6_TEXT_MODEL_ID, RecognitionMode,
    RuntimeManager, TextModelManager, builtin_runtime_catalog,
};

pub struct ModeReadiness {
    pub ready: bool,
    pub partial: bool,
    pub message: String,
}

pub fn check_mode(mode: RecognitionMode, config: &AppConfig) -> ModeReadiness {
    let text_ready = text_model_installed(&config.models_dir);
    let layout_ready = layout_model_installed(&config.models_dir);
    let vlm_ready = vlm_model_installed(&config.models_dir);
    let runtime_ready = llama_runtime_available(&config.runtimes_dir);
    let external_vlm = !config.vlm.managed_startup;

    match mode {
        RecognitionMode::Text => readiness(
            text_ready,
            "依赖就绪：PP-OCRv6 Small 文字模型已安装，识别时不会联网。",
            "缺少 PP-OCRv6 Small 文字模型，请打开模型中心安装。",
        ),
        RecognitionMode::Formula | RecognitionMode::Table | RecognitionMode::Handwriting => {
            if external_vlm {
                return ModeReadiness {
                    ready: true,
                    partial: false,
                    message: "将使用 LOCALOCR_VLM_URL 指定的本地 VLM 服务，请确认服务已启动。"
                        .to_string(),
                };
            }
            let mut missing = Vec::new();
            if !vlm_ready {
                missing.push("PaddleOCR-VL 模型");
            }
            if !runtime_ready {
                missing.push("llama.cpp 运行时");
            }
            if missing.is_empty() {
                ModeReadiness {
                    ready: true,
                    partial: false,
                    message: "依赖就绪：PaddleOCR-VL 与本地运行时已安装，将按需启动。".to_string(),
                }
            } else {
                ModeReadiness {
                    ready: false,
                    partial: false,
                    message: format!("缺少：{}，请打开模型中心安装。", missing.join("、")),
                }
            }
        }
        RecognitionMode::Auto => {
            if !text_ready {
                return ModeReadiness {
                    ready: false,
                    partial: false,
                    message: "缺少 PP-OCRv6 Small 文字模型：智能识别的最小快速路径需要它。"
                        .to_string(),
                };
            }
            let mut missing = Vec::new();
            if !layout_ready {
                missing.push("PP-DocLayoutV3 版面模型");
            }
            if !external_vlm {
                if !vlm_ready {
                    missing.push("PaddleOCR-VL 模型");
                }
                if !runtime_ready {
                    missing.push("llama.cpp 运行时");
                }
            }
            if missing.is_empty() {
                ModeReadiness {
                    ready: true,
                    partial: false,
                    message: "依赖就绪：纯文字走轻量 OCR，结构化区域才加载版面模型与 VLM。"
                        .to_string(),
                }
            } else {
                ModeReadiness {
                    ready: true,
                    partial: true,
                    message: format!(
                        "纯文字快速路径可用；缺少：{}。遇到公式、表格或复杂版面时会提示安装。",
                        missing.join("、")
                    ),
                }
            }
        }
    }
}

fn readiness(ready: bool, ready_message: &str, missing_message: &str) -> ModeReadiness {
    ModeReadiness {
        ready,
        partial: false,
        message: if ready {
            ready_message.to_string()
        } else {
            missing_message.to_string()
        },
    }
}

pub fn text_model_installed(models_dir: &Path) -> bool {
    TextModelManager::new(models_dir)
        .ok()
        .and_then(|manager| manager.installed_model(PPOCRV6_TEXT_MODEL_ID))
        .is_some()
}

fn layout_model_installed(models_dir: &Path) -> bool {
    LayoutModelManager::new(models_dir)
        .ok()
        .and_then(|manager| manager.installed_model(PADDLE_LAYOUT_MODEL_ID))
        .is_some()
}

fn vlm_model_installed(models_dir: &Path) -> bool {
    ModelManager::new(models_dir)
        .ok()
        .and_then(|manager| manager.installed_package(PADDLEOCR_VL_PACKAGE_ID))
        .is_some()
}

fn llama_runtime_available(runtimes_dir: &Path) -> bool {
    if std::env::var_os("LOCALOCR_LLAMA_SERVER")
        .map(std::path::PathBuf::from)
        .is_some_and(|path| path.is_file())
    {
        return true;
    }
    let Ok(manager) = RuntimeManager::new(runtimes_dir) else {
        return false;
    };
    builtin_runtime_catalog()
        .iter()
        .any(|package| manager.installed_runtime(&package.id).is_some())
        || contains_llama_server(
            &runtimes_dir.join("llama"),
            if cfg!(windows) {
                "llama-server.exe"
            } else {
                "llama-server"
            },
            4,
        )
}

fn contains_llama_server(dir: &Path, file_name: &str, depth: usize) -> bool {
    if depth == 0 {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() && contains_llama_server(&path, file_name, depth - 1) {
            return true;
        }
        if path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(file_name))
            && path.is_file()
        {
            return true;
        }
    }
    false
}
