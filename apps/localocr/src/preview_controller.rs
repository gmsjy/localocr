use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;

use localocr_core::RecognitionMode;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer, Weak};

use crate::AppWindow;
use crate::document_preview::{self, PreviewSyntax};

#[derive(Clone)]
pub struct PreviewController {
    ui: Weak<AppWindow>,
    sender: Sender<PreviewRequest>,
    latest_request: Arc<AtomicU64>,
}

struct PreviewRequest {
    id: u64,
    mode: RecognitionMode,
    text: String,
    syntax: PreviewSyntax,
}

struct PreviewPayload {
    pixels: SharedPixelBuffer<Rgba8Pixel>,
    aspect_ratio: f32,
    note: String,
    can_convert_typst: bool,
}

impl PreviewController {
    pub fn new(ui: Weak<AppWindow>) -> Self {
        let (sender, receiver) = mpsc::channel::<PreviewRequest>();
        let latest_request = Arc::new(AtomicU64::new(0));
        let worker_latest = Arc::clone(&latest_request);
        let worker_ui = ui.clone();
        thread::Builder::new()
            .name("localocr-preview-render".to_string())
            .spawn(move || {
                while let Ok(mut request) = receiver.recv() {
                    while let Ok(newer) = receiver.try_recv() {
                        request = newer;
                    }
                    if request.id != worker_latest.load(Ordering::Acquire) {
                        continue;
                    }
                    let preview = document_preview::render_preview(
                        request.mode,
                        &request.text,
                        request.syntax,
                    )
                    .and_then(|preview| {
                        Some(PreviewPayload {
                            pixels: preview.image.to_rgba8()?,
                            aspect_ratio: preview.aspect_ratio,
                            note: preview.note,
                            can_convert_typst: preview.can_convert_typst,
                        })
                    });
                    if request.id != worker_latest.load(Ordering::Acquire) {
                        continue;
                    }
                    let latest_request = Arc::clone(&worker_latest);
                    let _ = worker_ui.upgrade_in_event_loop(move |ui| {
                        if request.id == latest_request.load(Ordering::Acquire) {
                            apply_preview(&ui, preview);
                        }
                    });
                }
            })
            .expect("failed to start preview render thread");

        Self {
            ui,
            sender,
            latest_request,
        }
    }

    pub fn request(&self, mode: RecognitionMode, text: &str, syntax: PreviewSyntax) {
        if text.trim().is_empty() {
            self.reset();
            return;
        }
        let id = self.latest_request.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(ui) = self.ui.upgrade() {
            ui.set_preview_rendering(true);
            ui.set_document_preview_note("正在生成整页预览…".into());
        }
        let _ = self.sender.send(PreviewRequest {
            id,
            mode,
            text: text.to_string(),
            syntax,
        });
    }

    pub fn reset(&self) {
        self.latest_request.fetch_add(1, Ordering::AcqRel);
        if let Some(ui) = self.ui.upgrade() {
            clear_preview(&ui);
        }
    }
}

fn apply_preview(ui: &AppWindow, preview: Option<PreviewPayload>) {
    let Some(preview) = preview else {
        clear_preview(ui);
        return;
    };
    ui.set_document_preview(Image::from_rgba8(preview.pixels));
    ui.set_document_preview_aspect(preview.aspect_ratio);
    ui.set_document_preview_note(preview.note.into());
    ui.set_preview_can_convert(preview.can_convert_typst);
    ui.set_has_document_preview(true);
    ui.set_preview_rendering(false);
}

fn clear_preview(ui: &AppWindow) {
    ui.set_has_document_preview(false);
    ui.set_document_preview(Image::default());
    ui.set_document_preview_note("".into());
    ui.set_preview_can_convert(false);
    ui.set_preview_rendering(false);
}
