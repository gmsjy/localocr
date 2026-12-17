use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rapidocr_core::config::PipelineConfig;
use rapidocr_core::model::{PPOCRV6_SMALL, model_set_by_name};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};

use crate::download::{DownloadError, download_resumable};
use crate::models::{
    ModelError, ModelFile, ModelInstallProgress, ModelInstallStage, part_path_for, sha256_file,
    write_json_atomic,
};

pub const PPOCRV6_TEXT_MODEL_ID: &str = "ppocrv6-small";
const PPOCRV6_TEXT_VERSION: &str = "rapidocr-0.3.1/ppocrv6";
const TEXT_MANIFEST_NAME: &str = "ppocrv6-small.manifest.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextModelPackage {
    pub id: String,
    pub version: String,
    pub display_name: String,
    pub description: String,
    pub license: String,
    pub source_url: String,
    pub files: Vec<ModelFile>,
}

impl TextModelPackage {
    pub fn total_size_bytes(&self) -> u64 {
        self.files.iter().map(|file| file.size_bytes).sum()
    }

    pub fn manifest_path(&self, models_dir: &Path) -> PathBuf {
        models_dir.join(TEXT_MANIFEST_NAME)
    }

    pub fn file_path(&self, models_dir: &Path, file_name: &str) -> PathBuf {
        models_dir.join(file_name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledTextModelManifest {
    pub schema_version: u32,
    pub package: TextModelPackage,
}

pub struct TextModelManager {
    models_dir: PathBuf,
    client: Client,
}

impl TextModelManager {
    pub fn new(models_dir: impl Into<PathBuf>) -> Result<Self, ModelError> {
        let models_dir = models_dir.into();
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(None)
            .user_agent(format!("LocalOCR/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| ModelError::Download(error.to_string()))?;
        Ok(Self { models_dir, client })
    }

    pub fn installed_model(&self, package_id: &str) -> Option<InstalledTextModelManifest> {
        let manifest_path = self.models_dir.join(TEXT_MANIFEST_NAME);
        if let Ok(content) = fs::read_to_string(&manifest_path)
            && let Ok(manifest) = serde_json::from_str::<InstalledTextModelManifest>(&content)
            && manifest.package.id == package_id
            && files_complete(&manifest.package, &self.models_dir)
        {
            return Some(manifest);
        }

        let builtin = builtin_text_package();
        if builtin.id == package_id && files_complete(&builtin, &self.models_dir) {
            return Some(InstalledTextModelManifest {
                schema_version: 1,
                package: builtin,
            });
        }
        None
    }

    pub fn install<F>(
        &self,
        package: &TextModelPackage,
        cancelled: &AtomicBool,
        mut on_progress: F,
    ) -> Result<PathBuf, ModelError>
    where
        F: FnMut(ModelInstallProgress),
    {
        validate_package(package)?;
        if cancelled.load(Ordering::Acquire) {
            return Err(ModelError::Cancelled);
        }
        fs::create_dir_all(&self.models_dir).map_err(|source| ModelError::Io {
            path: self.models_dir.clone(),
            source,
        })?;

        let package_total = package.total_size_bytes();
        let mut completed_bytes = 0u64;
        for (file_index, file) in package.files.iter().enumerate() {
            if cancelled.load(Ordering::Acquire) {
                return Err(ModelError::Cancelled);
            }
            let final_path = package.file_path(&self.models_dir, &file.file_name);
            let part_path = part_path_for(&final_path);
            let cached = final_path.is_file()
                && final_path.metadata().map(|meta| meta.len()).ok() == Some(file.size_bytes)
                && sha256_file(&final_path)
                    .map(|actual| actual.eq_ignore_ascii_case(&file.sha256))
                    .unwrap_or(false);

            if !cached {
                if final_path.exists() {
                    fs::remove_file(&final_path).map_err(|source| ModelError::Io {
                        path: final_path.clone(),
                        source,
                    })?;
                }
                let urls = std::iter::once(file.url.clone())
                    .chain(file.mirrors.iter().cloned())
                    .collect::<Vec<_>>();
                download_resumable(
                    &self.client,
                    &urls,
                    &part_path,
                    file.size_bytes,
                    cancelled,
                    |downloaded| {
                        on_progress(progress(
                            package,
                            file,
                            file_index,
                            downloaded,
                            completed_bytes,
                            package_total,
                            ModelInstallStage::Downloading,
                        ));
                    },
                )
                .map_err(|error| match error {
                    DownloadError::Cancelled => ModelError::Cancelled,
                    DownloadError::Failed(message) => ModelError::Download(message),
                })?;

                let actual_size = part_path
                    .metadata()
                    .map_err(|source| ModelError::Io {
                        path: part_path.clone(),
                        source,
                    })?
                    .len();
                if actual_size != file.size_bytes {
                    let _ = fs::remove_file(&part_path);
                    return Err(ModelError::SizeMismatch {
                        file_name: file.file_name.clone(),
                        actual: actual_size,
                        expected: file.size_bytes,
                    });
                }
                on_progress(progress(
                    package,
                    file,
                    file_index,
                    file.size_bytes,
                    completed_bytes,
                    package_total,
                    ModelInstallStage::Verifying,
                ));
                let actual_hash = sha256_file(&part_path)?;
                if !actual_hash.eq_ignore_ascii_case(&file.sha256) {
                    let _ = fs::remove_file(&part_path);
                    return Err(ModelError::ChecksumMismatch {
                        file_name: file.file_name.clone(),
                        expected: file.sha256.clone(),
                        actual: actual_hash,
                    });
                }
                if final_path.exists() {
                    fs::remove_file(&final_path).map_err(|source| ModelError::Io {
                        path: final_path.clone(),
                        source,
                    })?;
                }
                fs::rename(&part_path, &final_path).map_err(|source| ModelError::Io {
                    path: final_path.clone(),
                    source,
                })?;
            }

            completed_bytes = completed_bytes.saturating_add(file.size_bytes);
            on_progress(progress(
                package,
                file,
                file_index,
                file.size_bytes,
                completed_bytes,
                package_total,
                ModelInstallStage::Downloading,
            ));
        }

        if cancelled.load(Ordering::Acquire) {
            return Err(ModelError::Cancelled);
        }
        let manifest = InstalledTextModelManifest {
            schema_version: 1,
            package: package.clone(),
        };
        write_json_atomic(&package.manifest_path(&self.models_dir), &manifest)?;
        on_progress(ModelInstallProgress {
            package_id: package.id.clone(),
            file_name: String::new(),
            file_index: package.files.len(),
            file_count: package.files.len(),
            file_downloaded_bytes: package_total,
            file_total_bytes: package_total,
            package_downloaded_bytes: package_total,
            package_total_bytes: package_total,
            stage: ModelInstallStage::Complete,
        });
        Ok(self.models_dir.clone())
    }

    pub fn remove(&self, package: &TextModelPackage) -> Result<(), ModelError> {
        let mut removed = false;
        for file in &package.files {
            let path = package.file_path(&self.models_dir, &file.file_name);
            let part = part_path_for(&path);
            if path.is_file() {
                fs::remove_file(&path).map_err(|source| ModelError::Io {
                    path: path.clone(),
                    source,
                })?;
                removed = true;
            }
            if part.is_file() {
                fs::remove_file(&part).map_err(|source| ModelError::Io {
                    path: part.clone(),
                    source,
                })?;
                removed = true;
            }
        }
        let manifest = package.manifest_path(&self.models_dir);
        if manifest.is_file() {
            fs::remove_file(&manifest).map_err(|source| ModelError::Io {
                path: manifest.clone(),
                source,
            })?;
            removed = true;
        }
        if removed {
            Ok(())
        } else {
            Err(ModelError::NotInstalled(package.id.clone()))
        }
    }
}

pub fn builtin_text_package() -> TextModelPackage {
    let model_set =
        model_set_by_name(PPOCRV6_SMALL.name).expect("bundled PP-OCRv6 model set must exist");
    let files = model_set
        .assets_for_pipeline(PipelineConfig::without_cls())
        .into_iter()
        .map(|asset| {
            let size_bytes = match asset.filename {
                "PP-OCRv6_det_small.onnx" => 9_929_594,
                "PP-OCRv6_rec_small.onnx" => 21_234_383,
                "ppocrv6_dict.txt" => 74_947,
                _ => panic!("unexpected PP-OCRv6 asset {}", asset.filename),
            };
            ModelFile {
                file_name: asset.filename.to_string(),
                url: asset.url.to_string(),
                mirrors: Vec::new(),
                sha256: asset.sha256.unwrap_or_default().to_ascii_lowercase(),
                size_bytes,
            }
        })
        .collect::<Vec<_>>();
    TextModelPackage {
        id: PPOCRV6_TEXT_MODEL_ID.to_string(),
        version: PPOCRV6_TEXT_VERSION.to_string(),
        display_name: "PP-OCRv6 Small 文字识别".to_string(),
        description: "检测屏幕文字与印刷体正文，供文字识别和智能识别正文区域使用".to_string(),
        license: "Apache-2.0".to_string(),
        source_url: "https://modelscope.cn/models/RapidAI/RapidOCR".to_string(),
        files,
    }
}

fn files_complete(package: &TextModelPackage, models_dir: &Path) -> bool {
    !package.files.is_empty()
        && package.files.iter().all(|file| {
            fs::metadata(models_dir.join(&file.file_name))
                .map(|metadata| metadata.is_file() && metadata.len() == file.size_bytes)
                .unwrap_or(false)
        })
}

fn validate_package(package: &TextModelPackage) -> Result<(), ModelError> {
    if package.id.is_empty() || package.version.is_empty() || package.files.is_empty() {
        return Err(ModelError::InvalidPackage(
            "id, version and files are required".to_string(),
        ));
    }
    if !safe_path_component(&package.id) || !safe_path_component(&package.version) {
        return Err(ModelError::InvalidPackage(
            "unsafe package id or version".to_string(),
        ));
    }
    for file in &package.files {
        if !safe_file_name(&file.file_name)
            || file.size_bytes == 0
            || file.sha256.len() != 64
            || !file.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(ModelError::InvalidPackage(format!(
                "invalid file entry {}",
                file.file_name
            )));
        }
    }
    Ok(())
}

fn safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\'])
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn safe_path_component(value: &str) -> bool {
    !value.is_empty() && value != "." && value != ".." && !value.contains(['/', '\\'])
}

#[allow(clippy::too_many_arguments)]
fn progress(
    package: &TextModelPackage,
    file: &ModelFile,
    file_index: usize,
    file_downloaded_bytes: u64,
    completed_bytes: u64,
    package_total_bytes: u64,
    stage: ModelInstallStage,
) -> ModelInstallProgress {
    ModelInstallProgress {
        package_id: package.id.clone(),
        file_name: file.file_name.clone(),
        file_index,
        file_count: package.files.len(),
        file_downloaded_bytes,
        file_total_bytes: file.size_bytes,
        package_downloaded_bytes: completed_bytes
            .saturating_add(file_downloaded_bytes.min(file.size_bytes)),
        package_total_bytes,
        stage,
    }
}

#[cfg(test)]
mod tests {
    use rapidocr_core::model::PPOCRV6_SMALL;

    use super::{PPOCRV6_TEXT_MODEL_ID, builtin_text_package};

    #[test]
    fn builtin_text_package_matches_rapidocr_assets() {
        let package = builtin_text_package();
        assert_eq!(package.id, PPOCRV6_TEXT_MODEL_ID);
        let expected = PPOCRV6_SMALL
            .assets_for_pipeline(rapidocr_core::config::PipelineConfig::without_cls())
            .into_iter()
            .map(|asset| asset.filename)
            .collect::<Vec<_>>();
        assert_eq!(
            package
                .files
                .iter()
                .map(|file| file.file_name.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(package.total_size_bytes(), 31_238_924);
        assert_eq!(
            package
                .files
                .iter()
                .find(|file| file.file_name == "PP-OCRv6_det_small.onnx")
                .unwrap()
                .sha256,
            "090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f"
        );
    }
}
