use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};

use crate::download::{DownloadError, download_resumable};
use crate::models::{part_path_for, sha256_file};

pub const PADDLE_LAYOUT_MODEL_ID: &str = "paddleocr-layout-v3";
const PADDLE_LAYOUT_REVISION: &str = "afe9e948f9492ae88399f7b6f734a784fc1a80c6";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutModelPackage {
    pub id: String,
    pub version: String,
    pub display_name: String,
    pub description: String,
    pub license: String,
    pub source_url: String,
    pub file_name: String,
    pub url: String,
    pub mirrors: Vec<String>,
    pub sha256: String,
    pub size_bytes: u64,
}

impl LayoutModelPackage {
    pub fn install_dir(&self, models_dir: &Path) -> PathBuf {
        models_dir.join("layout").join(&self.id).join(&self.version)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledLayoutModelManifest {
    pub schema_version: u32,
    pub package: LayoutModelPackage,
}

impl InstalledLayoutModelManifest {
    pub fn model_path(&self, models_dir: &Path) -> PathBuf {
        self.package
            .install_dir(models_dir)
            .join(&self.package.file_name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutInstallStage {
    Downloading,
    Verifying,
    Complete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutInstallProgress {
    pub package_id: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub stage: LayoutInstallStage,
}

impl LayoutInstallProgress {
    pub fn percent(&self) -> u8 {
        if self.stage == LayoutInstallStage::Complete {
            return 100;
        }
        if self.total_bytes == 0 {
            return 0;
        }
        ((self.downloaded_bytes.min(self.total_bytes) as u128 * 100) / self.total_bytes as u128)
            as u8
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LayoutModelError {
    #[error("layout model operation was cancelled")]
    Cancelled,

    #[error("invalid layout model package: {0}")]
    InvalidPackage(String),

    #[error("layout model download failed: {0}")]
    Download(String),

    #[error("layout model has unexpected size {actual} (expected {expected})")]
    SizeMismatch { actual: u64, expected: u64 },

    #[error("SHA-256 mismatch for layout model: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },

    #[error("layout model is not installed")]
    NotInstalled,

    #[error("failed to access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

pub struct LayoutModelManager {
    models_dir: PathBuf,
    client: Client,
}

impl LayoutModelManager {
    pub fn new(models_dir: impl Into<PathBuf>) -> Result<Self, LayoutModelError> {
        let models_dir = models_dir.into();
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(None)
            .user_agent(format!("LocalOCR/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| LayoutModelError::Download(error.to_string()))?;
        Ok(Self { models_dir, client })
    }

    pub fn installed_model(&self, package_id: &str) -> Option<InstalledLayoutModelManifest> {
        let root = self.models_dir.join("layout").join(package_id);
        let mut versions = fs::read_dir(root)
            .ok()?
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_dir())
            .collect::<Vec<_>>();
        versions.sort_by(|left, right| right.file_name().cmp(&left.file_name()));
        for version in versions {
            let manifest_path = version.path().join("manifest.json");
            let Ok(content) = fs::read_to_string(manifest_path) else {
                continue;
            };
            let Ok(manifest) = serde_json::from_str::<InstalledLayoutModelManifest>(&content)
            else {
                continue;
            };
            let model_path = manifest.model_path(&self.models_dir);
            if manifest.package.id == package_id
                && model_path
                    .metadata()
                    .map(|metadata| metadata.len() == manifest.package.size_bytes)
                    .unwrap_or(false)
            {
                return Some(manifest);
            }
        }
        None
    }

    pub fn install<F>(
        &self,
        package: &LayoutModelPackage,
        cancelled: &AtomicBool,
        mut on_progress: F,
    ) -> Result<PathBuf, LayoutModelError>
    where
        F: FnMut(LayoutInstallProgress),
    {
        validate_package(package)?;
        let install_dir = package.install_dir(&self.models_dir);
        let final_path = install_dir.join(&package.file_name);
        let manifest_path = install_dir.join("manifest.json");
        if let Some(installed) = self.installed_model(&package.id) {
            on_progress(progress(
                package,
                package.size_bytes,
                LayoutInstallStage::Complete,
            ));
            return Ok(installed.model_path(&self.models_dir));
        }
        if cancelled.load(Ordering::Acquire) {
            return Err(LayoutModelError::Cancelled);
        }
        fs::create_dir_all(&install_dir).map_err(|source| LayoutModelError::Io {
            path: install_dir.clone(),
            source,
        })?;

        let part_path = part_path_for(&final_path);
        let cached = final_path.is_file()
            && final_path
                .metadata()
                .map(|metadata| metadata.len() == package.size_bytes)
                .unwrap_or(false)
            && sha256_file(&final_path)
                .map(|hash| hash.eq_ignore_ascii_case(&package.sha256))
                .unwrap_or(false);
        if !cached {
            let mut urls = Vec::with_capacity(1 + package.mirrors.len());
            urls.push(package.url.clone());
            urls.extend(package.mirrors.iter().cloned());
            download_resumable(
                &self.client,
                &urls,
                &part_path,
                package.size_bytes,
                cancelled,
                |downloaded| {
                    on_progress(LayoutInstallProgress {
                        package_id: package.id.clone(),
                        downloaded_bytes: downloaded,
                        total_bytes: package.size_bytes,
                        stage: LayoutInstallStage::Downloading,
                    });
                },
            )
            .map_err(|error| match error {
                DownloadError::Cancelled => LayoutModelError::Cancelled,
                DownloadError::Failed(message) => LayoutModelError::Download(message),
            })?;
            let actual_size = part_path
                .metadata()
                .map_err(|source| LayoutModelError::Io {
                    path: part_path.clone(),
                    source,
                })?
                .len();
            if actual_size != package.size_bytes {
                return Err(LayoutModelError::SizeMismatch {
                    actual: actual_size,
                    expected: package.size_bytes,
                });
            }
            on_progress(progress(
                package,
                package.size_bytes,
                LayoutInstallStage::Verifying,
            ));
            let actual_hash = sha256_file(&part_path)
                .map_err(|error| LayoutModelError::InvalidPackage(error.to_string()))?;
            if !actual_hash.eq_ignore_ascii_case(&package.sha256) {
                let _ = fs::remove_file(&part_path);
                return Err(LayoutModelError::ChecksumMismatch {
                    expected: package.sha256.clone(),
                    actual: actual_hash,
                });
            }
            if final_path.exists() {
                let _ = fs::remove_file(&final_path);
            }
            fs::rename(&part_path, &final_path).map_err(|source| LayoutModelError::Io {
                path: final_path.clone(),
                source,
            })?;
        }
        let manifest = InstalledLayoutModelManifest {
            schema_version: 1,
            package: package.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|error| LayoutModelError::InvalidPackage(error.to_string()))?;
        let temporary = manifest_path.with_extension("json.tmp");
        let mut file = File::create(&temporary).map_err(|source| LayoutModelError::Io {
            path: temporary.clone(),
            source,
        })?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|source| LayoutModelError::Io {
                path: temporary.clone(),
                source,
            })?;
        drop(file);
        if manifest_path.exists() {
            let _ = fs::remove_file(&manifest_path);
        }
        fs::rename(&temporary, &manifest_path).map_err(|source| LayoutModelError::Io {
            path: manifest_path,
            source,
        })?;
        on_progress(progress(
            package,
            package.size_bytes,
            LayoutInstallStage::Complete,
        ));
        Ok(final_path)
    }

    pub fn remove(&self, package: &LayoutModelPackage) -> Result<(), LayoutModelError> {
        let dir = package.install_dir(&self.models_dir);
        if !dir.is_dir() {
            return Err(LayoutModelError::NotInstalled);
        }
        fs::remove_dir_all(&dir).map_err(|source| LayoutModelError::Io { path: dir, source })
    }
}

pub fn builtin_layout_package() -> LayoutModelPackage {
    let base = format!(
        "https://modelscope.cn/models/PaddlePaddle/PP-DocLayoutV3_onnx/resolve/{PADDLE_LAYOUT_REVISION}"
    );
    LayoutModelPackage {
        id: PADDLE_LAYOUT_MODEL_ID.to_string(),
        version: PADDLE_LAYOUT_REVISION.to_string(),
        display_name: "PP-DocLayoutV3 版面分析".to_string(),
        description: "检测标题、正文、公式和表格区域，为智能识别提供阅读顺序".to_string(),
        license: "Apache-2.0".to_string(),
        source_url: "https://modelscope.cn/models/PaddlePaddle/PP-DocLayoutV3_onnx".to_string(),
        file_name: "inference.onnx".to_string(),
        url: format!("{base}/inference.onnx"),
        mirrors: vec![
            "https://huggingface.co/PaddlePaddle/PP-DocLayoutV3_onnx/resolve/main/inference.onnx"
                .to_string(),
        ],
        sha256: "45bf71750b00739a41fc209f132eb104a4d6b5bb29483c9078164d8b87cf28ba".to_string(),
        size_bytes: 130_502_049,
    }
}

fn validate_package(package: &LayoutModelPackage) -> Result<(), LayoutModelError> {
    if package.id.is_empty()
        || package.version.is_empty()
        || package.id.contains(['/', '\\'])
        || package.version.contains(['/', '\\'])
        || package.file_name.contains(['/', '\\'])
        || package.sha256.len() != 64
        || !package.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(LayoutModelError::InvalidPackage(
            "unsafe path component or checksum".to_string(),
        ));
    }
    Ok(())
}

fn progress(
    package: &LayoutModelPackage,
    downloaded_bytes: u64,
    stage: LayoutInstallStage,
) -> LayoutInstallProgress {
    LayoutInstallProgress {
        package_id: package.id.clone(),
        downloaded_bytes,
        total_bytes: package.size_bytes,
        stage,
    }
}
