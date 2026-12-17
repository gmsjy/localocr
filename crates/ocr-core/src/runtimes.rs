use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};

use crate::download::{DownloadError, download_resumable};
use crate::models::{ModelError, part_path_for, sha256_file, write_json_atomic};

pub const LLAMA_CPU_RUNTIME_ID: &str = "llama-cpp-cpu";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeBackend {
    Cpu,
    Vulkan,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimePackage {
    pub id: String,
    pub version: String,
    pub display_name: String,
    pub description: String,
    pub license: String,
    pub source_url: String,
    pub url: String,
    pub mirrors: Vec<String>,
    pub sha256: String,
    pub size_bytes: u64,
    pub backend: RuntimeBackend,
    pub executable_name: String,
}

impl RuntimePackage {
    pub fn install_dir(&self, runtimes_dir: &Path) -> PathBuf {
        runtimes_dir
            .join("llama")
            .join(&self.id)
            .join(&self.version)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledRuntimeManifest {
    pub schema_version: u32,
    pub package: RuntimePackage,
    pub executable_relative_path: String,
}

impl InstalledRuntimeManifest {
    pub fn executable_path(&self, runtimes_dir: &Path) -> PathBuf {
        self.package
            .install_dir(runtimes_dir)
            .join(&self.executable_relative_path)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeInstallStage {
    Downloading,
    Verifying,
    Extracting,
    Complete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeInstallProgress {
    pub runtime_id: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub stage: RuntimeInstallStage,
}

impl RuntimeInstallProgress {
    pub fn percent(&self) -> u8 {
        if self.stage == RuntimeInstallStage::Complete {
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
pub enum RuntimeError {
    #[error("runtime operation was cancelled")]
    Cancelled,

    #[error("invalid runtime package: {0}")]
    InvalidPackage(String),

    #[error("failed to access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("runtime download failed: {0}")]
    Download(String),

    #[error("runtime archive has unexpected size {actual} (expected {expected})")]
    SizeMismatch { actual: u64, expected: u64 },

    #[error("SHA-256 mismatch for runtime archive: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },

    #[error("failed to extract runtime archive: {0}")]
    Extract(String),

    #[error("runtime archive does not contain {0}")]
    ExecutableMissing(String),

    #[error("runtime {0} is not installed")]
    NotInstalled(String),
}

pub struct RuntimeManager {
    runtimes_dir: PathBuf,
    client: Client,
}

impl RuntimeManager {
    pub fn new(runtimes_dir: impl Into<PathBuf>) -> Result<Self, RuntimeError> {
        let runtimes_dir = runtimes_dir.into();
        let client = Client::builder()
            .connect_timeout(std::time::Duration::from_secs(20))
            .timeout(None)
            .user_agent(format!("LocalOCR/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| RuntimeError::Download(error.to_string()))?;
        Ok(Self {
            runtimes_dir,
            client,
        })
    }

    pub fn runtimes_dir(&self) -> &Path {
        &self.runtimes_dir
    }

    pub fn install_runtime<F>(
        &self,
        package: &RuntimePackage,
        cancelled: &AtomicBool,
        mut on_progress: F,
    ) -> Result<PathBuf, RuntimeError>
    where
        F: FnMut(RuntimeInstallProgress),
    {
        validate_runtime_package(package)?;
        let install_dir = package.install_dir(&self.runtimes_dir);
        if self.installed_runtime(&package.id).is_some() {
            on_progress(progress(
                package,
                package.size_bytes,
                RuntimeInstallStage::Complete,
            ));
            return Ok(install_dir);
        }

        let downloads_dir = self.runtimes_dir.join("llama").join(".downloads");
        fs::create_dir_all(&downloads_dir).map_err(|source| RuntimeError::Io {
            path: downloads_dir.clone(),
            source,
        })?;
        let archive_path = downloads_dir.join(format!("{}-{}.zip", package.id, package.version));
        let part_path = part_path_for(&archive_path);

        let valid_cached_archive = archive_path.is_file()
            && archive_path.metadata().map(|meta| meta.len()).ok() == Some(package.size_bytes)
            && sha256_file(&archive_path)
                .map(|hash| hash.eq_ignore_ascii_case(&package.sha256))
                .unwrap_or(false);
        if !valid_cached_archive {
            if archive_path.exists() {
                let _ = fs::remove_file(&archive_path);
            }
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
                    on_progress(progress(
                        package,
                        downloaded,
                        RuntimeInstallStage::Downloading,
                    ));
                },
            )
            .map_err(|error| match error {
                DownloadError::Cancelled => RuntimeError::Cancelled,
                DownloadError::Failed(message) => RuntimeError::Download(message),
            })?;
            let actual_size = fs::metadata(&part_path)
                .map_err(|source| RuntimeError::Io {
                    path: part_path.clone(),
                    source,
                })?
                .len();
            if actual_size != package.size_bytes {
                return Err(RuntimeError::SizeMismatch {
                    actual: actual_size,
                    expected: package.size_bytes,
                });
            }
            on_progress(progress(
                package,
                package.size_bytes,
                RuntimeInstallStage::Verifying,
            ));
            let actual_hash = sha256_file(&part_path).map_err(map_model_error)?;
            if !actual_hash.eq_ignore_ascii_case(&package.sha256) {
                let _ = fs::remove_file(&part_path);
                return Err(RuntimeError::ChecksumMismatch {
                    expected: package.sha256.clone(),
                    actual: actual_hash,
                });
            }
            fs::rename(&part_path, &archive_path).map_err(|source| RuntimeError::Io {
                path: archive_path.clone(),
                source,
            })?;
        }
        if cancelled.load(Ordering::Acquire) {
            return Err(RuntimeError::Cancelled);
        }

        on_progress(progress(
            package,
            package.size_bytes,
            RuntimeInstallStage::Extracting,
        ));
        let staging_dir = install_dir.with_extension("staging");
        if staging_dir.exists() {
            fs::remove_dir_all(&staging_dir).map_err(|source| RuntimeError::Io {
                path: staging_dir.clone(),
                source,
            })?;
        }
        fs::create_dir_all(&staging_dir).map_err(|source| RuntimeError::Io {
            path: staging_dir.clone(),
            source,
        })?;
        extract_archive(&archive_path, &staging_dir)?;
        let executable = find_file_recursive(&staging_dir, &package.executable_name)
            .ok_or_else(|| RuntimeError::ExecutableMissing(package.executable_name.clone()))?;
        let relative_executable = executable
            .strip_prefix(&staging_dir)
            .map_err(|error| RuntimeError::Extract(error.to_string()))?
            .to_path_buf();
        let manifest = InstalledRuntimeManifest {
            schema_version: 1,
            package: package.clone(),
            executable_relative_path: relative_executable.to_string_lossy().into_owned(),
        };
        write_runtime_manifest(&staging_dir.join("runtime.json"), &manifest)?;

        if let Some(parent) = install_dir.parent() {
            fs::create_dir_all(parent).map_err(|source| RuntimeError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        if install_dir.exists() {
            fs::remove_dir_all(&install_dir).map_err(|source| RuntimeError::Io {
                path: install_dir.clone(),
                source,
            })?;
        }
        fs::rename(&staging_dir, &install_dir).map_err(|source| RuntimeError::Io {
            path: install_dir.clone(),
            source,
        })?;
        let _ = fs::remove_file(&archive_path);
        on_progress(progress(
            package,
            package.size_bytes,
            RuntimeInstallStage::Complete,
        ));
        Ok(install_dir)
    }

    pub fn installed_runtime(&self, runtime_id: &str) -> Option<InstalledRuntimeManifest> {
        let runtime_root = self.runtimes_dir.join("llama").join(runtime_id);
        let mut versions = fs::read_dir(runtime_root)
            .ok()?
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_dir())
            .collect::<Vec<_>>();
        versions.sort_by(|left, right| right.file_name().cmp(&left.file_name()));
        for version in versions {
            let path = version.path().join("runtime.json");
            let Ok(bytes) = fs::read(path) else {
                continue;
            };
            let Ok(manifest) = serde_json::from_slice::<InstalledRuntimeManifest>(&bytes) else {
                continue;
            };
            if manifest.package.id == runtime_id
                && manifest.executable_path(&self.runtimes_dir).is_file()
            {
                return Some(manifest);
            }
        }
        None
    }

    pub fn installed_runtimes(&self) -> Vec<InstalledRuntimeManifest> {
        let llama_root = self.runtimes_dir.join("llama");
        let Ok(ids) = fs::read_dir(llama_root) else {
            return Vec::new();
        };
        let mut installed = ids
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
            .filter(|id| !id.starts_with('.'))
            .filter_map(|id| self.installed_runtime(&id))
            .collect::<Vec<_>>();
        installed.sort_by(|left, right| left.package.id.cmp(&right.package.id));
        installed
    }

    pub fn remove_runtime(&self, package: &RuntimePackage) -> Result<(), RuntimeError> {
        let dir = package.install_dir(&self.runtimes_dir);
        if !dir.exists() {
            return Err(RuntimeError::NotInstalled(package.id.clone()));
        }
        fs::remove_dir_all(&dir).map_err(|source| RuntimeError::Io { path: dir, source })
    }
}

pub fn builtin_runtime_catalog() -> Vec<RuntimePackage> {
    if !cfg!(all(windows, target_arch = "x86_64")) {
        return Vec::new();
    }
    let release = "b13265";
    let official = format!("https://github.com/ggml-org/llama.cpp/releases/download/{release}");
    vec![
        RuntimePackage {
            id: LLAMA_CPU_RUNTIME_ID.to_string(),
            version: release.to_string(),
            display_name: "llama.cpp 运行时（CPU）".to_string(),
            description: "官方 Windows x64 CPU 构建，兼容所有 x64 机器".to_string(),
            license: "MIT".to_string(),
            source_url: "https://github.com/ggml-org/llama.cpp/releases".to_string(),
            url: format!("https://gh-proxy.com/{official}/llama-{release}-bin-win-cpu-x64.zip"),
            mirrors: vec![format!("{official}/llama-{release}-bin-win-cpu-x64.zip")],
            sha256: "58d46465abd3ba50f500fceeabefdee5f522251c2eb517ea2fb0c16a45bde392".to_string(),
            size_bytes: 27_233_898,
            backend: RuntimeBackend::Cpu,
            executable_name: "llama-server.exe".to_string(),
        },
        RuntimePackage {
            id: "llama-cpp-vulkan".to_string(),
            version: release.to_string(),
            display_name: "llama.cpp 运行时（Vulkan）".to_string(),
            description: "官方 Windows x64 Vulkan 构建，需要兼容 Vulkan 的显卡驱动".to_string(),
            license: "MIT".to_string(),
            source_url: "https://github.com/ggml-org/llama.cpp/releases".to_string(),
            url: format!("https://gh-proxy.com/{official}/llama-{release}-bin-win-vulkan-x64.zip"),
            mirrors: vec![format!("{official}/llama-{release}-bin-win-vulkan-x64.zip")],
            sha256: "32cf3e7bfbfc668e908e11458a8f11dc3e00a271dda0840c1ca58402b94d4bca".to_string(),
            size_bytes: 30_461_531,
            backend: RuntimeBackend::Vulkan,
            executable_name: "llama-server.exe".to_string(),
        },
    ]
}

fn validate_runtime_package(package: &RuntimePackage) -> Result<(), RuntimeError> {
    if package.id.is_empty()
        || package.version.is_empty()
        || package.id == "."
        || package.id == ".."
        || package.version == "."
        || package.version == ".."
        || package.id.contains(['/', '\\'])
        || package.version.contains(['/', '\\'])
        || package.executable_name.contains(['/', '\\'])
        || package.sha256.len() != 64
        || !package.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(RuntimeError::InvalidPackage(
            "unsafe path component, executable name, or checksum".to_string(),
        ));
    }
    Ok(())
}

fn progress(
    package: &RuntimePackage,
    downloaded_bytes: u64,
    stage: RuntimeInstallStage,
) -> RuntimeInstallProgress {
    RuntimeInstallProgress {
        runtime_id: package.id.clone(),
        downloaded_bytes,
        total_bytes: package.size_bytes,
        stage,
    }
}

fn extract_archive(archive: &Path, destination: &Path) -> Result<(), RuntimeError> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new("tar.exe");
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        command
    };
    #[cfg(not(windows))]
    let mut command = Command::new("unzip");

    #[cfg(windows)]
    command.arg("-xf").arg(archive).arg("-C").arg(destination);
    #[cfg(not(windows))]
    command.arg("-q").arg(archive).arg("-d").arg(destination);

    let output = command
        .output()
        .map_err(|error| RuntimeError::Extract(error.to_string()))?;
    if !output.status.success() {
        return Err(RuntimeError::Extract(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(())
}

fn find_file_recursive(dir: &Path, file_name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut directories = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_file()
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(file_name))
        {
            return Some(path);
        }
        if path.is_dir() {
            directories.push(path);
        }
    }
    directories
        .into_iter()
        .find_map(|directory| find_file_recursive(&directory, file_name))
}

fn write_runtime_manifest(
    path: &Path,
    manifest: &InstalledRuntimeManifest,
) -> Result<(), RuntimeError> {
    write_json_atomic(path, manifest).map_err(map_model_error)
}

fn map_model_error(error: ModelError) -> RuntimeError {
    match error {
        ModelError::Cancelled => RuntimeError::Cancelled,
        ModelError::Io { path, source } => RuntimeError::Io { path, source },
        other => RuntimeError::Extract(other.to_string()),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::{RuntimeBackend, RuntimeInstallStage, RuntimeManager, RuntimePackage};
    use crate::models::sha256_file;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn downloads_verifies_extracts_and_installs_runtime() {
        let content = b"fake llama server";
        let archive = stored_zip("nested/llama-server.exe", content);
        let checksum = std::str::from_utf8(hex(&sha256_bytes(&archive)).as_bytes())
            .unwrap()
            .to_string();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server_archive = Arc::new(archive);
        let served = Arc::clone(&server_archive);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                served.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(&served).unwrap();
        });

        let root = std::env::temp_dir().join(format!(
            "localocr-runtime-install-test-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            TEST_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let package = RuntimePackage {
            id: "test-runtime".into(),
            version: "v1".into(),
            display_name: "Test".into(),
            description: String::new(),
            license: "MIT".into(),
            source_url: String::new(),
            url: format!("http://{address}/runtime.zip"),
            mirrors: Vec::new(),
            sha256: checksum,
            size_bytes: server_archive.len() as u64,
            backend: RuntimeBackend::Cpu,
            executable_name: "llama-server.exe".into(),
        };
        let manager = RuntimeManager::new(&root).unwrap();
        let mut stages = Vec::new();
        let installed = manager
            .install_runtime(&package, &AtomicBool::new(false), |progress| {
                stages.push(progress.stage)
            })
            .unwrap();
        server.join().unwrap();

        assert_eq!(
            std::fs::read(installed.join("nested").join("llama-server.exe")).unwrap(),
            content
        );
        assert!(stages.contains(&RuntimeInstallStage::Extracting));
        let runtime = manager.installed_runtime("test-runtime").unwrap();
        assert!(runtime.executable_path(&root).is_file());
        assert!(sha256_file(&runtime.executable_path(&root)).is_ok());
        let _ = std::fs::remove_dir_all(root);
    }

    fn stored_zip(name: &str, data: &[u8]) -> Vec<u8> {
        let name = name.as_bytes();
        let crc = crc32(data);
        let mut output = Vec::new();
        output.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        output.extend_from_slice(&20u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&crc.to_le_bytes());
        output.extend_from_slice(&(data.len() as u32).to_le_bytes());
        output.extend_from_slice(&(data.len() as u32).to_le_bytes());
        output.extend_from_slice(&(name.len() as u16).to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(name);
        output.extend_from_slice(data);
        let central_offset = output.len() as u32;

        output.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        output.extend_from_slice(&20u16.to_le_bytes());
        output.extend_from_slice(&20u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&crc.to_le_bytes());
        output.extend_from_slice(&(data.len() as u32).to_le_bytes());
        output.extend_from_slice(&(data.len() as u32).to_le_bytes());
        output.extend_from_slice(&(name.len() as u16).to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u32.to_le_bytes());
        output.extend_from_slice(&0u32.to_le_bytes());
        output.extend_from_slice(name);
        let central_size = output.len() as u32 - central_offset;

        output.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&1u16.to_le_bytes());
        output.extend_from_slice(&1u16.to_le_bytes());
        output.extend_from_slice(&central_size.to_le_bytes());
        output.extend_from_slice(&central_offset.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for byte in bytes {
            crc ^= *byte as u32;
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xEDB8_8320 & (0u32.wrapping_sub(crc & 1)));
            }
        }
        !crc
    }

    fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        Sha256::digest(bytes).into()
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}
