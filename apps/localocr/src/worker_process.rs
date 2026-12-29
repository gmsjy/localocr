use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use localocr_core::RecognitionMode;
use localocr_core::RecognitionResult;
use localocr_core::protocol::{
    PROTOCOL_VERSION, ProgressInfo, WorkerErrorCode, WorkerEvent, WorkerRequest,
};

#[derive(Debug, Clone)]
pub struct WorkerFailure {
    pub code: WorkerErrorCode,
    pub message: String,
}

impl std::fmt::Display for WorkerFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl WorkerFailure {
    fn new(code: WorkerErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn cancelled() -> Self {
        Self::new(WorkerErrorCode::Cancelled, "任务已取消")
    }
}

type Completion = Box<dyn FnOnce(Result<RecognitionResult, WorkerFailure>) + Send + 'static>;
type ProgressCallback = Box<dyn Fn(ProgressInfo) + Send + 'static>;
type PartialCallback = Box<dyn Fn(&str) + Send + 'static>;

struct JobSpec {
    id: String,
    mode: RecognitionMode,
    image_path: PathBuf,
    on_progress: ProgressCallback,
    on_partial: PartialCallback,
    completion: Completion,
}

enum CommandMessage {
    Submit(JobSpec),
    Cancel { id: String },
    Reconfigure,
    Shutdown(Option<Sender<()>>),
    Warmup(Option<Sender<Result<(), WorkerFailure>>>),
}

enum StreamItem {
    Event(WorkerEvent),
    Fatal(String),
}

#[derive(Clone)]
pub struct WorkerHandle {
    sender: Sender<CommandMessage>,
    settings: Arc<WorkerSettings>,
}

#[derive(Debug, Clone, Copy)]
pub struct WorkerTuning {
    pub idle_seconds: u64,
    pub vlm_threads: u32,
    pub gpu_layers: i32,
}

struct WorkerSettings {
    idle_seconds: AtomicU64,
    vlm_threads: AtomicU32,
    gpu_layers: AtomicI32,
}

impl WorkerHandle {
    pub fn spawn(idle_timeout: Duration) -> Self {
        let (sender, receiver) = mpsc::channel::<CommandMessage>();
        let settings = Arc::new(WorkerSettings {
            idle_seconds: AtomicU64::new(idle_timeout.as_secs().max(1)),
            vlm_threads: AtomicU32::new(0),
            gpu_layers: AtomicI32::new(0),
        });
        let supervisor_settings = Arc::clone(&settings);
        thread::Builder::new()
            .name("localocr-worker-supervisor".to_string())
            .spawn(move || manager_loop(receiver, supervisor_settings))
            .expect("failed to spawn worker supervisor");

        Self { sender, settings }
    }

    pub fn update_runtime(&self, tuning: WorkerTuning) {
        self.settings
            .idle_seconds
            .store(tuning.idle_seconds.max(1), Ordering::Release);
        self.settings
            .vlm_threads
            .store(tuning.vlm_threads, Ordering::Release);
        self.settings
            .gpu_layers
            .store(tuning.gpu_layers, Ordering::Release);
        let _ = self.sender.send(CommandMessage::Reconfigure);
    }

    pub fn submit<F, P, Q>(
        &self,
        job_id: String,
        mode: RecognitionMode,
        image_path: PathBuf,
        on_progress: P,
        on_partial: Q,
        completion: F,
    ) -> String
    where
        F: FnOnce(Result<RecognitionResult, WorkerFailure>) + Send + 'static,
        P: Fn(ProgressInfo) + Send + 'static,
        Q: Fn(&str) + Send + 'static,
    {
        let id = job_id;
        let job = build_job(
            id.clone(),
            mode,
            image_path,
            on_progress,
            on_partial,
            completion,
        );
        if let Err(error) = self.sender.send(CommandMessage::Submit(job)) {
            if let CommandMessage::Submit(job) = error.0 {
                (job.completion)(Err(WorkerFailure::new(
                    WorkerErrorCode::EngineUnavailable,
                    "Worker supervisor is not running",
                )));
            }
        }
        id
    }

    pub fn cancel(&self, id: &str) {
        let _ = self
            .sender
            .send(CommandMessage::Cancel { id: id.to_string() });
    }

    pub fn shutdown(&self) {
        let _ = self.sender.send(CommandMessage::Shutdown(None));
    }

    pub fn warmup_blocking(&self, timeout: Duration) -> Result<(), WorkerFailure> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.sender
            .send(CommandMessage::Warmup(Some(reply_tx)))
            .map_err(|_| {
                WorkerFailure::new(
                    WorkerErrorCode::EngineUnavailable,
                    "Worker supervisor is not running",
                )
            })?;
        reply_rx
            .recv_timeout(timeout)
            .map_err(|_| WorkerFailure::new(WorkerErrorCode::Timeout, "Worker warmup timed out"))?
    }

    pub fn shutdown_blocking(&self, timeout: Duration) {
        let (ack_tx, ack_rx) = mpsc::channel();
        if self
            .sender
            .send(CommandMessage::Shutdown(Some(ack_tx)))
            .is_ok()
        {
            let _ = ack_rx.recv_timeout(timeout);
        }
    }
}

struct ChildSession {
    child: Child,
    stdin: ChildStdin,
    events: mpsc::Receiver<StreamItem>,
}

impl StreamItem {
    fn from_result(result: Result<StreamItem, RecvTimeoutError>) -> Option<Self> {
        match result {
            Ok(item) => Some(item),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(StreamItem::Fatal(
                "worker event channel disconnected".into(),
            )),
        }
    }
}

impl Drop for ChildSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn manager_loop(receiver: mpsc::Receiver<CommandMessage>, settings: Arc<WorkerSettings>) {
    let mut session: Option<ChildSession> = None;
    let mut active: Option<JobSpec> = None;
    let mut warmup_waiters: Vec<(String, Option<Sender<Result<(), WorkerFailure>>>)> = Vec::new();
    let mut queued_warmups: VecDeque<Option<Sender<Result<(), WorkerFailure>>>> = VecDeque::new();
    let mut pending: VecDeque<JobSpec> = VecDeque::new();
    let mut cancel_deadline: Option<Instant> = None;
    let mut restart_after_job = false;

    loop {
        while active.is_none() {
            let Some(reply) = queued_warmups.pop_front() else {
                break;
            };
            if !dispatch_warmup(&mut session, &settings, &mut warmup_waiters, reply) {
                session = None;
            }
        }

        if active.is_none() {
            if let Some(job) = pending.pop_front() {
                match ensure_session(&mut session, &settings) {
                    Ok(()) => match send_request(
                        session.as_mut().expect("session was just created"),
                        &WorkerRequest::Recognize {
                            id: job.id.clone(),
                            mode: job.mode,
                            image_path: job.image_path.clone(),
                        },
                    ) {
                        Ok(()) => {
                            active = Some(job);
                            cancel_deadline = None;
                        }
                        Err(failure) => {
                            (job.completion)(Err(failure));
                            session = None;
                        }
                    },
                    Err(failure) => {
                        (job.completion)(Err(failure));
                    }
                }
                continue;
            }

            poll_idle_session(&mut session, &mut warmup_waiters);
            match receiver.recv_timeout(Duration::from_millis(250)) {
                Ok(CommandMessage::Submit(job)) => pending.push_back(job),
                Ok(CommandMessage::Cancel { id }) => cancel_pending(&mut pending, &id),
                Ok(CommandMessage::Reconfigure) => {
                    fail_warmup_waiters(&mut warmup_waiters, "Worker reconfigured");
                    shutdown_session(session.as_mut())
                }
                Ok(CommandMessage::Warmup(reply)) => {
                    queued_warmups.push_back(reply);
                }
                Ok(CommandMessage::Shutdown(ack)) => {
                    fail_warmup_waiters(&mut warmup_waiters, "Worker shutting down");
                    for reply in queued_warmups.drain(..).flatten() {
                        let _ = reply.send(Err(WorkerFailure::cancelled()));
                    }
                    shutdown_session(session.as_mut());
                    if let Some(ack) = ack {
                        let _ = ack.send(());
                    }
                    break;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            continue;
        }

        let mut exit_requested = false;
        while let Ok(command) = receiver.try_recv() {
            match command {
                CommandMessage::Submit(job) => pending.push_back(job),
                CommandMessage::Warmup(reply) => {
                    queued_warmups.push_back(reply);
                }
                CommandMessage::Cancel { id } => {
                    let active_matches = active.as_ref().is_some_and(|job| job.id == id);
                    if active_matches {
                        let send_failed = match session.as_mut() {
                            Some(child_session) => send_request(
                                child_session,
                                &WorkerRequest::Cancel { id: id.clone() },
                            )
                            .is_err(),
                            None => true,
                        };
                        if send_failed {
                            if let Some(job) = active.take() {
                                (job.completion)(Err(WorkerFailure::cancelled()));
                            }
                            session = None;
                            cancel_deadline = None;
                            restart_after_job = false;
                        } else if cancel_deadline.is_none() {
                            cancel_deadline = Some(Instant::now() + Duration::from_secs(3));
                        }
                        if session.is_none() {
                            for job in pending.drain(..) {
                                (job.completion)(Err(WorkerFailure::cancelled()));
                            }
                        }
                    } else {
                        cancel_pending(&mut pending, &id);
                    }
                }
                CommandMessage::Reconfigure => {
                    restart_after_job = true;
                    fail_warmup_waiters(&mut warmup_waiters, "Worker reconfigured");
                }
                CommandMessage::Shutdown(ack) => {
                    fail_warmup_waiters(&mut warmup_waiters, "Worker shutting down");
                    for reply in queued_warmups.drain(..).flatten() {
                        let _ = reply.send(Err(WorkerFailure::cancelled()));
                    }
                    if let Some(job) = active.take() {
                        (job.completion)(Err(WorkerFailure::cancelled()));
                    }
                    for job in pending.drain(..) {
                        (job.completion)(Err(WorkerFailure::cancelled()));
                    }
                    shutdown_session(session.as_mut());
                    if let Some(ack) = ack {
                        let _ = ack.send(());
                    }
                    exit_requested = true;
                    break;
                }
            }
        }
        if exit_requested {
            break;
        }

        if cancel_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            fail_warmup_waiters(&mut warmup_waiters, "Worker cancelled");
            if let Some(job) = active.take() {
                (job.completion)(Err(WorkerFailure::cancelled()));
            }
            session = None;
            cancel_deadline = None;
            restart_after_job = false;
            continue;
        }

        let Some(session_ref) = session.as_ref() else {
            if let Some(job) = active.take() {
                (job.completion)(Err(WorkerFailure::new(
                    WorkerErrorCode::EngineUnavailable,
                    "Worker process is not available",
                )));
            }
            fail_warmup_waiters(&mut warmup_waiters, "Worker process is not available");
            continue;
        };

        let item =
            StreamItem::from_result(session_ref.events.recv_timeout(Duration::from_millis(25)));
        let Some(item) = item else {
            continue;
        };

        match item {
            StreamItem::Event(WorkerEvent::Progress {
                id,
                stage,
                current,
                total,
                detail,
            }) => {
                if let Some(job) = active.as_ref().filter(|job| job.id == id) {
                    (job.on_progress)(ProgressInfo {
                        stage,
                        current,
                        total,
                        detail,
                    });
                }
            }
            StreamItem::Event(WorkerEvent::Partial { id, delta }) => {
                if let Some(job) = active.as_ref().filter(|job| job.id == id) {
                    (job.on_partial)(&delta);
                }
            }
            StreamItem::Event(WorkerEvent::Result { id, document }) => {
                if active.as_ref().is_some_and(|job| job.id == id) {
                    if let Some(job) = active.take() {
                        (job.completion)(Ok(document));
                    }
                    cancel_deadline = None;
                    if restart_after_job {
                        fail_warmup_waiters(&mut warmup_waiters, "Worker restarting");
                        shutdown_session(session.as_mut());
                        restart_after_job = false;
                    }
                }
            }
            StreamItem::Event(WorkerEvent::Error {
                id,
                code,
                message,
                retryable: _,
            }) => {
                if let Some(index) = warmup_waiters.iter().position(|(wid, _)| *wid == id) {
                    let (_, reply) = warmup_waiters.remove(index);
                    if let Some(reply) = reply {
                        let _ = reply.send(Err(WorkerFailure { code, message }));
                    }
                    cancel_deadline = None;
                } else if active.as_ref().is_some_and(|job| job.id == id) {
                    if let Some(job) = active.take() {
                        (job.completion)(Err(WorkerFailure { code, message }));
                    }
                    cancel_deadline = None;
                    if restart_after_job {
                        fail_warmup_waiters(&mut warmup_waiters, "Worker restarting");
                        shutdown_session(session.as_mut());
                        restart_after_job = false;
                    }
                }
            }
            StreamItem::Event(WorkerEvent::WarmedUp { id }) => {
                if let Some(index) = warmup_waiters.iter().position(|(wid, _)| *wid == id) {
                    let (_, reply) = warmup_waiters.remove(index);
                    if let Some(reply) = reply {
                        let _ = reply.send(Ok(()));
                    }
                }
            }
            StreamItem::Event(WorkerEvent::Hello { .. }) => {}
            StreamItem::Fatal(message) => {
                fail_warmup_waiters(&mut warmup_waiters, &message);
                if let Some(job) = active.take() {
                    (job.completion)(Err(WorkerFailure::new(
                        WorkerErrorCode::EngineUnavailable,
                        message,
                    )));
                }
                session = None;
                cancel_deadline = None;
                restart_after_job = false;
            }
        }
    }

    fail_warmup_waiters(&mut warmup_waiters, "Worker supervisor exited");
    for reply in queued_warmups.drain(..).flatten() {
        let _ = reply.send(Err(WorkerFailure::cancelled()));
    }

    for job in pending.drain(..) {
        (job.completion)(Err(WorkerFailure::cancelled()));
    }
}

fn dispatch_warmup(
    session: &mut Option<ChildSession>,
    settings: &WorkerSettings,
    warmup_waiters: &mut Vec<(String, Option<Sender<Result<(), WorkerFailure>>>)>,
    reply: Option<Sender<Result<(), WorkerFailure>>>,
) -> bool {
    if ensure_session(session, settings).is_err() {
        if let Some(reply) = reply {
            let _ = reply.send(Err(WorkerFailure::new(
                WorkerErrorCode::EngineUnavailable,
                "Failed to start worker for warmup",
            )));
        }
        return false;
    }
    let id = format!(
        "__warmup-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(1)
    );
    let sent = send_request(
        session.as_mut().expect("session was just created"),
        &WorkerRequest::Warmup { id: id.clone() },
    );
    match sent {
        Ok(()) => {
            warmup_waiters.push((id, reply));
            true
        }
        Err(failure) => {
            if let Some(reply) = reply {
                let _ = reply.send(Err(failure));
            }
            false
        }
    }
}

fn fail_warmup_waiters(
    warmup_waiters: &mut Vec<(String, Option<Sender<Result<(), WorkerFailure>>>)>,
    message: &str,
) {
    for (_, reply) in warmup_waiters.drain(..) {
        if let Some(reply) = reply {
            let _ = reply.send(Err(WorkerFailure::new(
                WorkerErrorCode::EngineUnavailable,
                message,
            )));
        }
    }
}

fn build_job<F, P, Q>(
    id: String,
    mode: RecognitionMode,
    image_path: PathBuf,
    on_progress: P,
    on_partial: Q,
    completion: F,
) -> JobSpec
where
    F: FnOnce(Result<RecognitionResult, WorkerFailure>) + Send + 'static,
    P: Fn(ProgressInfo) + Send + 'static,
    Q: Fn(&str) + Send + 'static,
{
    JobSpec {
        id,
        mode,
        image_path,
        on_progress: Box::new(on_progress),
        on_partial: Box::new(on_partial),
        completion: Box::new(completion),
    }
}

fn ensure_session(
    session: &mut Option<ChildSession>,
    settings: &WorkerSettings,
) -> Result<(), WorkerFailure> {
    if let Some(existing) = session.as_mut() {
        match existing.child.try_wait() {
            Ok(Some(_)) => *session = None,
            Ok(None) => return Ok(()),
            Err(_) => *session = None,
        }
    }
    *session = Some(spawn_session(settings)?);
    Ok(())
}

fn spawn_session(settings: &WorkerSettings) -> Result<ChildSession, WorkerFailure> {
    let worker_path = worker_executable_path()?;
    let idle_seconds = settings.idle_seconds.load(Ordering::Acquire).max(1);
    let threads = settings.vlm_threads.load(Ordering::Acquire);
    let gpu_layers = settings.gpu_layers.load(Ordering::Acquire);
    let mut command = Command::new(&worker_path);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .env("LOCALOCR_WORKER_IDLE_SECONDS", idle_seconds.to_string());
    if threads > 0 {
        command.env("LOCALOCR_VLM_THREADS", threads.to_string());
    } else {
        command.env_remove("LOCALOCR_VLM_THREADS");
    }
    if gpu_layers > 0 {
        command.env("LOCALOCR_VLM_GPU_LAYERS", gpu_layers.to_string());
    } else {
        command.env_remove("LOCALOCR_VLM_GPU_LAYERS");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|error| {
        WorkerFailure::new(
            WorkerErrorCode::EngineUnavailable,
            format!("failed to start worker {}: {error}", worker_path.display()),
        )
    })?;

    let stdin = child.stdin.take().ok_or_else(|| {
        let _ = child.kill();
        WorkerFailure::new(
            WorkerErrorCode::EngineUnavailable,
            "worker stdin was not piped",
        )
    })?;
    let stdout = child.stdout.take().ok_or_else(|| {
        let _ = child.kill();
        WorkerFailure::new(
            WorkerErrorCode::EngineUnavailable,
            "worker stdout was not piped",
        )
    })?;

    let (event_tx, event_rx) = mpsc::channel::<StreamItem>();
    thread::Builder::new()
        .name("localocr-worker-stdout".to_string())
        .spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(line) if line.trim().is_empty() => continue,
                    Ok(line) => match serde_json::from_str::<WorkerEvent>(&line) {
                        Ok(event) => {
                            if event_tx.send(StreamItem::Event(event)).is_err() {
                                break;
                            }
                        }
                        Err(error) => {
                            let _ = event_tx.send(StreamItem::Fatal(format!(
                                "invalid worker event JSON: {error}"
                            )));
                            break;
                        }
                    },
                    Err(error) => {
                        let _ = event_tx.send(StreamItem::Fatal(format!(
                            "worker stdout read failed: {error}"
                        )));
                        break;
                    }
                }
            }
            let _ = event_tx.send(StreamItem::Fatal(
                "Worker process closed its output stream".into(),
            ));
        })
        .map_err(|error| {
            let _ = child.kill();
            WorkerFailure::new(
                WorkerErrorCode::EngineUnavailable,
                format!("failed to spawn worker stdout reader: {error}"),
            )
        })?;

    let mut session = ChildSession {
        child,
        stdin,
        events: event_rx,
    };
    send_request(
        &mut session,
        &WorkerRequest::Hello {
            protocol: PROTOCOL_VERSION,
            client: format!("localocr/{}", env!("CARGO_PKG_VERSION")),
        },
    )?;

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(WorkerFailure::new(
                WorkerErrorCode::Timeout,
                "Worker did not complete the protocol handshake",
            ));
        }
        match session.events.recv_timeout(remaining) {
            Ok(StreamItem::Event(WorkerEvent::Hello { protocol, .. }))
                if protocol == PROTOCOL_VERSION =>
            {
                return Ok(session);
            }
            Ok(StreamItem::Event(WorkerEvent::Error { message, .. })) => {
                return Err(WorkerFailure::new(WorkerErrorCode::InvalidRequest, message));
            }
            Ok(StreamItem::Event(_)) => {}
            Ok(StreamItem::Fatal(message)) => {
                return Err(WorkerFailure::new(
                    WorkerErrorCode::EngineUnavailable,
                    message,
                ));
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(WorkerFailure::new(
                    WorkerErrorCode::Timeout,
                    "Worker handshake timed out",
                ));
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(WorkerFailure::new(
                    WorkerErrorCode::EngineUnavailable,
                    "Worker closed before completing the handshake",
                ));
            }
        }
    }
}

fn worker_executable_path() -> Result<PathBuf, WorkerFailure> {
    let current = std::env::current_exe().map_err(|error| {
        WorkerFailure::new(
            WorkerErrorCode::EngineUnavailable,
            format!("failed to locate current executable: {error}"),
        )
    })?;
    let directory = current.parent().ok_or_else(|| {
        WorkerFailure::new(
            WorkerErrorCode::EngineUnavailable,
            "current executable has no parent directory",
        )
    })?;
    let name = if cfg!(windows) {
        "localocr-worker.exe"
    } else {
        "localocr-worker"
    };
    let path = directory.join(name);
    if path.is_file() {
        return Ok(path);
    }

    if directory.file_name().is_some_and(|name| name == "deps") {
        if let Some(parent) = directory.parent() {
            let candidate = parent.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    if let Ok(override_path) = std::env::var("LOCALOCR_WORKER_BIN") {
        let path = PathBuf::from(override_path);
        if path.is_file() {
            return Ok(path);
        }
    }

    Err(WorkerFailure::new(
        WorkerErrorCode::EngineUnavailable,
        format!(
            "worker executable not found at {}. Run `cargo build --workspace --bins` or set LOCALOCR_WORKER_BIN",
            path.display()
        ),
    ))
}

fn send_request(session: &mut ChildSession, request: &WorkerRequest) -> Result<(), WorkerFailure> {
    let mut bytes = serde_json::to_vec(request).map_err(|error| {
        WorkerFailure::new(
            WorkerErrorCode::Internal,
            format!("failed to serialize worker request: {error}"),
        )
    })?;
    bytes.push(b'\n');
    session
        .stdin
        .write_all(&bytes)
        .and_then(|_| session.stdin.flush())
        .map_err(|error| {
            WorkerFailure::new(
                WorkerErrorCode::EngineUnavailable,
                format!("failed to write to worker stdin: {error}"),
            )
        })
}

fn cancel_pending(pending: &mut VecDeque<JobSpec>, id: &str) {
    if let Some(index) = pending.iter().position(|job| job.id == id) {
        if let Some(job) = pending.remove(index) {
            (job.completion)(Err(WorkerFailure::cancelled()));
        }
    }
}

fn poll_idle_session(
    session: &mut Option<ChildSession>,
    warmup_waiters: &mut Vec<(String, Option<Sender<Result<(), WorkerFailure>>>)>,
) {
    let Some(current) = session.as_mut() else {
        return;
    };
    if let Ok(Some(_)) = current.child.try_wait() {
        fail_warmup_waiters(warmup_waiters, "Worker process exited");
        *session = None;
        return;
    }
    while let Ok(item) = current.events.try_recv() {
        match item {
            StreamItem::Event(WorkerEvent::WarmedUp { id }) => {
                complete_warmup(warmup_waiters, &id, Ok(()));
            }
            StreamItem::Event(WorkerEvent::Error {
                id, code, message, ..
            }) => {
                if warmup_waiters.iter().any(|(wid, _)| *wid == id) {
                    complete_warmup(warmup_waiters, &id, Err(WorkerFailure { code, message }));
                }
            }
            StreamItem::Fatal(message) => {
                fail_warmup_waiters(warmup_waiters, &message);
                *session = None;
                return;
            }
            StreamItem::Event(_) => {}
        }
    }
}

fn complete_warmup(
    warmup_waiters: &mut Vec<(String, Option<Sender<Result<(), WorkerFailure>>>)>,
    id: &str,
    result: Result<(), WorkerFailure>,
) {
    if let Some(index) = warmup_waiters.iter().position(|(wid, _)| wid == id) {
        let (_, reply) = warmup_waiters.remove(index);
        if let Some(reply) = reply {
            let _ = reply.send(result);
        }
    }
}

fn shutdown_session(session: Option<&mut ChildSession>) {
    if let Some(session) = session {
        let _ = send_request(session, &WorkerRequest::Shutdown);
        let deadline = Instant::now() + Duration::from_millis(400);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = session.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = session.child.kill();
        let _ = session.child.wait();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn job_spec_keeps_the_caller_supplied_id() {
        let job = super::build_job(
            "ui-123".to_string(),
            localocr_core::RecognitionMode::Text,
            std::path::PathBuf::from("sample.png"),
            |_| {},
            |_| {},
            |_| {},
        );
        assert_eq!(job.id, "ui-123");
    }
}
