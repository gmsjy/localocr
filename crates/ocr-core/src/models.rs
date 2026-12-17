use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::RecognitionMode;
use crate::download::{DownloadError, download_resumable};

pub const PADDLEOCR_VL_PACKAGE_ID: &str = "paddleocr-vl-1.8";
const PADDLEOCR_VL_REVISION: &str = "160d75aebaf1c56c6bd3b8b195e14d2a2b9b52a2";
const PADDLEOCR_VL_REPOSITORY: &str = "PaddlePaddle/PaddleOCR-VL-1.8-GGUF";
const PADDLEOCR_VL_MODELSCOPE_REVISION: &str = "c4d04eb93b9ddd7f36bac9343710b4419affeb23";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelBackend {
    LlamaCpp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelFile {
    pub file_name: String,
    pub url: String,
    pub mirrors: Vec<String>,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VlmLaunchSpec {
    pub model_file: String,
    pub mmproj_file: Option<String>,
    pub context_size: u32,
    pub max_tokens: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelPackage {
    pub id: String,
    pub version: String,
    pub display_name: String,
    pub description: String,
    pub license: String,
    pub source_url: String,
    pub backend: ModelBackend,
    pub capabilities: Vec<RecognitionMode>,
    pub min_memory_gb: u32,
    pub files: Vec<ModelFile>,
    pub launch: VlmLaunchSpec,
}

impl ModelPackage {
    pub fn total_size_bytes(&self) -> u64 {
        self.files.iter().map(|file| file.size_bytes).sum()
    }

    pub fn install_dir(&self, models_dir: &Path) -> PathBuf {
        models_dir.join(&self.id).join(&self.version)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCatalog {
    pub schema_version: u32,
    pub packages: Vec<ModelPackage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledModelManifest {
    pub schema_version: u32,
    pub package: ModelPackage,
}

impl InstalledModelManifest {
    pub fn model_path(&self, models_dir: &Path) -> PathBuf {
        self.package
            .install_dir(models_dir)
            .join(&self.package.launch.model_file)
    }

    pub fn mmproj_path(&self, models_dir: &Path) -> Option<PathBuf> {
        self.package
            .launch
            .mmproj_file
            .as_ref()
            .map(|file| self.package.install_dir(models_dir).join(file))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelInstallStage {
    Downloading,
    Verifying,
    Complete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInstallProgress {
    pub package_id: String,
    pub file_name: String,
    pub file_index: usize,
    pub file_count: usize,
    pub file_downloaded_bytes: u64,
    pub file_total_bytes: u64,
    pub package_downloaded_bytes: u64,
    pub package_total_bytes: u64,
    pub stage: ModelInstallStage,
}

impl ModelInstallProgress {
    pub fn percent(&self) -> u8 {
        if self.package_total_bytes == 0 {
            return if self.stage == ModelInstallStage::Complete {
                100
            } else {
                0
            };
        }
        ((self.package_downloaded_bytes.min(self.package_total_bytes) as u128 * 100)
            / self.package_total_bytes as u128) as u8
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("model operation was cancelled")]
    Cancelled,

    #[error("invalid model package: {0}")]
    InvalidPackage(String),

    #[error("failed to access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("model download failed: {0}")]
    Download(String),

    #[error("downloaded file {file_name} has unexpected size {actual} (expected {expected})")]
    SizeMismatch {
        file_name: String,
        actual: u64,
        expected: u64,
    },

    #[error("SHA-256 mismatch for {file_name}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        file_name: String,
        expected: String,
        actual: String,
    },

    #[error("model package {0} is not installed")]
    NotInstalled(String),
}

pub struct ModelManager {
    models_dir: PathBuf,
    client: Client,
}

impl ModelManager {
    pub fn new(models_dir: impl Into<PathBuf>) -> Result<Self, ModelError> {
        let models_dir = models_dir.into();
        let client = Client::builder()
            .connect_timeout(std::time::Duration::from_secs(20))
            .timeout(None)
            .user_agent(format!("LocalOCR/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| ModelError::Download(error.to_string()))?;
        Ok(Self { models_dir, client })
    }

    pub fn models_dir(&self) -> &Path {
        &self.models_dir
    }

    pub fn install_model<F>(
        &self,
        package: &ModelPackage,
        cancelled: &AtomicBool,
        mut on_progress: F,
    ) -> Result<PathBuf, ModelError>
    where
        F: FnMut(ModelInstallProgress),
    {
        validate_package(package)?;
        let install_dir = package.install_dir(&self.models_dir);
        fs::create_dir_all(&install_dir).map_err(|source| ModelError::Io {
            path: install_dir.clone(),
            source,
        })?;

        let package_total = package.total_size_bytes();
        let mut completed_bytes = 0u64;
        for (file_index, file) in package.files.iter().enumerate() {
            check_cancelled(cancelled)?;
            let final_path = install_dir.join(&file.file_name);
            let part_path = part_path_for(&final_path);
            let already_installed = final_path.is_file()
                && final_path.metadata().map(|meta| meta.len()).ok() == Some(file.size_bytes);

            if !already_installed {
                if final_path.exists() {
                    fs::remove_file(&final_path).map_err(|source| ModelError::Io {
                        path: final_path.clone(),
                        source,
                    })?;
                }
                self.download_file(
                    package,
                    file,
                    file_index,
                    completed_bytes,
                    package_total,
                    cancelled,
                    &mut on_progress,
                )?;

                let actual_size = fs::metadata(&part_path)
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

                on_progress(file_progress(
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
            } else {
                on_progress(file_progress(
                    package,
                    file,
                    file_index,
                    file.size_bytes,
                    completed_bytes,
                    package_total,
                    ModelInstallStage::Verifying,
                ));
                let actual_hash = sha256_file(&final_path)?;
                if !actual_hash.eq_ignore_ascii_case(&file.sha256) {
                    fs::remove_file(&final_path).map_err(|source| ModelError::Io {
                        path: final_path.clone(),
                        source,
                    })?;
                    return Err(ModelError::ChecksumMismatch {
                        file_name: file.file_name.clone(),
                        expected: file.sha256.clone(),
                        actual: actual_hash,
                    });
                }
            }

            completed_bytes = completed_bytes.saturating_add(file.size_bytes);
            on_progress(file_progress(
                package,
                file,
                file_index,
                file.size_bytes,
                completed_bytes,
                package_total,
                ModelInstallStage::Downloading,
            ));
        }

        check_cancelled(cancelled)?;
        let manifest = InstalledModelManifest {
            schema_version: 1,
            package: package.clone(),
        };
        write_json_atomic(&install_dir.join("manifest.json"), &manifest)?;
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
        Ok(install_dir)
    }

    #[allow(clippy::too_many_arguments)]
    fn download_file<F>(
        &self,
        package: &ModelPackage,
        file: &ModelFile,
        file_index: usize,
        completed_bytes: u64,
        package_total: u64,
        cancelled: &AtomicBool,
        on_progress: &mut F,
    ) -> Result<(), ModelError>
    where
        F: FnMut(ModelInstallProgress),
    {
        let final_path = package.install_dir(&self.models_dir).join(&file.file_name);
        let part_path = part_path_for(&final_path);
        let mut urls = Vec::with_capacity(1 + file.mirrors.len());
        urls.push(file.url.clone());
        urls.extend(file.mirrors.iter().cloned());
        download_resumable(
            &self.client,
            &urls,
            &part_path,
            file.size_bytes,
            cancelled,
            |downloaded| {
                on_progress(file_progress(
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
        })
    }

    pub fn installed_package(&self, package_id: &str) -> Option<InstalledModelManifest> {
        let package_root = self.models_dir.join(package_id);
        let mut versions = fs::read_dir(package_root)
            .ok()?
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_dir())
            .collect::<Vec<_>>();
        versions.sort_by(|left, right| right.file_name().cmp(&left.file_name()));
        for version in versions {
            if let Some(manifest) = read_installed_manifest(&version.path())
                && manifest.package.id == package_id
            {
                return Some(manifest);
            }
        }
        None
    }

    pub fn installed_packages(&self) -> Vec<InstalledModelManifest> {
        let Ok(package_dirs) = fs::read_dir(&self.models_dir) else {
            return Vec::new();
        };
        let mut manifests = package_dirs
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_dir())
            .flat_map(|entry| {
                fs::read_dir(entry.path())
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                    .filter_map(|version| read_installed_manifest(&version.path()))
            })
            .collect::<Vec<_>>();
        manifests.sort_by(|left, right| left.package.id.cmp(&right.package.id));
        manifests
    }

    pub fn verify_installed(&self, used: &InstalledModelManifest) -> Result<(), ModelError> {
        let install_dir = used.package.install_dir(&self.models_dir);
        for file in &used.package.files {
            let path = install_dir.join(&file.file_name);
            let actual_size = fs::metadata(&path)
                .map_err(|source| ModelError::Io {
                    path: path.clone(),
                    source,
                })?
                .len();
            if actual_size != file.size_bytes {
                return Err(ModelError::SizeMismatch {
                    file_name: file.file_name.clone(),
                    actual: actual_size,
                    expected: file.size_bytes,
                });
            }
            let actual_hash = sha256_file(&path)?;
            if !actual_hash.eq_ignore_ascii_case(&file.sha256) {
                return Err(ModelError::ChecksumMismatch {
                    file_name: file.file_name.clone(),
                    expected: file.sha256.clone(),
                    actual: actual_hash,
                });
            }
        }
        Ok(())
    }

    pub fn remove_model(&self, package: &ModelPackage) -> Result<(), ModelError> {
        let dir = package.install_dir(&self.models_dir);
        if !dir.exists() {
            return Err(ModelError::NotInstalled(package.id.clone()));
        }
        fs::remove_dir_all(&dir).map_err(|source| ModelError::Io { path: dir, source })
    }
}

pub fn builtin_catalog() -> ModelCatalog {
    let modelscope = format!(
        "https://modelscope.cn/models/{PADDLEOCR_VL_REPOSITORY}/resolve/{PADDLEOCR_VL_MODELSCOPE_REVISION}"
    );
    let huggingface =
        format!("https://huggingface.co/{PADDLEOCR_VL_REPOSITORY}/resolve/{PADDLEOCR_VL_REVISION}");
    let mirror =
        format!("https://hf-mirror.com/{PADDLEOCR_VL_REPOSITORY}/resolve/{PADDLEOCR_VL_REVISION}");
    let model_file = "PaddleOCR-VL-1.8-GGUF.gguf";
    let mmproj_file = "PaddleOCR-VL-1.8-GGUF-mmproj.gguf";
    ModelCatalog {
        schema_version: 1,
        packages: vec![ModelPackage {
            id: PADDLEOCR_VL_PACKAGE_ID.to_string(),
            version: PADDLEOCR_VL_REVISION.to_string(),
            display_name: "PaddleOCR-VL 1.8".to_string(),
            description: "公式、表格与手写识别的默认本地 VLM（0.9B）".to_string(),
            license: "Apache-2.0".to_string(),
            source_url: format!("https://huggingface.co/{PADDLEOCR_VL_REPOSITORY}"),
            backend: ModelBackend::LlamaCpp,
            capabilities: vec![
                RecognitionMode::Formula,
                RecognitionMode::Table,
                RecognitionMode::Handwriting,
            ],
            min_memory_gb: 4,
            files: vec![
                ModelFile {
                    file_name: model_file.to_string(),
                    url: format!("{modelscope}/{model_file}?download=true"),
                    mirrors: vec![
                        format!("{mirror}/{model_file}?download=true"),
                        format!("{huggingface}/{model_file}?download=true"),
                    ],
                    sha256: "01583c92c074f87c87b6b79f40097848fdc79c752eb312dd77dfed4af61414ac"
                        .to_string(),
                    size_bytes: 935_768_736,
                },
                ModelFile {
                    file_name: mmproj_file.to_string(),
                    url: format!("{modelscope}/{mmproj_file}?download=true"),
                    mirrors: vec![
                        format!("{mirror}/{mmproj_file}?download=true"),
                        format!("{huggingface}/{mmproj_file}?download=true"),
                    ],
                    sha256: "7562bdda11508e21e988791409a01b2e65a7e7dd97d8ecd5baec475ec76ab567"
                        .to_string(),
                    size_bytes: 881_770_560,
                },
            ],
            launch: VlmLaunchSpec {
                model_file: model_file.to_string(),
                mmproj_file: Some(mmproj_file.to_string()),
                context_size: 8192,
                max_tokens: 4096,
            },
        }],
    }
}

fn validate_package(package: &ModelPackage) -> Result<(), ModelError> {
    if package.id.is_empty()
        || package.version.is_empty()
        || package.files.is_empty()
        || package.launch.model_file.is_empty()
    {
        return Err(ModelError::InvalidPackage(
            "id, version, files and launch model are required".to_string(),
        ));
    }
    if !safe_path_component(&package.id)
        || !safe_path_component(&package.version)
        || !package.files.iter().any(|file| {
            file.file_name == package.launch.model_file && file.file_name != "manifest.json"
        })
    {
        return Err(ModelError::InvalidPackage(
            "unsafe path component or launch file is absent from the package".to_string(),
        ));
    }
    for file in &package.files {
        if !safe_file_name(&file.file_name)
            || file.sha256.len() != 64
            || !file.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(ModelError::InvalidPackage(format!(
                "invalid file entry {}",
                file.file_name
            )));
        }
    }
    if let Some(mmproj) = &package.launch.mmproj_file
        && !package.files.iter().any(|file| &file.file_name == mmproj)
    {
        return Err(ModelError::InvalidPackage(
            "launch mmproj file is absent from the package".to_string(),
        ));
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

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), ModelError> {
    if cancelled.load(Ordering::Acquire) {
        Err(ModelError::Cancelled)
    } else {
        Ok(())
    }
}

pub(crate) fn part_path_for(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".part");
    PathBuf::from(name)
}

fn file_progress(
    package: &ModelPackage,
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

pub(crate) fn sha256_file(path: &Path) -> Result<String, ModelError> {
    let mut file = File::open(path).map_err(|source| ModelError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|source| ModelError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn read_installed_manifest(install_dir: &Path) -> Option<InstalledModelManifest> {
    let bytes = fs::read(install_dir.join("manifest.json")).ok()?;
    let manifest = serde_json::from_slice::<InstalledModelManifest>(&bytes).ok()?;
    let files_exist = manifest.package.files.iter().all(|file| {
        fs::metadata(install_dir.join(&file.file_name))
            .map(|metadata| metadata.len() == file.size_bytes)
            .unwrap_or(false)
    });
    files_exist.then_some(manifest)
}

pub(crate) fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), ModelError> {
    let mut temp = path.as_os_str().to_os_string();
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| ModelError::InvalidPackage(error.to_string()))?;
    let mut file = File::create(&temp).map_err(|source| ModelError::Io {
        path: temp.clone(),
        source,
    })?;
    file.write_all(&bytes).map_err(|source| ModelError::Io {
        path: temp.clone(),
        source,
    })?;
    file.sync_all().map_err(|source| ModelError::Io {
        path: temp.clone(),
        source,
    })?;
    drop(file);
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&temp, path).map_err(|source| ModelError::Io {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use sha2::{Digest, Sha256};

    use super::{
        ModelBackend, ModelFile, ModelInstallStage, ModelManager, ModelPackage, VlmLaunchSpec,
    };
    use crate::RecognitionMode;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "localocr-model-test-{name}-{}-{nonce}-{}",
            std::process::id(),
            TEST_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn package(url: String, content: &[u8]) -> ModelPackage {
        ModelPackage {
            id: "test-model".into(),
            version: "v1".into(),
            display_name: "Test".into(),
            description: String::new(),
            license: "Apache-2.0".into(),
            source_url: String::new(),
            backend: ModelBackend::LlamaCpp,
            capabilities: vec![RecognitionMode::Formula],
            min_memory_gb: 1,
            files: vec![ModelFile {
                file_name: "weights.gguf".into(),
                url,
                mirrors: Vec::new(),
                sha256: format!("{:x}", Sha256::digest(content)),
                size_bytes: content.len() as u64,
            }],
            launch: VlmLaunchSpec {
                model_file: "weights.gguf".into(),
                mmproj_file: None,
                context_size: 2048,
                max_tokens: 512,
            },
        }
    }

    #[test]
    fn resumes_partial_download_and_installs_atomically() {
        let content = Arc::new(
            (0..300_000)
                .map(|value| (value % 251) as u8)
                .collect::<Vec<_>>(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server_content = Arc::clone(&content);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut headers = [0u8; 8192];
            let read = stream.read(&mut headers).unwrap();
            let request = String::from_utf8_lossy(&headers[..read]);
            let offset = request
                .lines()
                .find_map(|line| {
                    line.strip_prefix("range: bytes=")
                        .or_else(|| line.strip_prefix("Range: bytes="))
                })
                .and_then(|value| value.strip_suffix('-'))
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(0);
            let body = &server_content[offset..];
            let status = if offset > 0 {
                "206 Partial Content"
            } else {
                "200 OK"
            };
            let header = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        });

        let root = temp_dir("resume");
        let model = package(format!("http://{address}/weights.gguf"), &content);
        let install_dir = model.install_dir(&root);
        std::fs::create_dir_all(&install_dir).unwrap();
        let part_path = install_dir.join("weights.gguf.part");
        std::fs::write(&part_path, &content[..4096]).unwrap();

        let manager = ModelManager::new(&root).unwrap();
        let cancelled = AtomicBool::new(false);
        let mut stages = Vec::new();
        let installed = manager
            .install_model(&model, &cancelled, |progress| stages.push(progress.stage))
            .unwrap();
        server.join().unwrap();

        assert_eq!(installed, install_dir);
        assert_eq!(
            std::fs::read(install_dir.join("weights.gguf")).unwrap(),
            *content
        );
        assert!(!part_path.exists());
        assert!(stages.contains(&ModelInstallStage::Verifying));
        assert!(stages.contains(&ModelInstallStage::Complete));
        manager
            .verify_installed(&manager.installed_package("test-model").unwrap())
            .unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_checksum_mismatch_without_publishing_file() {
        let content = Arc::new(b"server returned the wrong bytes".to_vec());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server_content = Arc::clone(&content);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut headers = [0u8; 2048];
            let _ = stream.read(&mut headers);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                server_content.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(&server_content).unwrap();
        });

        let root = temp_dir("checksum");
        let mut model = package(format!("http://{address}/weights.gguf"), b"expected bytes");
        model.files[0].size_bytes = content.len() as u64;
        let manager = ModelManager::new(&root).unwrap();
        let error = manager
            .install_model(&model, &AtomicBool::new(false), |_| {})
            .unwrap_err();
        server.join().unwrap();

        assert!(matches!(error, super::ModelError::ChecksumMismatch { .. }));
        let install_dir = model.install_dir(&root);
        assert!(!install_dir.join("weights.gguf").exists());
        assert!(!install_dir.join("weights.gguf.part").exists());
        let _ = std::fs::remove_dir_all(root);
    }
}
