use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use image::{DynamicImage, RgbaImage};
use localocr_core::RecognitionMode;
use localocr_core::RecognitionResult;
use localocr_core::protocol::{ProgressInfo, ProgressStage, WorkerErrorCode};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, Weak};

use crate::notification;
use crate::preview_controller::PreviewController;
use crate::settings::AppSettings;
use crate::window_focus::activate_window;
use crate::worker_process::{WorkerFailure, WorkerHandle};
use crate::{AppWindow, apply_result_text, error_message, mode_label, prepare_result_text};

static JOB_COUNTER: AtomicU64 = AtomicU64::new(1);
const PREVIEW_MAX_SIDE: u32 = 1000;

struct ControllerState {
    active: Option<ActiveJob>,
    pending: Option<QueuedJob>,
    last_job_id: Option<String>,
    last_result: Option<RecognitionResult>,
    rendered_text: Option<String>,
    last_image: Option<RgbaImage>,
    last_image_name: String,
    deferred_preview: Option<(RecognitionMode, String)>,
    capturing: bool,
}

struct ActiveJob {
    id: String,
    _resources: Arc<JobResources>,
    return_window: Option<isize>,
    quick_copy: bool,
}

struct QueuedJob {
    id: String,
    mode: RecognitionMode,
    display_name: String,
    input_path: PathBuf,
    resources: Arc<JobResources>,
    thumbnail_source: Option<RgbaImage>,
    return_window: Option<isize>,
    quick_copy: bool,
}

struct JobResources {
    job_dir: PathBuf,
}

impl Drop for JobResources {
    fn drop(&mut self) {
        cleanup_dir(&self.job_dir);
    }
}

pub enum CaptureStart {
    Started,
    AlreadyCapturing,
}

#[derive(Clone)]
pub struct AppController {
    ui: Weak<AppWindow>,
    worker: WorkerHandle,
    settings: Arc<RwLock<AppSettings>>,
    preview: PreviewController,
    state: Arc<Mutex<ControllerState>>,
}

impl AppController {
    pub fn new(
        ui: Weak<AppWindow>,
        worker: WorkerHandle,
        settings: Arc<RwLock<AppSettings>>,
        preview: PreviewController,
    ) -> Self {
        Self {
            ui,
            worker,
            settings,
            preview,
            state: Arc::new(Mutex::new(ControllerState {
                active: None,
                pending: None,
                last_job_id: None,
                last_result: None,
                rendered_text: None,
                last_image: None,
                last_image_name: String::new(),
                deferred_preview: None,
                capturing: false,
            })),
        }
    }

    fn quiet_feedback(&self) -> bool {
        self.settings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .quiet_feedback
    }

    fn notify(&self, text: &str) {
        let _ = notification::show("LocalOCR", text);
    }

    pub fn submit_path(&self, mode: RecognitionMode, source_path: PathBuf) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };

        let display_name = source_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("未命名图片")
            .to_string();
        let extension = source_path
            .extension()
            .and_then(|extension| extension.to_str())
            .filter(|extension| {
                matches!(
                    extension.to_ascii_lowercase().as_str(),
                    "png" | "jpg" | "jpeg" | "webp"
                )
            })
            .unwrap_or("png");

        let image = match image::open(&source_path) {
            Ok(image) => image.to_rgba8(),
            Err(error) => {
                set_status(&ui, &format!("读取图片失败：{error}"));
                return;
            }
        };
        let (job_id, job_dir) = new_job_workspace();
        let input_path = job_dir.join(format!("input.{extension}"));
        if let Err(error) = fs::copy(&source_path, &input_path) {
            cleanup_dir(&job_dir);
            set_status(&ui, &format!("准备图片失败：{error}"));
            return;
        }

        self.remember_input(&ui, &image, &display_name);
        let resources = Arc::new(JobResources { job_dir });
        self.enqueue_job(
            ui,
            mode,
            display_name,
            job_id,
            input_path,
            resources,
            Some(image),
            None,
            false,
        );
    }

    pub fn submit_image(&self, mode: RecognitionMode, image: RgbaImage, display_name: &str) {
        self.submit_image_with_return(mode, image, display_name, None, false);
    }

    pub fn submit_image_with_return(
        &self,
        mode: RecognitionMode,
        image: RgbaImage,
        display_name: &str,
        return_window: Option<isize>,
        quick_copy: bool,
    ) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };

        let (job_id, job_dir) = new_job_workspace();
        let input_path = job_dir.join("input.png");
        if let Err(error) = image.save_with_format(&input_path, image::ImageFormat::Png) {
            cleanup_dir(&job_dir);
            set_status(&ui, &format!("保存截图失败：{error}"));
            return;
        }

        self.remember_input(&ui, &image, display_name);
        let resources = Arc::new(JobResources { job_dir });
        self.enqueue_job(
            ui,
            mode,
            display_name.to_string(),
            job_id,
            input_path,
            resources,
            Some(image),
            return_window,
            quick_copy,
        );
    }

    fn remember_input(&self, ui: &AppWindow, image: &RgbaImage, display_name: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.last_image = Some(image.clone());
        state.last_image_name = display_name.to_string();
        drop(state);
        ui.set_has_image(true);
    }

    pub fn cancel_active(&self) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        let (active_id, pending) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (
                state.active.as_ref().map(|job| job.id.clone()),
                state.pending.take(),
            )
        };
        drop(pending);
        if let Some(id) = active_id {
            self.worker.cancel(&id);
            set_status(&ui, "正在取消识别任务…");
        } else {
            set_status(&ui, "已取消等待队列中的任务");
        }
    }

    pub fn is_busy(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .active
            .is_some()
    }

    pub fn begin_capture(&self) -> CaptureStart {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.capturing {
            return CaptureStart::AlreadyCapturing;
        }
        state.capturing = true;
        CaptureStart::Started
    }

    pub fn end_capture(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .capturing = false;
    }

    pub fn quick_return_enabled(&self) -> bool {
        self.settings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .screenshot_quick_return
    }

    pub fn text_quick_copy_enabled(&self) -> bool {
        self.settings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .text_quick_copy
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_job(
        &self,
        ui: AppWindow,
        mode: RecognitionMode,
        display_name: String,
        job_id: String,
        input_path: PathBuf,
        resources: Arc<JobResources>,
        thumbnail_source: Option<RgbaImage>,
        return_window: Option<isize>,
        quick_copy: bool,
    ) {
        let busy = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .active
            .is_some();
        if busy {
            let replaced = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.pending.replace(QueuedJob {
                    id: job_id,
                    mode,
                    display_name,
                    input_path,
                    resources,
                    thumbnail_source,
                    return_window,
                    quick_copy,
                })
            };
            drop(replaced);
            ui.set_status_text(
                format!(
                    "已将最新{}加入等待队列，当前任务完成后会自动开始",
                    mode_label(mode)
                )
                .into(),
            );
            return;
        }

        self.start_job_now(
            &ui,
            mode,
            display_name,
            job_id,
            input_path,
            resources,
            thumbnail_source,
            return_window,
            quick_copy,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn start_job_now(
        &self,
        ui: &AppWindow,
        mode: RecognitionMode,
        display_name: String,
        job_id: String,
        input_path: PathBuf,
        resources: Arc<JobResources>,
        thumbnail_source: Option<RgbaImage>,
        return_window: Option<isize>,
        quick_copy: bool,
    ) {
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.last_job_id = Some(job_id.clone());
            state.last_result = None;
            state.rendered_text = None;
            state.deferred_preview = None;
            state.active = Some(ActiveJob {
                id: job_id.clone(),
                _resources: Arc::clone(&resources),
                return_window,
                quick_copy,
            });

            ui.set_file_name(display_name.into());
            ui.set_has_image(true);
            ui.set_has_preview(false);
            ui.set_busy(true);
            ui.set_result_text("".into());
            ui.set_result_meta("".into());
            ui.set_warning_text("".into());
            ui.set_has_export(false);
            self.preview.reset();
            ui.set_result_mode("".into());
            ui.set_result_pane(0);
            ui.set_confirm_clear(false);
            ui.set_status_text(format!("正在执行{}，请稍候…", mode_label(mode)).into());

            spawn_thumbnail(
                self.ui.clone(),
                self.state.clone(),
                job_id.clone(),
                input_path.clone(),
                thumbnail_source,
                Arc::clone(&resources),
            );
            drop(state);

            let progress_ui = self.ui.clone();
            let completion_ui = self.ui.clone();
            let completion_controller = self.clone();
            let completion_resources = Arc::clone(&resources);
            let stream_text = Arc::new(Mutex::new(String::new()));
            let stream_updated_at = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1)));
            let partial_ui = self.ui.clone();
            let partial_controller = self.clone();
            let partial_job_id = job_id.clone();
            self.worker.submit(
                mode,
                input_path,
                move |stage| {
                    let message = progress_message(stage);
                    let _ = progress_ui.upgrade_in_event_loop(move |ui| {
                        if ui.get_busy() {
                            ui.set_status_text(message.into());
                        }
                    });
                },
                move |delta| {
                    if delta.is_empty() {
                        return;
                    }
                    let now = Instant::now();
                    let text = {
                        let mut buffer = stream_text
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        buffer.push_str(delta);
                        let mut updated_at = stream_updated_at
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if now.duration_since(*updated_at) < Duration::from_millis(80) {
                            return;
                        }
                        *updated_at = now;
                        buffer.clone()
                    };
                    let controller = partial_controller.clone();
                    let job_id = partial_job_id.clone();
                    let _ = partial_ui.upgrade_in_event_loop(move |ui| {
                        let active = controller
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .active
                            .as_ref()
                            .map(|job| job.id.clone());
                        if active.as_deref() == Some(job_id.as_str()) {
                            ui.set_result_text(text.into());
                            ui.set_result_meta("正在生成…".into());
                            ui.set_status_text("正在接收模型生成结果…".into());
                            ui.set_has_export(false);
                        }
                    });
                },
                move |result| {
                    let controller = completion_controller.clone();
                    let job_id = job_id.clone();
                    let _ = completion_ui.upgrade_in_event_loop(move |ui| {
                        controller.finish_job(&ui, &job_id, mode, result);
                        drop(completion_resources);
                    });
                },
            );
        }
    }

    pub fn clear_result(&self) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.last_result = None;
        state.rendered_text = None;
        state.deferred_preview = None;
        drop(state);
        ui.set_result_text("".into());
        ui.set_result_meta("".into());
        ui.set_warning_text("".into());
        ui.set_has_export(false);
        self.preview.reset();
        ui.set_result_mode("".into());
        ui.set_result_pane(0);
        ui.set_confirm_clear(false);
        ui.set_status_text("已清除识别结果；原图仍保留，可切换模式后重新识别".into());
    }

    pub fn clear_image(&self) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.active.is_some() {
                drop(state);
                set_status(&ui, "识别进行中，请先取消任务或等待完成");
                return;
            }
            state.last_job_id = None;
            state.last_result = None;
            state.rendered_text = None;
            state.deferred_preview = None;
            state.last_image = None;
            state.last_image_name.clear();
        }
        ui.set_file_name("尚未选择图片".into());
        ui.set_has_image(false);
        ui.set_has_preview(false);
        ui.set_preview(Image::default());
        ui.set_result_text("".into());
        ui.set_result_meta("".into());
        ui.set_warning_text("".into());
        ui.set_has_export(false);
        self.preview.reset();
        ui.set_result_mode("".into());
        ui.set_result_pane(0);
        ui.set_confirm_clear(false);
        ui.set_status_text("已清除当前图像".into());
    }

    pub fn retry_last(&self, mode: RecognitionMode) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        if self.is_busy() {
            set_status(&ui, "正在识别，请等待当前任务完成");
            return;
        }
        let input = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state
                .last_image
                .as_ref()
                .map(|image| (image.clone(), state.last_image_name.clone()))
        };
        let Some((image, display_name)) = input else {
            set_status(&ui, "没有可重新识别的图像，请先截屏、打开图片或粘贴截图");
            return;
        };
        self.submit_image(mode, image, &display_name);
    }

    pub fn export_latest(&self, preferred_extension: Option<&str>) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        let (result, rendered_text) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (state.last_result.clone(), state.rendered_text.clone())
        };
        let Some(result) = result else {
            set_status(&ui, "当前没有可导出的识别结果");
            return;
        };

        let current_text = ui.get_result_text().to_string();
        let document = if rendered_text.as_deref() == Some(current_text.as_str()) {
            result.document
        } else {
            localocr_core::RecognitionDocument::from_edited_text(
                result.mode,
                &result.document,
                &current_text,
            )
        };
        let default_name = default_export_name(preferred_extension, &document);
        let Some(path) = rfd::FileDialog::new()
            .set_title("导出识别结果")
            .set_file_name(default_name)
            .add_filter("Markdown", &["md", "markdown"])
            .add_filter("HTML", &["html", "htm"])
            .add_filter("CSV", &["csv"])
            .add_filter("TSV", &["tsv"])
            .add_filter("纯文本", &["txt"])
            .save_file()
        else {
            return;
        };
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("md")
            .to_ascii_lowercase();
        let format = match extension.as_str() {
            "html" | "htm" => localocr_core::ExportFormat::Html,
            "csv" => localocr_core::ExportFormat::Csv,
            "tsv" => localocr_core::ExportFormat::Tsv,
            "txt" => localocr_core::ExportFormat::PlainText,
            _ => localocr_core::ExportFormat::Markdown,
        };
        match localocr_core::export_document(&document, format)
            .map_err(|error| error.to_string())
            .and_then(|content| fs::write(&path, content).map_err(|error| error.to_string()))
        {
            Ok(()) => set_status(&ui, &format!("已导出到 {}", path.display())),
            Err(error) => set_status(&ui, &format!("导出失败：{error}")),
        }
    }
    fn finish_job(
        &self,
        ui: &AppWindow,
        job_id: &str,
        mode: RecognitionMode,
        result: Result<RecognitionResult, WorkerFailure>,
    ) {
        let finished = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.active.as_ref().is_some_and(|job| job.id == job_id) {
                state.active.take()
            } else {
                None
            }
        };

        let Some(job) = finished else {
            return;
        };
        let quick_copy = job.quick_copy;
        let quick_return = job.return_window.is_some();
        let copy_on_finish = quick_copy || quick_return;
        let defer_preview = copy_on_finish;
        let quiet_feedback = self.quiet_feedback();
        ui.set_busy(false);

        match result {
            Ok(result) => {
                let prepared = prepare_result_text(mode, &result);
                let rendered = prepared.text.clone();
                {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.last_result = Some(result.clone());
                    state.rendered_text = Some(rendered.clone());
                    state.deferred_preview = defer_preview.then(|| (mode, rendered.clone()));
                }
                let copied = copy_on_finish.then(|| copy_to_clipboard(&rendered));
                apply_result_text(ui, mode, &result, prepared, &self.preview, !defer_preview);
                ui.set_has_export(true);
                if let Some(copied) = copied {
                    if let Some(window) = job.return_window {
                        activate_window(window);
                    }
                    if copied {
                        ui.set_status_text(
                            if quick_copy {
                                "识别完成，结果已复制；打开主窗口可编辑"
                            } else {
                                "识别完成，结果已自动复制并返回原窗口"
                            }
                            .into(),
                        );
                        if quiet_feedback || (quick_copy && job.return_window.is_none()) {
                            self.notify(if quick_copy {
                                "已复制，点击这里编辑"
                            } else {
                                "已复制"
                            });
                        }
                    } else {
                        ui.set_status_text("识别完成，但自动复制失败，请打开主窗口手动复制".into());
                        if quiet_feedback {
                            self.notify("识别完成，但自动复制失败；点击提示或托盘图标查看");
                        }
                        let _ = ui.show();
                        self.flush_deferred_preview();
                    }
                } else {
                    ui.set_status_text(format!("{}完成", mode_label(mode)).into());
                    if quiet_feedback {
                        self.notify("识别完成，结果已保留");
                    } else {
                        let _ = ui.show();
                    }
                }
            }
            Err(failure) if failure.code == WorkerErrorCode::Cancelled => {
                {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.rendered_text = None;
                    state.deferred_preview = None;
                }
                ui.set_result_meta("已取消".into());
                ui.set_result_text("".into());
                ui.set_warning_text("".into());
                ui.set_has_export(false);
                self.preview.reset();
                ui.set_result_mode("".into());
                ui.set_result_pane(0);
                ui.set_confirm_clear(false);
                ui.set_status_text("识别任务已取消".into());
                if !copy_on_finish {
                    if quiet_feedback {
                        self.notify("识别已取消");
                    } else {
                        let _ = ui.show();
                    }
                }
            }
            Err(failure) => {
                {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.rendered_text = None;
                    state.deferred_preview = None;
                }
                ui.set_result_meta("识别失败".into());
                ui.set_result_text(error_message(mode, &failure.message).into());
                ui.set_warning_text("".into());
                ui.set_has_export(false);
                self.preview.reset();
                ui.set_result_mode("".into());
                ui.set_result_pane(0);
                ui.set_confirm_clear(false);
                ui.set_status_text("识别失败，请查看结果区提示".into());
                if quiet_feedback {
                    self.notify("识别失败，点击提示或托盘图标查看");
                } else {
                    let _ = ui.show();
                }
            }
        }
        drop(job);
        self.start_next_pending(ui);
    }

    pub fn flush_deferred_preview(&self) {
        let Some(_ui) = self.ui.upgrade() else {
            return;
        };
        let pending = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.deferred_preview.take()
        };
        if let Some((mode, text)) = pending
            && !text.trim().is_empty()
        {
            self.preview
                .request(mode, &text, crate::document_preview::PreviewSyntax::Latex);
        }
    }

    fn start_next_pending(&self, ui: &AppWindow) {
        let next = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.active.is_some() {
                return;
            }
            state.pending.take()
        };
        if let Some(job) = next {
            self.start_job_now(
                ui,
                job.mode,
                job.display_name,
                job.id,
                job.input_path,
                job.resources,
                job.thumbnail_source,
                job.return_window,
                job.quick_copy,
            );
        }
    }
}

fn copy_to_clipboard(text: &str) -> bool {
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_text(text.to_string()))
        .is_ok()
}

fn spawn_thumbnail(
    ui: Weak<AppWindow>,
    state: Arc<Mutex<ControllerState>>,
    job_id: String,
    input_path: PathBuf,
    source_image: Option<RgbaImage>,
    resources: Arc<JobResources>,
) {
    thread::Builder::new()
        .name("localocr-thumbnail".to_string())
        .spawn(move || {
            let thumbnail = match source_image {
                Some(image) => Ok(thumbnail_from_image(image)),
                None => load_thumbnail(&input_path),
            };
            drop(resources);
            let _ = ui.upgrade_in_event_loop(move |ui| {
                let is_latest = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .last_job_id
                    .as_deref()
                    == Some(job_id.as_str());
                if !is_latest {
                    return;
                }
                if let Ok((bytes, width, height)) = thumbnail {
                    let buffer =
                        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&bytes, width, height);
                    ui.set_preview(Image::from_rgba8(buffer));
                    ui.set_has_preview(true);
                }
            });
        })
        .ok();
}

fn load_thumbnail(path: &Path) -> Result<(Vec<u8>, u32, u32), String> {
    let image = image::open(path)
        .map_err(|error| error.to_string())?
        .to_rgba8();
    Ok(thumbnail_from_image(image))
}

fn thumbnail_from_image(image: RgbaImage) -> (Vec<u8>, u32, u32) {
    let (width, height) = image.dimensions();
    if width <= PREVIEW_MAX_SIDE && height <= PREVIEW_MAX_SIDE {
        return (image.into_raw(), width, height);
    }
    let thumbnail = DynamicImage::ImageRgba8(image)
        .thumbnail(PREVIEW_MAX_SIDE, PREVIEW_MAX_SIDE)
        .to_rgba8();
    let (width, height) = thumbnail.dimensions();
    (thumbnail.into_raw(), width, height)
}

fn progress_message(progress: ProgressInfo) -> String {
    if let (Some(current), Some(total)) = (progress.current, progress.total) {
        let label = match progress.detail.as_deref() {
            Some("formula") => "公式区域",
            Some("table") => "表格区域",
            _ => "结构化区域",
        };
        return format!("正在识别{label}（{current}/{total}）…");
    }
    match progress.stage {
        ProgressStage::LoadingModel => "正在加载文字 OCR 模型…".to_string(),
        ProgressStage::StartingVlm => "正在准备本地 VLM…".to_string(),
        ProgressStage::Recognizing => "正在识别图片内容…".to_string(),
    }
}

fn new_job_workspace() -> (String, PathBuf) {
    let counter = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let id = format!("ui-{}-{nonce}-{counter}", std::process::id());
    let dir = jobs_root().join(&id);
    if let Err(error) = fs::create_dir_all(&dir) {
        eprintln!("failed to create job directory {}: {error}", dir.display());
    }
    (id, dir)
}

pub fn jobs_root() -> PathBuf {
    std::env::temp_dir().join("LocalOCR").join("jobs")
}

pub fn cleanup_stale_jobs() {
    let root = jobs_root();
    if root.is_dir() {
        let _ = fs::remove_dir_all(&root);
    }
}

fn cleanup_dir(path: &Path) {
    let _ = fs::remove_dir_all(path);
}

fn set_status(ui: &AppWindow, message: &str) {
    ui.set_status_text(message.into());
}

fn default_export_name(
    preferred_extension: Option<&str>,
    document: &localocr_core::RecognitionDocument,
) -> &'static str {
    match preferred_extension {
        Some("md") => "localocr-result.md",
        Some("html") => "localocr-result.html",
        Some("txt") => "localocr-result.txt",
        Some(_) => "localocr-result.md",
        None if document.contains_table() => "localocr-table.html",
        None => "localocr-result.md",
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };
    use std::time::{SystemTime, UNIX_EPOCH};

    use localocr_core::{BlockContent, BlockRole, DocumentBlock, RecognitionDocument, parse_otsl};

    use image::RgbaImage;

    use super::{JobResources, PREVIEW_MAX_SIDE, default_export_name, thumbnail_from_image};

    static COUNTER: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn small_preview_image_is_reused_without_resampling() {
        let image = RgbaImage::from_fn(320, 200, |x, y| {
            image::Rgba([x as u8, y as u8, (x + y) as u8, 255])
        });
        let expected = image.clone().into_raw();

        let (bytes, width, height) = thumbnail_from_image(image);

        assert_eq!((width, height), (320, 200));
        assert_eq!(bytes, expected);
    }

    #[test]
    fn large_preview_image_fits_the_configured_limit() {
        let image = RgbaImage::new(2000, 1000);

        let (bytes, width, height) = thumbnail_from_image(image);

        assert_eq!((width, height), (PREVIEW_MAX_SIDE, 500));
        assert_eq!(bytes.len(), width as usize * height as usize * 4);
    }

    #[test]
    fn job_resources_remove_directory_after_last_handle_is_dropped() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "localocr-job-resource-test-{}-{nonce}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("input.png"), b"test").unwrap();

        let first = Arc::new(JobResources {
            job_dir: dir.clone(),
        });
        let second = Arc::clone(&first);
        drop(first);
        assert!(
            dir.is_dir(),
            "directory must survive while a handle remains"
        );
        drop(second);
        assert!(
            !dir.exists(),
            "directory must be removed with the last handle"
        );
    }

    #[test]
    fn automatic_export_prefers_html_when_a_document_contains_a_table() {
        let table = RecognitionDocument::single_page(vec![DocumentBlock {
            id: "table-1".into(),
            role: BlockRole::Table,
            bbox: None,
            content: BlockContent::Table(parse_otsl("<fcel>A<nl>").unwrap()),
            engine_id: "test".into(),
            warnings: Vec::new(),
        }]);
        let text = RecognitionDocument::single_page(vec![DocumentBlock {
            id: "text-1".into(),
            role: BlockRole::Text,
            bbox: None,
            content: BlockContent::Text {
                text: "plain".into(),
            },
            engine_id: "test".into(),
            warnings: Vec::new(),
        }]);

        assert_eq!(default_export_name(None, &table), "localocr-table.html");
        assert_eq!(default_export_name(None, &text), "localocr-result.md");
        assert_eq!(
            default_export_name(Some("md"), &table),
            "localocr-result.md"
        );
    }
}
