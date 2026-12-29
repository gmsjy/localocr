use std::cell::RefCell;
use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use localocr_core::protocol::{
    PROTOCOL_VERSION, ProgressInfo, ProgressStage, WorkerErrorCode, WorkerEvent, WorkerRequest,
};
use localocr_core::{
    AppConfig, OcrCancellationToken, OcrError, OcrErrorKind, RecognitionMode, RecognitionResult,
    RecognitionRuntime,
};

#[derive(Default)]
struct ActiveJob {
    id: String,
    token: Option<OcrCancellationToken>,
}

struct SharedState {
    active: Mutex<Option<ActiveJob>>,
    pre_cancelled: Mutex<HashSet<String>>,
    closed: AtomicBool,
    shutdown: AtomicBool,
}

impl SharedState {
    fn new() -> Self {
        Self {
            active: Mutex::new(None),
            pre_cancelled: Mutex::new(HashSet::new()),
            closed: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
        }
    }

    fn cancel(&self, id: &str) {
        let active = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(active) = active.as_ref().filter(|active| active.id == id) {
            if let Some(token) = &active.token {
                token.cancel();
            }
            return;
        }
        drop(active);
        self.pre_cancelled
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id.to_string());
    }

    fn take_pre_cancelled(&self, id: &str) -> bool {
        self.pre_cancelled
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(id)
    }

    fn set_text_active(&self, job_id: &str, token: OcrCancellationToken) {
        *self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ActiveJob {
            id: job_id.to_string(),
            token: Some(token),
        });
    }

    fn set_vlm_active(&self, job_id: &str, token: OcrCancellationToken) {
        *self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ActiveJob {
            id: job_id.to_string(),
            token: Some(token),
        });
    }

    fn clear_active(&self) {
        *self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

enum Incoming {
    Request(WorkerRequest),
    Invalid(String),
    Closed,
}

fn main() {
    let idle_timeout = idle_timeout();
    let vlm_idle_timeout = vlm_idle_timeout();
    let config = AppConfig::from_env();
    let shared = Arc::new(SharedState::new());
    let (incoming_tx, incoming_rx) = mpsc::channel::<Incoming>();
    spawn_input_reader(incoming_tx, Arc::clone(&shared));

    let stdout = io::stdout();
    let mut output = BufWriter::new(stdout.lock());
    let runtime = Arc::new(Mutex::new(RecognitionRuntime::new(config.clone())));
    let mut idle_deadline = Instant::now() + idle_timeout;

    loop {
        let vlm_running = {
            let mut runtime = runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            runtime.stop_idle_vlm(vlm_idle_timeout);
            runtime.vlm_server_running()
        };
        let remaining = idle_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let wait = if vlm_running {
            remaining.min(Duration::from_millis(250))
        } else {
            remaining
        };
        let incoming = match incoming_rx.recv_timeout(wait) {
            Ok(incoming) => {
                idle_deadline = Instant::now() + idle_timeout;
                incoming
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };

        match incoming {
            Incoming::Request(WorkerRequest::Hello { protocol, .. }) => {
                if protocol != PROTOCOL_VERSION {
                    write_event(
                        &mut output,
                        &WorkerEvent::Error {
                            id: String::new(),
                            code: WorkerErrorCode::InvalidRequest,
                            message: format!(
                                "unsupported protocol {protocol}; worker expects {PROTOCOL_VERSION}"
                            ),
                            retryable: false,
                        },
                    );
                    break;
                }
                write_event(
                    &mut output,
                    &WorkerEvent::Hello {
                        protocol: PROTOCOL_VERSION,
                        worker: format!("localocr-worker/{}", env!("CARGO_PKG_VERSION")),
                        capabilities: vec![
                            "text".to_string(),
                            "vlm".to_string(),
                            "stream".to_string(),
                            "cancel".to_string(),
                        ],
                    },
                );
            }
            Incoming::Request(WorkerRequest::Recognize {
                id,
                mode,
                image_path,
            }) => {
                if shared.take_pre_cancelled(&id) {
                    write_error(
                        &mut output,
                        &id,
                        WorkerErrorCode::Cancelled,
                        "job was cancelled before it started",
                    );
                    continue;
                }

                if mode == RecognitionMode::Text {
                    run_text_job(&mut output, &shared, &runtime, &id, image_path);
                } else {
                    run_vlm_job(&mut output, &shared, &runtime, &id, mode, image_path);
                }
                shared.clear_active();
                idle_deadline = Instant::now() + idle_timeout;

                if shared.closed.load(Ordering::Acquire) {
                    break;
                }
            }
            Incoming::Request(WorkerRequest::Cancel { .. })
            | Incoming::Request(WorkerRequest::Shutdown) => {
                if shared.shutdown.load(Ordering::Acquire) {
                    break;
                }
            }
            Incoming::Request(WorkerRequest::Warmup { id }) => {
                let result = {
                    let mut runtime = runtime
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    runtime.warmup_text_model()
                };
                match result {
                    Ok(()) => write_event(&mut output, &WorkerEvent::WarmedUp { id }),
                    Err(error) => write_ocr_error(&mut output, &id, &error),
                }
                idle_deadline = Instant::now() + idle_timeout;
            }
            Incoming::Invalid(message) => {
                write_error(&mut output, "", WorkerErrorCode::InvalidRequest, &message);
            }
            Incoming::Closed => break,
        }
    }
}

fn run_text_job(
    output: &mut BufWriter<io::StdoutLock<'_>>,
    shared: &SharedState,
    runtime: &Arc<Mutex<RecognitionRuntime>>,
    job_id: &str,
    image_path: PathBuf,
) {
    let token = OcrCancellationToken::new();
    shared.set_text_active(job_id, token.clone());

    let mut runtime = runtime
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let stage = if runtime.text_model_loaded() {
        ProgressStage::Recognizing
    } else {
        ProgressStage::LoadingModel
    };
    write_progress(output, job_id, stage);

    match runtime.recognize_with_progress(RecognitionMode::Text, &image_path, &token, &mut |info| {
        write_progress_info(output, job_id, &info)
    }) {
        Ok(result) => write_result(output, job_id, result),
        Err(error) => write_ocr_error(output, job_id, &error),
    }
}

fn run_vlm_job(
    output: &mut BufWriter<io::StdoutLock<'_>>,
    shared: &SharedState,
    runtime: &Arc<Mutex<RecognitionRuntime>>,
    job_id: &str,
    mode: RecognitionMode,
    image_path: PathBuf,
) {
    let token = OcrCancellationToken::new();
    shared.set_vlm_active(job_id, token.clone());
    write_progress(output, job_id, ProgressStage::StartingVlm);

    let mut runtime = runtime
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if token.is_cancelled() {
        runtime.stop_vlm();
    }
    let output = RefCell::new(output);
    let result = runtime.recognize_with_stream(
        mode,
        &image_path,
        &token,
        &mut |info| {
            let mut output = output.borrow_mut();
            write_progress_info(&mut output, job_id, &info);
        },
        &mut |delta| {
            let mut output = output.borrow_mut();
            write_partial(&mut output, job_id, delta);
        },
    );
    let mut output = output.into_inner();
    let should_stop_vlm = token.is_cancelled() || matches!(result, Err(OcrError::Timeout(_)));
    if should_stop_vlm {
        runtime.stop_vlm();
    }
    match result {
        Ok(result) => write_result(&mut output, job_id, result),
        Err(error) => write_ocr_error(&mut output, job_id, &error),
    }
}

fn spawn_input_reader(sender: mpsc::Sender<Incoming>, shared: Arc<SharedState>) {
    thread::Builder::new()
        .name("localocr-worker-stdin".to_string())
        .spawn(move || {
            let stdin = io::stdin();
            let reader = BufReader::new(stdin.lock());
            for line in reader.lines() {
                let line = match line {
                    Ok(line) => line,
                    Err(error) => {
                        let _ = sender
                            .send(Incoming::Invalid(format!("failed to read stdin: {error}")));
                        break;
                    }
                };
                if line.trim().is_empty() {
                    continue;
                }

                match serde_json::from_str::<WorkerRequest>(&line) {
                    Ok(WorkerRequest::Cancel { id }) => shared.cancel(&id),
                    Ok(WorkerRequest::Shutdown) => {
                        shared.shutdown.store(true, Ordering::Release);
                        if let Some(active) = shared
                            .active
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .as_ref()
                        {
                            if let Some(token) = &active.token {
                                token.cancel();
                            }
                        }
                        let _ = sender.send(Incoming::Request(WorkerRequest::Shutdown));
                    }
                    Ok(request) => {
                        if sender.send(Incoming::Request(request)).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = sender.send(Incoming::Invalid(format!(
                            "invalid worker request JSON: {error}"
                        )));
                    }
                }
            }

            shared.closed.store(true, Ordering::Release);
            if let Some(active) = shared
                .active
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_ref()
            {
                if let Some(token) = &active.token {
                    token.cancel();
                }
            }
            let _ = sender.send(Incoming::Closed);
        })
        .expect("failed to spawn worker stdin reader");
}

fn idle_timeout() -> Duration {
    let seconds = std::env::var("LOCALOCR_WORKER_IDLE_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(90)
        .max(1);
    Duration::from_secs(seconds)
}

fn vlm_idle_timeout() -> Duration {
    let seconds = std::env::var("LOCALOCR_VLM_IDLE_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(180)
        .max(5);
    Duration::from_secs(seconds)
}

fn write_progress(output: &mut BufWriter<io::StdoutLock<'_>>, job_id: &str, stage: ProgressStage) {
    write_event(
        output,
        &WorkerEvent::Progress {
            id: job_id.to_string(),
            stage,
            current: None,
            total: None,
            detail: None,
        },
    );
}

fn write_progress_info(
    output: &mut BufWriter<io::StdoutLock<'_>>,
    job_id: &str,
    info: &ProgressInfo,
) {
    write_event(
        output,
        &WorkerEvent::Progress {
            id: job_id.to_string(),
            stage: info.stage,
            current: info.current,
            total: info.total,
            detail: info.detail.clone(),
        },
    );
}

fn write_result(
    output: &mut BufWriter<io::StdoutLock<'_>>,
    job_id: &str,
    document: RecognitionResult,
) {
    write_event(
        output,
        &WorkerEvent::Result {
            id: job_id.to_string(),
            document,
        },
    );
}

fn write_partial(output: &mut BufWriter<io::StdoutLock<'_>>, job_id: &str, delta: &str) {
    write_event(
        output,
        &WorkerEvent::Partial {
            id: job_id.to_string(),
            delta: delta.to_string(),
        },
    );
}

fn write_error(
    output: &mut BufWriter<io::StdoutLock<'_>>,
    job_id: &str,
    code: WorkerErrorCode,
    message: &str,
) {
    let retryable = code.retryable();
    write_event(
        output,
        &WorkerEvent::Error {
            id: job_id.to_string(),
            code,
            message: message.to_string(),
            retryable,
        },
    );
}

fn write_ocr_error(output: &mut BufWriter<io::StdoutLock<'_>>, job_id: &str, error: &OcrError) {
    let code = ocr_error_code(error);
    write_error(output, job_id, code, &error.to_string());
}

fn ocr_error_code(error: &OcrError) -> WorkerErrorCode {
    match error {
        OcrError::Cancelled => WorkerErrorCode::Cancelled,
        OcrError::RapidOcr(error) => match error.kind() {
            OcrErrorKind::Cancelled => WorkerErrorCode::Cancelled,
            OcrErrorKind::Configuration => WorkerErrorCode::InvalidRequest,
            OcrErrorKind::Model => WorkerErrorCode::ModelLoad,
            OcrErrorKind::Runtime => WorkerErrorCode::EngineUnavailable,
            OcrErrorKind::InvalidInput => WorkerErrorCode::ImageInvalid,
            OcrErrorKind::InputLimit => WorkerErrorCode::ResourceLimit,
            _ => WorkerErrorCode::Internal,
        },
        OcrError::ReadImage { .. } | OcrError::UnsupportedImageFormat(_) | OcrError::Image(_) => {
            WorkerErrorCode::ImageInvalid
        }
        OcrError::Layout(_) => WorkerErrorCode::EngineUnavailable,
        OcrError::ModelMissing(_) => WorkerErrorCode::ModelMissing,
        OcrError::Timeout(_) => WorkerErrorCode::Timeout,
        OcrError::BuildRequest(_) | OcrError::VlmTransport(_) | OcrError::VlmHttp { .. } => {
            WorkerErrorCode::VlmUnavailable
        }
        OcrError::VlmResponse(_) => WorkerErrorCode::InvalidResponse,
    }
}

fn write_event(output: &mut BufWriter<io::StdoutLock<'_>>, event: &WorkerEvent) {
    match serde_json::to_writer(&mut *output, event) {
        Ok(()) => {
            let _ = output.write_all(b"\n");
            let _ = output.flush();
        }
        Err(error) => {
            eprintln!("failed to serialize worker event: {error}");
        }
    }
}
