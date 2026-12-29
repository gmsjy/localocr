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
use slint::{Image, Rgba8Pixel, SharedPixelBuffer, Weak};

use crate::copy_formats::{table_payload_from_document, table_payload_from_text};
use crate::history::{HistoryStore, NewHistoryEntry};
use crate::notification;
use crate::paste;
use crate::preview_controller::PreviewController;
use crate::settings::AppSettings;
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

#[derive(Clone, Debug)]
pub struct JobDelivery {
    pub auto_copy: bool,
    pub auto_paste: bool,
    pub target_window: Option<isize>,
    pub keep_window_hidden: bool,
    pub history_image: bool,
    pub history_id: Option<String>,
}

impl JobDelivery {
    pub fn foreground_defaults(mode: RecognitionMode) -> Self {
        Self {
            auto_copy: false,
            auto_paste: false,
            target_window: None,
            keep_window_hidden: false,
            history_image: mode != RecognitionMode::Text,
            history_id: None,
        }
    }
}

struct ActiveJob {
    id: String,
    _resources: Arc<JobResources>,
    history_image: Option<RgbaImage>,
    delivery: JobDelivery,
    cancelling: bool,
}

struct QueuedJob {
    id: String,
    mode: RecognitionMode,
    display_name: String,
    input_path: PathBuf,
    resources: Arc<JobResources>,
    thumbnail_source: Option<RgbaImage>,
    history_image: Option<RgbaImage>,
    delivery: JobDelivery,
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
    history: Arc<HistoryStore>,
    history_listeners: Arc<Mutex<Vec<Box<dyn Fn() + Send + 'static>>>>,
}

impl AppController {
    pub fn new(
        ui: Weak<AppWindow>,
        worker: WorkerHandle,
        settings: Arc<RwLock<AppSettings>>,
        preview: PreviewController,
        history: Arc<HistoryStore>,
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
            history,
            history_listeners: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn settings_snapshot(&self) -> AppSettings {
        self.settings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn notify_public(&self, text: &str) {
        self.notify(text);
    }

    pub fn on_history_changed<F>(&self, callback: F)
    where
        F: Fn() + Send + 'static,
    {
        self.history_listeners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Box::new(callback));
    }

    pub fn notify_history_changed(&self) {
        let listeners = self
            .history_listeners
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        for listener in listeners.iter() {
            listener();
        }
    }

    pub fn add_clipboard_history(&self, text: String) {
        let (paused, limit) = self
            .settings
            .read()
            .map(|s| (s.history_paused, s.history_limit))
            .unwrap_or((false, 200));
        if paused {
            return;
        }
        let added = self.history.add(
            NewHistoryEntry {
                text,
                table_html: None,
                mode_key: "clipboard".into(),
                mode_label: "剪贴板文字".into(),
                engine: "外部复制".into(),
                is_ocr: false,
                image: None,
            },
            limit,
        );
        if added.is_some() {
            self.notify_history_changed();
        }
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
        self.enqueue_job(QueuedJob {
            id: job_id,
            mode,
            display_name,
            input_path,
            resources,
            thumbnail_source: Some(image),
            history_image: None,
            delivery: JobDelivery {
                history_image: false,
                ..JobDelivery::foreground_defaults(mode)
            },
        });
    }

    pub fn record_manual_copy(&self, text: &str) {
        let (paused, limit) = self
            .settings
            .read()
            .map(|s| (s.history_paused, s.history_limit))
            .unwrap_or((false, 200));
        if paused || text.trim().is_empty() {
            return;
        }
        let (image, mode_key, mode_label) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let key = state
                .last_result
                .as_ref()
                .map(|result| result.mode.key().to_string())
                .unwrap_or_else(|| "text".to_string());
            let label = RecognitionMode::from_key(&key)
                .map(mode_label)
                .unwrap_or("文字识别")
                .to_string();
            (state.last_image.clone(), key, label)
        };
        self.history.add(
            NewHistoryEntry {
                text: text.to_string(),
                table_html: table_payload_from_text(text).map(|p| p.html_fragment),
                mode_key,
                mode_label,
                engine: "手动复制".into(),
                is_ocr: true,
                image,
            },
            limit,
        );
        self.notify_history_changed();
    }

    /// Returns (html_fragment, tsv) from the latest structured result, honoring edits made in the result box.
    pub fn latest_table_payload(
        &self,
        current_text: &str,
    ) -> Option<crate::copy_formats::TablePayload> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(result) = state.last_result.as_ref() {
            let doc = if state.rendered_text.as_deref() == Some(current_text) {
                result.document.clone()
            } else {
                localocr_core::RecognitionDocument::from_edited_text(
                    result.mode,
                    &result.document,
                    current_text,
                )
            };
            if let Some(payload) = table_payload_from_document(&doc) {
                return Some(payload);
            }
        }
        drop(state);
        table_payload_from_text(current_text)
    }

    pub fn submit_image(&self, mode: RecognitionMode, image: RgbaImage, display_name: &str) {
        let delivery = JobDelivery {
            history_image: true,
            ..JobDelivery::foreground_defaults(mode)
        };
        self.submit_with_delivery(mode, image, display_name, delivery);
    }

    pub fn submit_with_delivery(
        &self,
        mode: RecognitionMode,
        image: RgbaImage,
        display_name: &str,
        delivery: JobDelivery,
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
        let history_image = delivery.history_image.then(|| image.clone());
        self.enqueue_job(QueuedJob {
            id: job_id,
            mode,
            display_name: display_name.to_string(),
            input_path,
            resources,
            thumbnail_source: Some(image),
            history_image,
            delivery,
        });
    }

    pub fn retry_history_entry(&self, history_id: &str, mode: RecognitionMode, open_main: bool) {
        let Some(item) = self.history.get(history_id) else {
            return;
        };
        let Some(image_path) = item.image_path else {
            return;
        };
        let Ok(image) = image::open(&image_path) else {
            return;
        };
        let image = image.to_rgba8();
        let config = localocr_core::AppConfig::from_env();
        let readiness = crate::preflight::check_mode(mode, &config);
        if !readiness.ready {
            if let Some(ui) = self.ui.upgrade() {
                if open_main {
                    crate::show_main_window(&ui, self);
                }
                ui.set_status_text(
                    format!("无法用{}重新识别：{}", mode_label(mode), readiness.message).into(),
                );
                self.notify(&format!("缺少{}依赖", mode_label(mode)));
            }
            return;
        }
        let delivery = JobDelivery {
            auto_copy: true,
            auto_paste: false,
            target_window: paste::external_foreground_window(),
            keep_window_hidden: !open_main,
            history_image: false,
            history_id: Some(history_id.to_string()),
        };
        self.submit_with_delivery(
            mode,
            image,
            &format!("历史重识 · {}", mode_label(mode)),
            delivery,
        );
        if open_main {
            if let Some(ui) = self.ui.upgrade() {
                crate::show_main_window(&ui, self);
            }
        }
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
        let (active_id, pending_count) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let active_id = match state.active.as_mut() {
                Some(job) if job.cancelling => return,
                Some(job) => {
                    job.cancelling = true;
                    Some(job.id.clone())
                }
                None => None,
            };
            let pending = state.pending.take();
            (active_id, pending.is_some())
        };
        if let Some(id) = active_id {
            self.worker.cancel(&id);
            ui.set_cancelling(true);
            if pending_count {
                set_status(&ui, "正在取消当前任务和等待中的任务…");
            } else {
                set_status(&ui, "正在取消识别任务…");
            }
        } else if pending_count {
            set_status(&ui, "已取消等待队列中的任务");
        } else {
            set_status(&ui, "当前没有正在进行的识别任务");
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

    fn enqueue_job(&self, job: QueuedJob) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        let busy = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .active
            .is_some();
        if busy {
            let mode = job.mode;
            let keep_hidden = job.delivery.keep_window_hidden;
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let replaced = state.pending.replace(job);
            drop(state);
            drop(replaced);
            if keep_hidden {
                self.notify("已排队一个最新识别任务，完成后自动复制结果");
            }
            ui.set_status_text(
                format!(
                    "已将最新{}加入等待队列，当前任务完成后会自动开始",
                    mode_label(mode)
                )
                .into(),
            );
            return;
        }
        self.start_job_now(&ui, job);
    }

    fn start_job_now(&self, ui: &AppWindow, job: QueuedJob) {
        let QueuedJob {
            id: job_id,
            mode,
            display_name,
            input_path,
            resources,
            thumbnail_source,
            history_image,
            delivery,
        } = job;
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
                history_image,
                delivery,
                cancelling: false,
            });

            ui.set_file_name(display_name.into());
            ui.set_has_image(true);
            ui.set_has_preview(false);
            ui.set_busy(true);
            ui.set_cancelling(false);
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
                job_id.clone(),
                mode,
                input_path,
                move |progress| {
                    let message = progress_message(progress);
                    let _ = progress_ui.upgrade_in_event_loop(move |ui| {
                        if ui.get_busy() && !ui.get_cancelling() {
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
                        if active.as_deref() == Some(job_id.as_str()) && !ui.get_cancelling() {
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

        let Some(mut job) = finished else {
            return;
        };
        let delivery = job.delivery.clone();
        let defer_preview = delivery.keep_window_hidden;
        ui.set_busy(false);
        ui.set_cancelling(false);

        match result {
            Ok(result) => {
                let prepared = prepare_result_text(mode, &result);
                let rendered = prepared.text.clone();
                let has_content = !result.text.trim().is_empty();
                {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.last_result = Some(result.clone());
                    state.rendered_text = Some(rendered.clone());
                    state.deferred_preview = defer_preview.then(|| (mode, rendered.clone()));
                }
                let table_html = table_payload_from_document(&result.document)
                    .or_else(|| table_payload_from_text(&rendered))
                    .map(|p| p.html_fragment);
                if let Some(history_id) = delivery.history_id.as_deref() {
                    self.history.update_recognition(
                        history_id,
                        &rendered,
                        table_html,
                        mode.key(),
                        mode_label(mode),
                        &result.engine,
                    );
                } else if has_content {
                    let limit = self.settings.read().map(|s| s.history_limit).unwrap_or(200);
                    self.history.add(
                        NewHistoryEntry {
                            text: rendered.clone(),
                            table_html,
                            mode_key: mode.key().to_string(),
                            mode_label: mode_label(mode).to_string(),
                            engine: result.engine.clone(),
                            is_ocr: true,
                            image: job.history_image.take(),
                        },
                        limit,
                    );
                }
                self.notify_history_changed();

                let should_copy = delivery.auto_copy || delivery.auto_paste;
                let copied = if should_copy && has_content {
                    let table_html_frag = table_payload_from_document(&result.document)
                        .or_else(|| table_payload_from_text(&rendered))
                        .map(|p| p.html_fragment);
                    copy_result_for_document(&rendered, table_html_frag.as_deref()).is_ok()
                } else {
                    false
                };
                let paste_target = if copied && delivery.auto_paste {
                    delivery.target_window
                } else {
                    None
                };
                if let Some(target) = paste_target {
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(60));
                        paste::paste_into_target(Some(target));
                    });
                }

                apply_result_text(ui, mode, &result, prepared, &self.preview, !defer_preview);
                ui.set_has_export(true);
                if has_content {
                    if delivery.auto_paste {
                        ui.set_status_text(
                            if paste_target.is_some() {
                                "识别完成，已复制并自动粘贴回原窗口"
                            } else {
                                "识别完成，已复制到剪贴板"
                            }
                            .into(),
                        );
                    } else if copied {
                        ui.set_status_text("识别完成，结果已复制到剪贴板".into());
                    } else if should_copy {
                        ui.set_status_text("识别完成，但自动复制失败，请手动复制".into());
                    }
                }
                if delivery.keep_window_hidden {
                    if copied {
                        self.notify("已复制到剪贴板，点击打开历史与重识");
                    } else if !has_content {
                        self.notify("未识别到文字，点击查看或换引擎重试");
                    } else if should_copy {
                        self.notify("识别完成但复制失败，点击打开历史记录");
                        crate::show_main_window(ui, self);
                        self.flush_deferred_preview();
                    }
                } else {
                    crate::show_main_window(ui, self);
                }
            }
            Err(failure) if job.cancelling || failure.code == WorkerErrorCode::Cancelled => {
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
                if delivery.keep_window_hidden {
                    self.notify("识别任务已取消");
                } else {
                    crate::show_main_window(ui, self);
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
                self.notify(&format!("{}识别失败，点击查看详情", mode_label(mode)));
                crate::show_main_window(ui, self);
            }
        }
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
            self.start_job_now(ui, job);
        }
    }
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

pub(crate) fn copy_result_for_document(
    text: &str,
    stored_html_fragment: Option<&str>,
) -> Result<bool, String> {
    if let Some(payload) = crate::copy_formats::table_payload_for_copy(text, stored_html_fragment) {
        paste::set_clipboard_table(&payload.html_fragment, &payload.tsv)?;
        return Ok(true);
    }
    paste::set_clipboard_text(text)?;
    Ok(true)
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
