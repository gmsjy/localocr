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
use crate::controller::{AppController, CaptureStart, JobDelivery};
use crate::paste;
use crate::window_focus::{flush_composition, foreground_window, wait_until_window_hidden};
use crate::{AppWindow, CaptureOverlay};

struct MonitorEntry {
    frame: MonitorFrame,
    overlay: Rc<CaptureOverlay>,
}

#[derive(Clone, Debug)]
pub struct CaptureOptions {
    pub initial_mode: String,
    pub picker_enabled: bool,
    pub auto_copy: bool,
    pub auto_paste: bool,
    pub keep_hidden_after: bool,
}

struct CaptureSession {
    entries: Vec<MonitorEntry>,
    finished: bool,
    ui: Weak<AppWindow>,
    controller: AppController,
    was_visible: bool,
    target_window: Option<isize>,
    options: CaptureOptions,
    history_window: Option<slint::Weak<crate::HistoryWindow>>,
    history_was_visible: bool,
}

thread_local! {
    static ACTIVE_CAPTURE: RefCell<Option<Rc<RefCell<CaptureSession>>>> = const { RefCell::new(None) };
}

pub fn start_capture_full(
    ui: &AppWindow,
    controller: &AppController,
    history_window: Option<slint::Weak<crate::HistoryWindow>>,
) {
    let settings = controller.settings_snapshot();
    let initial_mode = ui.get_selected_mode().to_string();
    start_capture_with_options(
        ui,
        controller,
        CaptureOptions {
            initial_mode,
            picker_enabled: true,
            auto_copy: false,
            auto_paste: false,
            keep_hidden_after: false,
        },
        settings,
        history_window,
    );
}

pub fn start_capture_with_options(
    ui: &AppWindow,
    controller: &AppController,
    options: CaptureOptions,
    _settings: crate::settings::AppSettings,
    history_window: Option<slint::Weak<crate::HistoryWindow>>,
) {
    match controller.begin_capture() {
        CaptureStart::Started => {}
        CaptureStart::AlreadyCapturing => {
            ui.set_status_text("截图选区已经打开，请先完成或取消当前框选".into());
            return;
        }
    }

    let target_window = if options.auto_paste {
        paste::external_foreground_window()
    } else {
        foreground_window().filter(|hwnd| !paste::is_own_process_window(*hwnd))
    };
    let ui_weak = ui.as_weak();
    let controller = controller.clone();
    let was_visible = ui.window().is_visible();
    let history_was_visible = history_window
        .as_ref()
        .and_then(|weak| weak.upgrade())
        .is_some_and(|hw| hw.window().is_visible());

    if was_visible {
        let _ = ui.hide();
    }
    if history_was_visible {
        if let Some(hw) = history_window.as_ref().and_then(|weak| weak.upgrade()) {
            let _ = hw.hide();
        }
    }

    thread::Builder::new()
        .name("localocr-capture".to_string())
        .spawn(move || {
            if was_visible {
                wait_until_window_hidden("LocalOCR", Duration::from_millis(250));
                thread::sleep(Duration::from_millis(320));
                flush_composition();
            } else {
                thread::sleep(Duration::from_millis(120));
            }
            let frames = capture_monitors();
            let _ = ui_weak.upgrade_in_event_loop(move |ui| match frames {
                Ok(frames) => show_overlays(
                    &ui,
                    &controller,
                    frames,
                    was_visible,
                    target_window,
                    options,
                    history_window.clone(),
                    history_was_visible,
                ),
                Err(error) => {
                    controller.end_capture();
                    if was_visible {
                        crate::show_main_window(&ui, &controller);
                    }
                    if history_was_visible {
                        if let Some(hw) = history_window.as_ref().and_then(|w| w.upgrade()) {
                            let _ = hw.show();
                        }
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
    target_window: Option<isize>,
    options: CaptureOptions,
    history_window: Option<slint::Weak<crate::HistoryWindow>>,
    history_was_visible: bool,
) {
    let session = Rc::new(RefCell::new(CaptureSession {
        entries: Vec::with_capacity(frames.len()),
        finished: false,
        ui: ui.as_weak(),
        controller: controller.clone(),
        was_visible,
        target_window,
        options: options.clone(),
        history_window: history_window.clone(),
        history_was_visible,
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
        overlay.set_chosen_mode(options.initial_mode.clone().into());
        overlay.set_picker_enabled(options.picker_enabled);
        overlay.set_capture_hint(
            if options.picker_enabled {
                "拖拽松开识别 · 1-5 切换引擎 · 右键或 Esc 取消"
            } else {
                "快速文字识别：松开即复制，不弹主窗口 · Esc 取消"
            }
            .into(),
        );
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
            crate::show_main_window(ui, controller);
        }
        if history_was_visible {
            if let Some(hw) = session
                .borrow()
                .history_window
                .as_ref()
                .and_then(|w| w.upgrade())
            {
                let _ = hw.show();
            }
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
    let (entries, ui, controller, was_visible, target_window, options, chosen_mode, hw_to_restore) = {
        let mut session_ref = session.borrow_mut();
        if session_ref.finished {
            return;
        }
        session_ref.finished = true;
        for entry in &session_ref.entries {
            let _ = entry.overlay.hide();
        }
        let chosen_mode = session_ref
            .entries
            .first()
            .map(|entry| entry.overlay.get_chosen_mode().to_string())
            .unwrap_or_else(|| session_ref.options.initial_mode.clone());
        (
            std::mem::take(&mut session_ref.entries),
            session_ref.ui.clone(),
            session_ref.controller.clone(),
            session_ref.was_visible,
            session_ref.target_window,
            session_ref.options.clone(),
            chosen_mode,
            session_ref
                .history_was_visible
                .then(|| session_ref.history_window.clone())
                .flatten(),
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
            let mode = localocr_core::RecognitionMode::from_key(&chosen_mode)
                .unwrap_or(localocr_core::RecognitionMode::Text);
            let config = localocr_core::AppConfig::from_env();
            let readiness = crate::preflight::check_mode(mode, &config);
            if !readiness.ready {
                if was_visible || !options.keep_hidden_after {
                    crate::show_main_window(&ui, &controller);
                }
                ui.set_status_text(format!("无法开始识别：{}", readiness.message).into());
                controller.notify_public(&format!("{}依赖未就绪，请打开模型中心", mode.label()));
                return;
            }
            let keep_hidden = options.keep_hidden_after;
            let auto_copy = options.auto_copy || options.auto_paste;
            let auto_paste = options.auto_paste;
            let return_target = if auto_paste { target_window } else { None };
            if !keep_hidden {
                crate::show_main_window(&ui, &controller);
            }
            let display_name = if monitor_name.is_empty() {
                "屏幕截图".to_string()
            } else {
                format!("截图 · {monitor_name}")
            };
            controller.submit_with_delivery(
                mode,
                image,
                &display_name,
                JobDelivery {
                    auto_copy,
                    auto_paste,
                    target_window: return_target,
                    keep_window_hidden: keep_hidden,
                    history_image: true,
                    history_id: None,
                },
            );
        }
        None => {
            if was_visible {
                crate::show_main_window(&ui, &controller);
            }
            if let Some(hw) = hw_to_restore.and_then(|w| w.upgrade()) {
                if !was_visible {
                    let _ = hw.show();
                }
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
