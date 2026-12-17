use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use localocr_core::models::{
    ModelError, ModelInstallProgress, ModelInstallStage, ModelManager, ModelPackage,
    PADDLEOCR_VL_PACKAGE_ID, builtin_catalog,
};
use localocr_core::{
    LayoutInstallStage, LayoutModelError, LayoutModelManager, LayoutModelPackage, RuntimeError,
    RuntimeInstallStage, RuntimeManager, RuntimePackage, TextModelManager, TextModelPackage,
    builtin_layout_package, builtin_runtime_catalog, builtin_text_package,
};
use slint::{ComponentHandle, Weak};

use crate::ModelCenterWindow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PackageKind {
    Text,
    Layout,
    Vlm,
    Runtime,
}

#[derive(Clone)]
enum Package {
    Text(TextModelPackage),
    Layout(LayoutModelPackage),
    Vlm(ModelPackage),
    Runtime(Option<RuntimePackage>),
}

impl Package {
    fn kind(&self) -> PackageKind {
        match self {
            Self::Text(_) => PackageKind::Text,
            Self::Layout(_) => PackageKind::Layout,
            Self::Vlm(_) => PackageKind::Vlm,
            Self::Runtime(_) => PackageKind::Runtime,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Install,
    Remove,
}

#[derive(Default)]
struct InstallState {
    generation: u64,
    operation: Option<Operation>,
    cancel: Option<Arc<AtomicBool>>,
}

impl InstallState {
    fn is_busy(&self) -> bool {
        self.operation.is_some()
    }

    fn begin_install(&mut self) -> Option<(u64, Arc<AtomicBool>)> {
        if self.is_busy() {
            return None;
        }
        self.generation += 1;
        let cancel = Arc::new(AtomicBool::new(false));
        self.operation = Some(Operation::Install);
        self.cancel = Some(Arc::clone(&cancel));
        Some((self.generation, cancel))
    }

    fn begin_remove(&mut self) -> Option<u64> {
        if self.is_busy() {
            return None;
        }
        self.generation += 1;
        self.operation = Some(Operation::Remove);
        self.cancel = None;
        Some(self.generation)
    }

    fn cancel_token(&self) -> Option<Arc<AtomicBool>> {
        (self.operation == Some(Operation::Install))
            .then(|| self.cancel.as_ref().map(Arc::clone))
            .flatten()
    }

    fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }

    fn finish(&mut self, generation: u64) -> bool {
        if !self.is_current(generation) {
            return false;
        }
        self.operation = None;
        self.cancel = None;
        true
    }
}

enum InstallFailure {
    Cancelled,
    Failed(String),
}

impl From<ModelError> for InstallFailure {
    fn from(error: ModelError) -> Self {
        match error {
            ModelError::Cancelled => Self::Cancelled,
            error => Self::Failed(error.to_string()),
        }
    }
}

impl From<LayoutModelError> for InstallFailure {
    fn from(error: LayoutModelError) -> Self {
        match error {
            LayoutModelError::Cancelled => Self::Cancelled,
            error => Self::Failed(error.to_string()),
        }
    }
}

impl From<RuntimeError> for InstallFailure {
    fn from(error: RuntimeError) -> Self {
        match error {
            RuntimeError::Cancelled => Self::Cancelled,
            error => Self::Failed(error.to_string()),
        }
    }
}

#[derive(Clone)]
pub struct PackageController {
    ui: Weak<ModelCenterWindow>,
    directory: PathBuf,
    package: Package,
    state: Arc<Mutex<InstallState>>,
}

impl PackageController {
    pub fn vlm(ui: Weak<ModelCenterWindow>, models_dir: PathBuf) -> Self {
        let package = builtin_catalog()
            .packages
            .into_iter()
            .find(|package| package.id == PADDLEOCR_VL_PACKAGE_ID)
            .expect("built-in catalog must contain the default VLM package");
        Self::new(ui, models_dir, Package::Vlm(package))
    }

    pub fn runtime(ui: Weak<ModelCenterWindow>, runtimes_dir: PathBuf) -> Self {
        let package = builtin_runtime_catalog().into_iter().next();
        Self::new(ui, runtimes_dir, Package::Runtime(package))
    }

    pub fn layout(ui: Weak<ModelCenterWindow>, models_dir: PathBuf) -> Self {
        Self::new(ui, models_dir, Package::Layout(builtin_layout_package()))
    }

    pub fn text(ui: Weak<ModelCenterWindow>, models_dir: PathBuf) -> Self {
        Self::new(ui, models_dir, Package::Text(builtin_text_package()))
    }

    fn new(ui: Weak<ModelCenterWindow>, directory: PathBuf, package: Package) -> Self {
        Self {
            ui,
            directory,
            package,
            state: Arc::new(Mutex::new(InstallState::default())),
        }
    }

    pub fn wire_vlm(&self, ui: &ModelCenterWindow) {
        self.refresh();
        let controller = self.clone();
        ui.on_install_requested(move || controller.start_install());
        let controller = self.clone();
        ui.on_cancel_requested(move || controller.cancel_install());
        let controller = self.clone();
        ui.on_remove_requested(move || controller.remove_package());
    }

    pub fn wire_runtime(&self, ui: &ModelCenterWindow) {
        self.refresh();
        let controller = self.clone();
        ui.on_runtime_install_requested(move || controller.start_install());
        let controller = self.clone();
        ui.on_runtime_cancel_requested(move || controller.cancel_install());
        let controller = self.clone();
        ui.on_runtime_remove_requested(move || controller.remove_package());
    }

    pub fn wire_layout(&self, ui: &ModelCenterWindow) {
        self.refresh();
        let controller = self.clone();
        ui.on_layout_install_requested(move || controller.start_install());
        let controller = self.clone();
        ui.on_layout_cancel_requested(move || controller.cancel_install());
        let controller = self.clone();
        ui.on_layout_remove_requested(move || controller.remove_package());
    }

    pub fn wire_text(&self, ui: &ModelCenterWindow) {
        self.refresh();
        let controller = self.clone();
        ui.on_text_install_requested(move || controller.start_install());
        let controller = self.clone();
        ui.on_text_cancel_requested(move || controller.cancel_install());
        let controller = self.clone();
        ui.on_text_remove_requested(move || controller.remove_package());
    }

    pub fn wire_close_requested(ui: &ModelCenterWindow) {
        let weak = ui.as_weak();
        ui.on_close_requested(move || close_model_center(&weak));
        let weak = ui.as_weak();
        ui.window().on_close_requested(move || {
            close_model_center(&weak);
            slint::CloseRequestResponse::HideWindow
        });
    }

    pub fn refresh(&self) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        let kind = self.package.kind();
        if let Package::Runtime(package) = &self.package {
            ui.set_runtime_available(package.is_some());
            let Some(package) = package else {
                ui.set_runtime_name("llama.cpp 运行时".into());
                ui.set_runtime_description("当前平台暂未提供内置运行时包。".into());
                ui.set_runtime_metadata("".into());
                ui.set_runtime_installed(false);
                ui.set_runtime_busy(false);
                ui.set_runtime_status(
                    "请手动安装 llama-server，并设置 LOCALOCR_LLAMA_SERVER。".into(),
                );
                return;
            };
            ui.set_runtime_name(package.display_name.clone().into());
            ui.set_runtime_description(package.description.clone().into());
            ui.set_runtime_metadata(
                format!(
                    "许可证：{} · 下载包：{:.1} MB · {}",
                    package.license,
                    package.size_bytes as f64 / 1_000_000.0,
                    package.version
                )
                .into(),
            );
        }
        let installed = match &self.package {
            Package::Text(package) => TextModelManager::new(&self.directory)
                .ok()
                .and_then(|manager| manager.installed_model(&package.id))
                .is_some(),
            Package::Layout(package) => LayoutModelManager::new(&self.directory)
                .ok()
                .and_then(|manager| manager.installed_model(&package.id))
                .is_some(),
            Package::Vlm(package) => ModelManager::new(&self.directory)
                .ok()
                .and_then(|manager| manager.installed_package(&package.id))
                .is_some(),
            Package::Runtime(Some(package)) => RuntimeManager::new(&self.directory)
                .ok()
                .and_then(|manager| manager.installed_runtime(&package.id))
                .is_some(),
            Package::Runtime(None) => false,
        };
        let busy = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_busy();

        match &self.package {
            Package::Text(package) => {
                ui.set_text_name(package.display_name.clone().into());
                ui.set_text_description(package.description.clone().into());
                ui.set_text_metadata(
                    format!(
                        "许可证：{} · 模型文件：{:.1} MB · 位置：LOCALOCR_MODEL_DIR",
                        package.license,
                        package.total_size_bytes() as f64 / 1_000_000.0
                    )
                    .into(),
                );
            }
            Package::Layout(package) => {
                ui.set_layout_name(package.display_name.clone().into());
                ui.set_layout_description(package.description.clone().into());
                ui.set_layout_metadata(
                    format!(
                        "许可证：{} · 模型文件：{:.1} MB",
                        package.license,
                        package.size_bytes as f64 / 1_000_000.0
                    )
                    .into(),
                );
            }
            Package::Vlm(package) => {
                ui.set_model_name(package.display_name.clone().into());
                ui.set_model_description(package.description.clone().into());
                ui.set_license_text(format!("许可证：{}", package.license).into());
                ui.set_size_text(
                    format!(
                        "模型文件：{:.2} GB",
                        package.total_size_bytes() as f64 / 1_000_000_000.0
                    )
                    .into(),
                );
                ui.set_hardware_text(
                    format!(
                        "建议至少 {} GB 内存；仅公式、表格和手写任务启动 llama-server。",
                        package.min_memory_gb
                    )
                    .into(),
                );
            }
            Package::Runtime(_) => {}
        }
        set_installed(&ui, kind, installed);
        set_busy(&ui, kind, busy);
        if !busy {
            if installed {
                set_progress(&ui, kind, 100.0);
            }
            set_status(&ui, kind, idle_status(kind, installed));
        }
    }

    pub(crate) fn start_install(&self) {
        if matches!(&self.package, Package::Runtime(None)) {
            return;
        }
        let Some((generation, cancelled)) = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .begin_install()
        else {
            return;
        };
        let kind = self.package.kind();
        if let Some(ui) = self.ui.upgrade() {
            set_busy(&ui, kind, true);
            set_progress(&ui, kind, 0.0);
            set_status(&ui, kind, connecting_status(kind));
        }

        let controller = self.clone();
        let kind = self.package.kind();
        let directory = self.directory.clone();
        let package = self.package.clone();
        let spawn_result = thread::Builder::new()
            .name(download_thread_name(kind).to_string())
            .spawn(move || {
                let result = match package {
                    Package::Text(package) => TextModelManager::new(&directory)
                        .and_then(|manager| {
                            manager.install(&package, &cancelled, |progress| {
                                let percent = progress.percent() as f32;
                                let status = model_progress_status(kind, &progress);
                                controller.publish_progress(generation, percent, status);
                            })
                        })
                        .map(|_| ())
                        .map_err(InstallFailure::from),
                    Package::Layout(package) => LayoutModelManager::new(&directory)
                        .and_then(|manager| {
                            manager.install(&package, &cancelled, |progress| {
                                let percent = progress.percent() as f32;
                                let status = layout_progress_status(&progress);
                                controller.publish_progress(generation, percent, status);
                            })
                        })
                        .map(|_| ())
                        .map_err(InstallFailure::from),
                    Package::Vlm(package) => ModelManager::new(&directory)
                        .and_then(|manager| {
                            manager.install_model(&package, &cancelled, |progress| {
                                let percent = progress.percent() as f32;
                                let status = model_progress_status(kind, &progress);
                                controller.publish_progress(generation, percent, status);
                            })
                        })
                        .map(|_| ())
                        .map_err(InstallFailure::from),
                    Package::Runtime(Some(package)) => RuntimeManager::new(&directory)
                        .and_then(|manager| {
                            manager.install_runtime(&package, &cancelled, |progress| {
                                let percent = progress.percent() as f32;
                                let status = runtime_progress_status(&progress);
                                controller.publish_progress(generation, percent, status);
                            })
                        })
                        .map(|_| ())
                        .map_err(InstallFailure::from),
                    Package::Runtime(None) => return,
                };
                controller.finish_install(generation, result);
            });
        if let Err(error) = spawn_result {
            self.finish_install(
                generation,
                Err(InstallFailure::Failed(format!("无法启动下载线程：{error}"))),
            );
        }
    }

    fn publish_progress(&self, generation: u64, percent: f32, status: String) {
        let is_current = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_current(generation);
        if !is_current {
            return;
        }
        let kind = self.package.kind();
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            set_progress(&ui, kind, percent);
            set_status(&ui, kind, &status);
        });
    }

    fn finish_install(&self, generation: u64, result: Result<(), InstallFailure>) {
        let is_current = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .finish(generation);
        if !is_current {
            return;
        }
        let kind = self.package.kind();
        let (installed, status) = match result {
            Ok(()) => (true, success_status(kind).to_string()),
            Err(InstallFailure::Cancelled) => (false, cancelled_status(kind).to_string()),
            Err(InstallFailure::Failed(error)) => {
                (false, format!("{}{error}", failure_prefix(kind)))
            }
        };
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            set_installed(&ui, kind, installed);
            set_busy(&ui, kind, false);
            set_status(&ui, kind, &status);
            if installed {
                set_progress(&ui, kind, 100.0);
            }
            ui.invoke_dependencies_changed();
        });
    }

    fn cancel_install(&self) {
        let Some(cancel) = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .cancel_token()
        else {
            return;
        };
        cancel.store(true, Ordering::Release);
        if let Some(ui) = self.ui.upgrade() {
            set_status(
                &ui,
                self.package.kind(),
                cancelling_status(self.package.kind()),
            );
        }
    }

    fn remove_package(&self) {
        if matches!(&self.package, Package::Runtime(None)) {
            return;
        }
        let Some(generation) = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .begin_remove()
        else {
            return;
        };
        let kind = self.package.kind();
        if let Some(ui) = self.ui.upgrade() {
            set_busy(&ui, kind, true);
            set_status(&ui, kind, removing_status(kind));
        }

        let controller = self.clone();
        let directory = self.directory.clone();
        let package = self.package.clone();
        let spawn_result = thread::Builder::new()
            .name(remove_thread_name(kind).to_string())
            .spawn(move || {
                let result = match package {
                    Package::Text(package) => TextModelManager::new(&directory)
                        .and_then(|manager| manager.remove(&package))
                        .map_err(|error| error.to_string()),
                    Package::Layout(package) => LayoutModelManager::new(&directory)
                        .and_then(|manager| manager.remove(&package))
                        .map_err(|error| error.to_string()),
                    Package::Vlm(package) => ModelManager::new(&directory)
                        .and_then(|manager| manager.remove_model(&package))
                        .map_err(|error| error.to_string()),
                    Package::Runtime(Some(package)) => RuntimeManager::new(&directory)
                        .and_then(|manager| manager.remove_runtime(&package))
                        .map_err(|error| error.to_string()),
                    Package::Runtime(None) => return,
                };
                let is_current = controller
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .finish(generation);
                if !is_current {
                    return;
                }
                let _ = controller.ui.upgrade_in_event_loop(move |ui| {
                    set_busy(&ui, kind, false);
                    match result {
                        Ok(()) => {
                            set_installed(&ui, kind, false);
                            set_progress(&ui, kind, 0.0);
                            set_status(&ui, kind, removed_status(kind));
                        }
                        Err(error) => {
                            set_status(&ui, kind, &format!("删除失败：{error}"));
                        }
                    }
                    ui.invoke_dependencies_changed();
                });
            });
        if let Err(error) = spawn_result {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .finish(generation);
            if let Some(ui) = self.ui.upgrade() {
                set_busy(&ui, kind, false);
                set_status(&ui, kind, &format!("删除失败：无法启动删除线程：{error}"));
            }
        }
    }
}

fn close_model_center(weak: &Weak<ModelCenterWindow>) {
    if let Some(center) = weak.upgrade() {
        center.invoke_dependencies_changed();
        let _ = center.hide();
    }
}

fn model_progress_status(kind: PackageKind, progress: &ModelInstallProgress) -> String {
    let percent = progress.percent();
    match progress.stage {
        ModelInstallStage::Downloading if kind == PackageKind::Text => format!(
            "正在下载文字模型 {}/{}：{} · {:.1} / {:.1} MB · {percent}%",
            progress.file_index + 1,
            progress.file_count.max(1),
            progress.file_name,
            progress.package_downloaded_bytes as f64 / 1_000_000.0,
            progress.package_total_bytes as f64 / 1_000_000.0,
        ),
        ModelInstallStage::Downloading => format!(
            "正在下载 {}/{}：{} · {:.2} / {:.2} GB · {percent}%",
            progress.file_index + 1,
            progress.file_count.max(1),
            progress.file_name,
            progress.package_downloaded_bytes as f64 / 1_000_000_000.0,
            progress.package_total_bytes as f64 / 1_000_000_000.0,
        ),
        ModelInstallStage::Verifying => {
            format!("正在校验 {} 的 SHA-256…", progress.file_name)
        }
        ModelInstallStage::Complete if kind == PackageKind::Text => "文字模型安装完成".to_string(),
        ModelInstallStage::Complete => "模型安装完成".to_string(),
    }
}

fn layout_progress_status(progress: &localocr_core::LayoutInstallProgress) -> String {
    let percent = progress.percent();
    match progress.stage {
        LayoutInstallStage::Downloading => format!(
            "正在下载版面模型：{:.1} / {:.1} MB · {percent}%",
            progress.downloaded_bytes as f64 / 1_000_000.0,
            progress.total_bytes as f64 / 1_000_000.0
        ),
        LayoutInstallStage::Verifying => "正在校验版面模型 SHA-256…".to_string(),
        LayoutInstallStage::Complete => "版面模型安装完成".to_string(),
    }
}

fn runtime_progress_status(progress: &localocr_core::RuntimeInstallProgress) -> String {
    let percent = progress.percent();
    match progress.stage {
        RuntimeInstallStage::Downloading => format!(
            "正在下载 llama-server：{:.1} / {:.1} MB · {percent}%",
            progress.downloaded_bytes as f64 / 1_000_000.0,
            progress.total_bytes as f64 / 1_000_000.0
        ),
        RuntimeInstallStage::Verifying => "正在校验运行时压缩包 SHA-256…".to_string(),
        RuntimeInstallStage::Extracting => "正在解压并检查 llama-server.exe…".to_string(),
        RuntimeInstallStage::Complete => "运行时安装完成".to_string(),
    }
}

fn set_installed(ui: &ModelCenterWindow, kind: PackageKind, installed: bool) {
    match kind {
        PackageKind::Text => ui.set_text_installed(installed),
        PackageKind::Layout => ui.set_layout_installed(installed),
        PackageKind::Vlm => ui.set_installed(installed),
        PackageKind::Runtime => ui.set_runtime_installed(installed),
    }
}

fn set_busy(ui: &ModelCenterWindow, kind: PackageKind, busy: bool) {
    match kind {
        PackageKind::Text => ui.set_text_busy(busy),
        PackageKind::Layout => ui.set_layout_busy(busy),
        PackageKind::Vlm => ui.set_busy(busy),
        PackageKind::Runtime => ui.set_runtime_busy(busy),
    }
}

fn set_progress(ui: &ModelCenterWindow, kind: PackageKind, percent: f32) {
    match kind {
        PackageKind::Text => ui.set_text_progress(percent),
        PackageKind::Layout => ui.set_layout_progress(percent),
        PackageKind::Vlm => ui.set_progress_percent(percent),
        PackageKind::Runtime => ui.set_runtime_progress(percent),
    }
}

fn set_status(ui: &ModelCenterWindow, kind: PackageKind, status: &str) {
    match kind {
        PackageKind::Text => ui.set_text_status(status.into()),
        PackageKind::Layout => ui.set_layout_status(status.into()),
        PackageKind::Vlm => ui.set_status_text(status.into()),
        PackageKind::Runtime => ui.set_runtime_status(status.into()),
    }
}

fn idle_status(kind: PackageKind, installed: bool) -> &'static str {
    match (kind, installed) {
        (PackageKind::Text, true) => "文字模型已安装，识别时只读取本地文件，不会自动联网。",
        (PackageKind::Text, false) => {
            "文字识别与智能识别的轻量快速路径需要此模型；识别过程中不会自动下载。"
        }
        (PackageKind::Layout, true) => {
            "版面模型已安装，智能识别遇到结构信号时会加载它划分正文、公式和表格。"
        }
        (PackageKind::Layout, false) => {
            "智能识别的结构回退路径需要此模型；纯文字快速路径不会加载它。"
        }
        (PackageKind::Vlm, true) => "模型已安装。文字识别仍只使用 PP-OCRv6 ONNX。",
        (PackageKind::Vlm, false) => "尚未安装。下载支持断点续传，退出后可继续。",
        (PackageKind::Runtime, true) => "llama-server 已安装，公式、表格和手写任务可按需启动。",
        (PackageKind::Runtime, false) => "尚未安装 llama-server。识别任务不会自动下载运行时。",
    }
}

fn connecting_status(kind: PackageKind) -> &'static str {
    match kind {
        PackageKind::Text => "正在连接文字模型下载源…",
        PackageKind::Layout => "正在连接版面模型下载源…",
        PackageKind::Vlm => "正在连接下载源…",
        PackageKind::Runtime => "正在连接 llama.cpp 发布页…",
    }
}

fn cancelling_status(kind: PackageKind) -> &'static str {
    match kind {
        PackageKind::Text => "正在取消文字模型下载…",
        PackageKind::Layout => "正在取消版面模型下载…",
        PackageKind::Vlm => "正在取消下载并保留已下载部分…",
        PackageKind::Runtime => "正在取消运行时下载…",
    }
}

fn removing_status(kind: PackageKind) -> &'static str {
    match kind {
        PackageKind::Text => "正在删除文字模型文件…",
        PackageKind::Layout => "正在删除版面模型文件…",
        PackageKind::Vlm => "正在删除模型文件…",
        PackageKind::Runtime => "正在删除运行时文件…",
    }
}

fn success_status(kind: PackageKind) -> &'static str {
    match kind {
        PackageKind::Text => "文字模型安装完成，现在可以离线进行文字识别与智能识别纯文字快速路径。",
        PackageKind::Layout => "版面模型安装完成，智能识别现在可以处理公式、表格和复杂版面。",
        PackageKind::Vlm => "模型安装完成。公式、表格和手写任务现在可按需启动 VLM。",
        PackageKind::Runtime => "llama-server 安装完成，VLM 任务现在可以自动启动。",
    }
}

fn cancelled_status(kind: PackageKind) -> &'static str {
    match kind {
        PackageKind::Runtime => "运行时下载已取消；已下载部分保留，下次会继续。",
        _ => "下载已取消；已下载部分保留，下次会从断点继续。",
    }
}

fn failure_prefix(kind: PackageKind) -> &'static str {
    match kind {
        PackageKind::Text => "文字模型安装失败：",
        PackageKind::Layout => "版面模型安装失败：",
        PackageKind::Vlm => "安装失败：",
        PackageKind::Runtime => "运行时安装失败：",
    }
}

fn removed_status(kind: PackageKind) -> &'static str {
    match kind {
        PackageKind::Text => "文字模型已删除。",
        PackageKind::Layout => "版面模型已删除。",
        PackageKind::Vlm => "模型已删除。",
        PackageKind::Runtime => "llama-server 已删除。",
    }
}

fn download_thread_name(kind: PackageKind) -> &'static str {
    match kind {
        PackageKind::Text => "localocr-text-model-download",
        PackageKind::Layout => "localocr-layout-download",
        PackageKind::Vlm => "localocr-model-download",
        PackageKind::Runtime => "localocr-runtime-download",
    }
}

fn remove_thread_name(kind: PackageKind) -> &'static str {
    match kind {
        PackageKind::Text => "localocr-text-model-remove",
        PackageKind::Layout => "localocr-layout-remove",
        PackageKind::Vlm => "localocr-model-remove",
        PackageKind::Runtime => "localocr-runtime-remove",
    }
}

#[cfg(test)]
mod tests {
    use super::InstallState;

    #[test]
    fn install_and_remove_are_mutually_exclusive() {
        let mut state = InstallState::default();
        let (generation, _) = state.begin_install().expect("install should start");
        assert!(state.begin_install().is_none());
        assert!(state.begin_remove().is_none());
        assert!(state.finish(generation));

        let remove_generation = state.begin_remove().expect("remove should start");
        assert!(state.begin_install().is_none());
        assert!(state.cancel_token().is_none());
        assert!(state.finish(remove_generation));
    }

    #[test]
    fn cancellation_token_only_exists_during_install() {
        let mut state = InstallState::default();
        let (_, cancel) = state.begin_install().expect("install should start");
        let current = state.cancel_token().expect("install should be cancellable");
        current.store(true, std::sync::atomic::Ordering::Release);
        assert!(cancel.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn stale_operation_cannot_clear_newer_state() {
        let mut state = InstallState::default();
        let (first, _) = state.begin_install().expect("first install should start");
        assert!(state.finish(first));
        let (second, _) = state.begin_install().expect("second install should start");
        assert!(!state.finish(first));
        assert!(state.is_busy());
        assert!(state.finish(second));
        assert!(!state.is_busy());
    }
}
