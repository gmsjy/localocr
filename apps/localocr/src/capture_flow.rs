use std::cell::RefCell;
use std::rc::Rc;
use std::thread;
use std::time::Duration;

use image::RgbaImage;
use slint::{
    CloseRequestResponse, ComponentHandle, Image, PhysicalPosition, PhysicalSize, Rgba8Pixel,
    SharedPixelBuffer, Weak,
};

use crate::capture::{MonitorFrame, capture_monitors, crop_logical_selection};
use crate::controller::{AppController, CaptureStart};
use crate::window_focus::{flush_composition, foreground_window, wait_until_window_hidden};
use crate::{AppWindow, CaptureOverlay};

struct MonitorEntry {
    frame: MonitorFrame,
    overlay: Rc<CaptureOverlay>,
}

struct CaptureSession {
    entries: Vec<MonitorEntry>,
    finished: bool,
    ui: Weak<AppWindow>,
    controller: AppController,
    was_visible: bool,
    return_window: Option<isize>,
}

thread_local! {
    static ACTIVE_CAPTURE: RefCell<Option<Rc<RefCell<CaptureSession>>>> = const { RefCell::new(None) };
}

pub fn start_capture(ui: &AppWindow, controller: &AppController) {
    match controller.begin_capture() {
        CaptureStart::Started => {}
        CaptureStart::AlreadyCapturing => return,
    }

    let ui_weak = ui.as_weak();
    let controller = controller.clone();
    let was_visible = ui.window().is_visible();
    let return_window = if was_visible {
        None
    } else {
        foreground_window()
    };
    if was_visible {
        let _ = ui.hide();
    }

    thread::Builder::new()
        .name("localocr-capture".to_string())
        .spawn(move || {
            if was_visible {
                wait_until_window_hidden("LocalOCR", Duration::from_millis(250));
                thread::sleep(Duration::from_millis(360));
                flush_composition();
            }
            let frames = capture_monitors();
            let _ = ui_weak.upgrade_in_event_loop(move |ui| match frames {
                Ok(frames) => show_overlays(&ui, &controller, frames, was_visible, return_window),
                Err(error) => {
                    controller.end_capture();
                    if was_visible {
                        let _ = ui.show();
                    }
                    ui.set_status_text(format!("截屏失败：{error}").into());
                }
            });
        })
        .ok();
}

fn show_overlays(
    ui: &AppWindow,
    controller: &AppController,
    frames: Vec<MonitorFrame>,
    was_visible: bool,
    return_window: Option<isize>,
) {
    let session = Rc::new(RefCell::new(CaptureSession {
        entries: Vec::with_capacity(frames.len()),
        finished: false,
        ui: ui.as_weak(),
        controller: controller.clone(),
        was_visible,
        return_window,
    }));

    for frame in frames {
        let overlay = match CaptureOverlay::new() {
            Ok(overlay) => Rc::new(overlay),
            Err(error) => {
                eprintln!("failed to create capture overlay: {error}");
                continue;
            }
        };

        let display_image = overlay_image(&frame);
        overlay.set_frame_image(display_image);
        overlay.set_monitor_name(frame.name.clone().into());
        overlay.set_pixel_scale(frame.scale_factor);
        overlay
            .window()
            .set_position(PhysicalPosition::new(frame.x, frame.y));
        overlay.window().set_size(PhysicalSize::new(
            frame.physical_width(),
            frame.physical_height(),
        ));

        let index = {
            let mut session_ref = session.borrow_mut();
            let index = session_ref.entries.len();
            session_ref.entries.push(MonitorEntry { frame, overlay });
            index
        };
        let overlay = session.borrow().entries[index].overlay.clone();

        let session_weak = Rc::downgrade(&session);
        let selection_index = index;
        overlay.on_selection_committed(move |x, y, width, height| {
            if let Some(session) = session_weak.upgrade() {
                finish_selection(session, selection_index, x, y, width, height);
            }
        });

        let session_weak = Rc::downgrade(&session);
        overlay.on_cancelled(move || {
            if let Some(session) = session_weak.upgrade() {
                finalize_capture(session, None, String::new());
            }
        });

        let session_weak = Rc::downgrade(&session);
        overlay.window().on_close_requested(move || {
            if let Some(session) = session_weak.upgrade() {
                finalize_capture(session, None, String::new());
            }
            CloseRequestResponse::HideWindow
        });

        if let Err(error) = overlay.show() {
            eprintln!("failed to show capture overlay: {error}");
            session
                .borrow_mut()
                .entries
                .retain(|entry| !Rc::ptr_eq(&entry.overlay, &overlay));
        }
    }

    let has_entries = !session.borrow().entries.is_empty();
    if has_entries {
        ACTIVE_CAPTURE.with(|active| {
            *active.borrow_mut() = Some(Rc::clone(&session));
        });
    } else {
        controller.end_capture();
        if was_visible {
            let _ = ui.show();
        }
        ui.set_status_text("无法创建截图选区".into());
    }
}

fn finish_selection(
    session: Rc<RefCell<CaptureSession>>,
    index: usize,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
) {
    if session.borrow().finished {
        return;
    }

    let selection = {
        let session_ref = session.borrow();
        let Some(entry) = session_ref.entries.get(index) else {
            return;
        };
        let window_size = entry.overlay.window().size();
        let scale = entry.overlay.window().scale_factor().max(0.1);
        let logical_width = window_size.width as f32 / scale;
        let logical_height = window_size.height as f32 / scale;
        let crop = crop_logical_selection(
            &entry.frame,
            x,
            y,
            width,
            height,
            logical_width,
            logical_height,
        );
        (crop, entry.frame.name.clone())
    };

    match selection {
        (Some(image), name) => finalize_capture(session, Some(image), name),
        _ => finalize_capture(session, None, String::new()),
    }
}

fn finalize_capture(
    session: Rc<RefCell<CaptureSession>>,
    crop: Option<RgbaImage>,
    monitor_name: String,
) {
    let (entries, ui, controller, was_visible, return_window) = {
        let mut session_ref = session.borrow_mut();
        if session_ref.finished {
            return;
        }
        session_ref.finished = true;
        for entry in &session_ref.entries {
            let _ = entry.overlay.hide();
        }
        (
            std::mem::take(&mut session_ref.entries),
            session_ref.ui.clone(),
            session_ref.controller.clone(),
            session_ref.was_visible,
            session_ref.return_window,
        )
    };

    ACTIVE_CAPTURE.with(|active| {
        let should_clear = active
            .borrow()
            .as_ref()
            .is_some_and(|current| Rc::ptr_eq(current, &session));
        if should_clear {
            *active.borrow_mut() = None;
        }
    });
    slint::Timer::single_shot(Duration::from_millis(0), move || drop(entries));
    controller.end_capture();

    let Some(ui) = ui.upgrade() else {
        return;
    };
    match crop {
        Some(image) => {
            let mode = localocr_core::RecognitionMode::from_key(ui.get_selected_mode().as_str())
                .unwrap_or(localocr_core::RecognitionMode::Text);
            let quick_copy = mode == localocr_core::RecognitionMode::Text
                && !was_visible
                && controller.text_quick_copy_enabled();
            let quick_return = mode != localocr_core::RecognitionMode::Text
                && !was_visible
                && controller.quick_return_enabled();
            let keep_hidden = quick_copy || quick_return;
            let return_window = return_window.filter(|_| keep_hidden);
            if !keep_hidden {
                let _ = ui.show();
            }
            let display_name = if monitor_name.is_empty() {
                "屏幕截图".to_string()
            } else {
                format!("截图 · {monitor_name}")
            };
            controller.submit_image_with_return(
                mode,
                image,
                &display_name,
                return_window,
                quick_copy,
            );
        }
        None => {
            if was_visible {
                let _ = ui.show();
            }
            ui.set_status_text("已取消截屏".into());
        }
    }
}

fn overlay_image(frame: &MonitorFrame) -> Image {
    let logical_width = (frame.physical_width() as f32 / frame.scale_factor)
        .round()
        .max(1.0) as u32;
    let logical_height = (frame.physical_height() as f32 / frame.scale_factor)
        .round()
        .max(1.0) as u32;
    let preview =
        if frame.physical_width() > logical_width || frame.physical_height() > logical_height {
            image::imageops::thumbnail(&frame.image, logical_width, logical_height)
        } else {
            frame.image.clone()
        };
    let (width, height) = preview.dimensions();
    let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(preview.as_raw(), width, height);
    Image::from_rgba8(buffer)
}
