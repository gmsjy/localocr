use std::fs::{self, File, OpenOptions};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use reqwest::blocking::Client;

use crate::OcrCancellationToken;
use crate::models::{ModelManager, PADDLEOCR_VL_PACKAGE_ID};
use crate::runtimes::{RuntimeManager, builtin_runtime_catalog};

pub(crate) struct VlmServerSettings {
    pub models_dir: PathBuf,
    pub runtimes_dir: PathBuf,
    pub llama_server: Option<PathBuf>,
    pub health_timeout: Duration,
    pub gpu_layers: Option<i32>,
    pub threads: Option<u32>,
}

#[derive(Debug, Clone)]
pub(crate) struct VlmServerEndpoint {
    pub endpoint: String,
    pub api_key: String,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum VlmServerError {
    #[error(
        "VLM model package {PADDLEOCR_VL_PACKAGE_ID} is not installed; install it from Model Center"
    )]
    ModelMissing,

    #[error("llama-server executable was not found. Set LOCALOCR_LLAMA_SERVER or install a llama.cpp runtime under {}", .0.display())]
    RuntimeMissing(PathBuf),

    #[error("could not allocate a localhost port: {0}")]
    Port(std::io::Error),

    #[error("could not generate a local API token: {0}")]
    Random(String),

    #[error("failed to launch llama-server: {0}")]
    Spawn(std::io::Error),

    #[error("llama-server exited before becoming ready (exit code: {exit_code:?}){diagnostics}")]
    ExitedEarly {
        exit_code: Option<i32>,
        diagnostics: String,
    },

    #[error("llama-server did not pass its health check within {seconds} seconds{diagnostics}")]
    HealthTimeout { seconds: u64, diagnostics: String },

    #[error("VLM startup was cancelled")]
    Cancelled,
}

pub(crate) struct VlmServerSupervisor {
    settings: VlmServerSettings,
    child: Option<ManagedChild>,
    last_used: Option<Instant>,
}

struct ManagedChild {
    child: Child,
    endpoint: VlmServerEndpoint,
    _job: Option<kill_on_close::KillOnCloseJob>,
}

impl VlmServerSupervisor {
    pub(crate) fn new(settings: VlmServerSettings) -> Self {
        Self {
            settings,
            child: None,
            last_used: None,
        }
    }

    pub(crate) fn ensure_started(
        &mut self,
        cancellation: &OcrCancellationToken,
    ) -> Result<VlmServerEndpoint, VlmServerError> {
        if let Some(child) = self.child.as_mut() {
            match child.child.try_wait() {
                Ok(None) => return Ok(child.endpoint.clone()),
                Ok(Some(_)) | Err(_) => self.child = None,
            }
        }
        cancellation
            .checkpoint()
            .map_err(|_| VlmServerError::Cancelled)?;

        let manager = ModelManager::new(&self.settings.models_dir)
            .map_err(|_| VlmServerError::ModelMissing)?;
        let installed = manager
            .installed_package(PADDLEOCR_VL_PACKAGE_ID)
            .ok_or(VlmServerError::ModelMissing)?;
        let model_path = installed.model_path(&self.settings.models_dir);
        let mmproj_path = installed.mmproj_path(&self.settings.models_dir);
        if !model_path.is_file() || mmproj_path.as_ref().is_some_and(|path| !path.is_file()) {
            return Err(VlmServerError::ModelMissing);
        }

        let executable = find_llama_server(&self.settings)?;
        let port = reserve_local_port().map_err(VlmServerError::Port)?;
        let api_key = random_token().map_err(VlmServerError::Random)?;
        let log_path = llama_log_path(&self.settings.runtimes_dir);
        let log_file = if llama_logging_enabled() {
            if let Some(parent) = log_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            open_log_file(&log_path)
        } else {
            None
        };
        let active_log_path = log_file.as_ref().map(|_| log_path.clone());
        let stderr_log = log_file
            .as_ref()
            .and_then(|file| file.try_clone().ok())
            .map(Stdio::from)
            .unwrap_or_else(Stdio::null);

        let mut command = Command::new(&executable);
        command
            .arg("-m")
            .arg(&model_path)
            .arg("--host")
            .arg("127.0.0.1")
            .arg("--port")
            .arg(port.to_string())
            .arg("--ctx-size")
            .arg(installed.package.launch.context_size.to_string())
            .arg("--api-key")
            .arg(&api_key)
            .arg("--no-webui")
            .stdin(Stdio::null())
            .stdout(log_file.map(Stdio::from).unwrap_or_else(Stdio::null))
            .stderr(stderr_log);
        if let Some(path) = &mmproj_path {
            command.arg("--mmproj").arg(path);
        }
        if let Some(gpu_layers) = self.settings.gpu_layers {
            command.arg("-ngl").arg(gpu_layers.to_string());
        }
        if let Some(threads) = self.settings.threads {
            command.arg("--threads").arg(threads.to_string());
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        }

        let mut child = command.spawn().map_err(VlmServerError::Spawn)?;
        let job = match kill_on_close::KillOnCloseJob::attach(&child) {
            Ok(job) => Some(job),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(VlmServerError::Spawn(error));
            }
        };

        let health_url = format!("http://127.0.0.1:{port}/health");
        let client = Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|error| VlmServerError::Spawn(std::io::Error::other(error)))?;
        let deadline = Instant::now() + self.settings.health_timeout;
        loop {
            cancellation
                .checkpoint()
                .map_err(|_| VlmServerError::Cancelled)?;
            match child.try_wait() {
                Ok(Some(status)) => {
                    return Err(VlmServerError::ExitedEarly {
                        exit_code: status.code(),
                        diagnostics: log_diagnostics(active_log_path.as_deref()),
                    });
                }
                Ok(None) => {}
                Err(error) => return Err(VlmServerError::Spawn(error)),
            }
            let ready = client
                .get(&health_url)
                .bearer_auth(&api_key)
                .send()
                .map(|response| response.status().is_success())
                .unwrap_or(false);
            if ready {
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(VlmServerError::HealthTimeout {
                    seconds: self.settings.health_timeout.as_secs(),
                    diagnostics: log_diagnostics(active_log_path.as_deref()),
                });
            }
            thread::sleep(Duration::from_millis(250));
        }

        let endpoint = VlmServerEndpoint {
            endpoint: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            api_key,
        };
        self.last_used = Some(Instant::now());
        self.child = Some(ManagedChild {
            child,
            endpoint: endpoint.clone(),
            _job: job,
        });
        Ok(endpoint)
    }

    pub(crate) fn mark_used(&mut self) {
        self.last_used = Some(Instant::now());
    }

    pub(crate) fn is_running(&self) -> bool {
        self.child.is_some()
    }

    pub(crate) fn stop_idle(&mut self, idle_timeout: Duration) {
        let Some(last_used) = self.last_used else {
            return;
        };
        if last_used.elapsed() >= idle_timeout {
            self.stop();
        }
    }

    pub(crate) fn stop(&mut self) {
        if let Some(mut managed) = self.child.take() {
            let _ = managed.child.kill();
            let _ = managed.child.wait();
        }
        self.last_used = None;
    }
}

impl Drop for VlmServerSupervisor {
    fn drop(&mut self) {
        self.stop();
    }
}

fn reserve_local_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    Ok(listener.local_addr()?.port())
}

fn random_token() -> Result<String, String> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn find_llama_server(settings: &VlmServerSettings) -> Result<PathBuf, VlmServerError> {
    if let Some(path) = &settings.llama_server
        && path.is_file()
    {
        return Ok(path.clone());
    }
    if let Some(path) = std::env::var_os("LOCALOCR_LLAMA_SERVER").map(PathBuf::from)
        && path.is_file()
    {
        return Ok(path);
    }
    if let Ok(manager) = RuntimeManager::new(&settings.runtimes_dir) {
        if let Some(runtime_id) = std::env::var("LOCALOCR_LLAMA_RUNTIME")
            .ok()
            .filter(|value| !value.trim().is_empty())
            && let Some(runtime) = manager.installed_runtime(&runtime_id)
        {
            return Ok(runtime.executable_path(manager.runtimes_dir()));
        }
        let mut packages = builtin_runtime_catalog();
        if settings.gpu_layers.is_some_and(|layers| layers > 0) {
            packages.sort_by_key(|package| usize::from(package.id != "llama-cpp-vulkan"));
        }
        for package in packages {
            if let Some(runtime) = manager.installed_runtime(&package.id) {
                return Ok(runtime.executable_path(manager.runtimes_dir()));
            }
        }
    }
    let executable_name = if cfg!(windows) {
        "llama-server.exe"
    } else {
        "llama-server"
    };
    let mut matches = Vec::new();
    collect_executables(
        &settings.runtimes_dir.join("llama"),
        executable_name,
        4,
        &mut matches,
    );
    matches.sort();
    matches
        .pop()
        .ok_or_else(|| VlmServerError::RuntimeMissing(settings.runtimes_dir.clone()))
}

fn collect_executables(dir: &Path, file_name: &str, depth: usize, matches: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            collect_executables(&path, file_name, depth - 1, matches);
        } else if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(file_name))
        {
            matches.push(path);
        }
    }
}

fn llama_log_path(runtimes_dir: &Path) -> PathBuf {
    runtimes_dir
        .parent()
        .unwrap_or(runtimes_dir)
        .join("logs")
        .join("llama-server.log")
}

fn llama_logging_enabled() -> bool {
    std::env::var_os("LOCALOCR_LLAMA_LOG").is_some_and(|value| !value.is_empty())
}

fn log_diagnostics(log_path: Option<&Path>) -> String {
    match log_path {
        Some(path) => format!("; see {}", path.display()),
        None => {
            "; llama-server logs are disabled (set LOCALOCR_LLAMA_LOG=1 to capture diagnostics)"
                .to_string()
        }
    }
}

fn open_log_file(path: &Path) -> Option<File> {
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .ok()
}

#[cfg(windows)]
mod kill_on_close {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::core::BOOL;

    pub(super) struct KillOnCloseJob {
        handle: HANDLE,
    }

    unsafe impl Send for KillOnCloseJob {}

    impl KillOnCloseJob {
        pub(super) fn attach(child: &Child) -> std::io::Result<Self> {
            let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if job.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let job = Self { handle: job };
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let configured: BOOL = unsafe {
                SetInformationJobObject(
                    job.handle,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast::<c_void>(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if configured == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let assigned: BOOL =
                unsafe { AssignProcessToJobObject(job.handle, child.as_raw_handle() as HANDLE) };
            if assigned == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(job)
        }
    }

    impl Drop for KillOnCloseJob {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(not(windows))]
mod kill_on_close {
    use std::process::Child;

    pub(super) struct KillOnCloseJob;

    impl KillOnCloseJob {
        pub(super) fn attach(_child: &Child) -> std::io::Result<Self> {
            Ok(Self)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{collect_executables, reserve_local_port};

    #[test]
    fn finds_nested_llama_executable() {
        let root = std::env::temp_dir().join(format!(
            "localocr-runtime-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let nested = root.join("b13265").join("bin");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("llama-server.exe"), b"").unwrap();
        let mut found = Vec::new();
        collect_executables(&root, "llama-server.exe", 4, &mut found);
        assert_eq!(found, vec![nested.join("llama-server.exe")]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn reserves_unique_loopback_ports() {
        let port = reserve_local_port().unwrap();
        assert!(port > 0);
    }
}
