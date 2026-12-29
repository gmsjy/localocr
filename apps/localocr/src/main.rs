#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod autostart;
mod capture;
mod capture_flow;
mod clipboard_monitor;
mod controller;
mod copy_formats;
mod document_preview;
mod history;
mod history_controller;
mod hotkey;
mod instance;
mod notification;
mod package_controller;
mod paste;
mod portable;
mod preflight;
mod preview_controller;
mod settings;
mod settings_controller;
mod window_focus;
mod worker_process;

use std::sync::{Arc, RwLock};
use std::time::Duration;

use localocr_core::{RecognitionMode, RecognitionResult};
use rfd::MessageDialog;
use slint::{CloseRequestResponse, ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use controller::AppController;
use package_controller::PackageController;
use preview_controller::PreviewController;
use settings::AppSettings;
use settings_controller::{SettingsController, update_settings};
use worker_process::{WorkerHandle, WorkerTuning};

slint::include_modules!();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    portable::apply_from_exe();
    let arguments = std::env::args().collect::<Vec<_>>();
    let launched_at_startup = arguments.iter().any(|argument| argument == "--autostart");
    match arguments.get(1).map(String::as_str) {
        Some("--worker-probe") => {
            let path = arguments
                .get(2)
                .ok_or("--worker-probe requires an image path")?;
            let mode = arguments
                .get(3)
                .and_then(|value| RecognitionMode::from_key(value))
                .unwrap_or(RecognitionMode::Text);
            return worker_probe(path, mode);
        }
        Some("--capture-probe") => {
            let path = arguments
                .get(2)
                .ok_or("--capture-probe requires an output path")?;
            return capture_probe(path);
        }
        _ => {}
    }

    let Some(single_instance) = instance::acquire()? else {
        return Ok(());
    };

    controller::cleanup_stale_jobs();
    configure_renderer()?;

    let ui = AppWindow::new()?;
    let app_settings = Arc::new(RwLock::new(AppSettings::load()));
    let initial_settings = app_settings
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let startup_autostart_error = if initial_settings.launch_at_startup && !launched_at_startup {
        autostart::apply(true).err()
    } else {
        None
    };
    let worker = WorkerHandle::spawn(Duration::from_secs(
        initial_settings.worker_idle_seconds.max(1),
    ));
    worker.update_runtime(WorkerTuning {
        idle_seconds: initial_settings.worker_idle_seconds,
        vlm_threads: initial_settings.vlm_threads,
        gpu_layers: initial_settings.gpu_layers,
    });
    let preview = PreviewController::new(ui.as_weak());
    let history_store = Arc::new(history::HistoryStore::open(
        history::HistoryStore::default_dir(),
    ));
    let controller = AppController::new(
        ui.as_weak(),
        worker.clone(),
        Arc::clone(&app_settings),
        preview.clone(),
        Arc::clone(&history_store),
    );
    window_focus::install_repaint_guards(&ui);
    #[cfg(windows)]
    instance::spawn_show_listener(
        single_instance.event_handle_value(),
        ui.as_weak(),
        controller.clone(),
    );
    let model_center = ModelCenterWindow::new()?;
    let settings_window = SettingsWindow::new()?;
    let app_config = localocr_core::AppConfig::from_env();
    let model_controller =
        PackageController::vlm(model_center.as_weak(), app_config.models_dir.clone());
    let runtime_controller =
        PackageController::runtime(model_center.as_weak(), app_config.runtimes_dir.clone());
    let layout_controller =
        PackageController::layout(model_center.as_weak(), app_config.models_dir.clone());
    let text_controller =
        PackageController::text(model_center.as_weak(), app_config.models_dir.clone());
    PackageController::wire_close_requested(&model_center);
    model_controller.wire_vlm(&model_center);
    runtime_controller.wire_runtime(&model_center);
    layout_controller.wire_layout(&model_center);
    text_controller.wire_text(&model_center);

    let history_window = HistoryWindow::new()?;
    let history_controller = history_controller::HistoryController::new(
        history_window.as_weak(),
        Arc::clone(&history_store),
        controller.clone(),
        Arc::clone(&app_settings),
    );
    history_controller.wire(&history_window);
    history_window
        .window()
        .on_close_requested(|| CloseRequestResponse::HideWindow);
    {
        let history_weak = history_window.as_weak();
        let store = Arc::clone(&history_store);
        let controller_for_hist = controller.clone();
        let settings_for_hist = Arc::clone(&app_settings);
        let state_for_hist = history_controller.shared_state();
        controller.on_history_changed(move || {
            let store = Arc::clone(&store);
            let controller = controller_for_hist.clone();
            let settings = Arc::clone(&settings_for_hist);
            let state_for_hist = Arc::clone(&state_for_hist);
            let weak = history_weak.clone();
            let weak_for_closure = weak.clone();
            let _ = weak.upgrade_in_event_loop(move |_| {
                if let Some(window) = weak_for_closure.upgrade() {
                    if window.window().is_visible() {
                        let hc = history_controller::HistoryController::with_state(
                            weak_for_closure.clone(),
                            store,
                            controller,
                            settings,
                            state_for_hist,
                        );
                        hc.refresh_if_visible();
                    }
                }
            });
        });
    }

    clipboard_monitor::start(Arc::clone(&app_settings), controller.clone());

    let hotkeys = hotkey::HotkeyService::start({
        let ui_weak = ui.as_weak();
        let controller = controller.clone();
        let settings = Arc::clone(&app_settings);
        let history_controller = history_controller.clone();
        let history_window_for_hk = history_window.as_weak();
        move |action| {
            let controller = controller.clone();
            let settings = settings.read().map(|s| s.clone()).unwrap_or_default();
            let history_controller = history_controller.clone();
            let ui_weak = ui_weak.clone();
            let history_window_for_hk = history_window_for_hk.clone();
            let _ = ui_weak.upgrade_in_event_loop(move |ui| match action {
                hotkey::HotkeyAction::QuickText => {
                    trigger_quick_capture(
                        &ui,
                        &controller,
                        &settings,
                        Some(history_window_for_hk.clone()),
                    );
                }
                hotkey::HotkeyAction::EngineCapture => {
                    trigger_engine_capture(
                        &ui,
                        &controller,
                        &settings,
                        Some(history_window_for_hk.clone()),
                    );
                }
                hotkey::HotkeyAction::History => {
                    history_controller.open_or_toggle();
                }
            });
        }
    });
    let hotkey_error = hotkeys
        .apply(
            &initial_settings.quick_hotkey,
            &initial_settings.engine_hotkey,
            &initial_settings.history_hotkey,
        )
        .err();
    let settings_controller = SettingsController::new(
        settings_window.as_weak(),
        Arc::clone(&app_settings),
        worker.clone(),
        Arc::clone(&hotkeys),
        app_config.runtimes_dir.clone(),
    );
    settings_controller.wire(&settings_window);
    {
        let history_controller = history_controller.clone();
        settings_window.on_open_history_requested(move || {
            history_controller.open();
        });
    }
    {
        let settings_weak = settings_window.as_weak();
        let settings_controller = settings_controller.clone();
        history_controller.on_open_settings(move || {
            if let Some(settings) = settings_weak.upgrade() {
                settings_controller.refresh(&settings);
                let _ = settings.show();
                schedule_fit_window_to_work_area("LocalOCR · 设置");
            }
        });
    }
    settings_window
        .window()
        .on_close_requested(|| CloseRequestResponse::HideWindow);

    wire_main_window(
        &ui,
        &controller,
        &model_center,
        &model_controller,
        &runtime_controller,
        &layout_controller,
        &text_controller,
        &settings_window,
        &settings_controller,
        &history_controller,
        history_window.as_weak(),
        &app_settings,
        &app_config,
        &preview,
    );
    refresh_dependency_status(&ui, &app_config);
    let start_minimized = initial_settings.start_minimized;
    let text_model_installed = preflight::text_model_installed(&app_config.models_dir);
    if text_model_installed && !initial_settings.text_quick_setup_done {
        let snapshot = update_settings(&app_settings, |value| value.text_quick_setup_done = true);
        if let Err(error) = snapshot.save() {
            eprintln!("failed to save first-run setup state: {error}");
        }
    }
    if text_model_installed {
        let worker_for_warmup = worker.clone();
        std::thread::Builder::new()
            .name("localocr-worker-warmup".to_string())
            .spawn(move || {
                std::thread::sleep(Duration::from_millis(1200));
                let _ = worker_for_warmup.warmup_blocking(Duration::from_secs(20));
            })
            .ok();
    }
    let text_quick_setup_needed = !text_model_installed && !initial_settings.text_quick_setup_done;
    let manual_first_setup = text_quick_setup_needed && !launched_at_startup;
    if manual_first_setup {
        let settings_for_setup = Arc::clone(&app_settings);
        let ui_for_setup = ui.as_weak();
        let center_for_setup = model_center.as_weak();
        let text_controller_for_setup = text_controller.clone();
        slint::Timer::single_shot(Duration::from_millis(0), move || {
            let setup = MessageDialog::new()
                .set_title("LocalOCR 首次设置")
                .set_description("安装文字快速包（约 31 MB）后即可离线识别文字。VLM 等高级模型仍可在模型中心按需安装。现在安装吗？")
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            match setup {
                rfd::MessageDialogResult::Yes => {
                    if let Some(ui) = ui_for_setup.upgrade() {
                        ui.set_status_text("正在安装文字快速包（约 31 MB）…".into());
                    }
                    if let Some(center) = center_for_setup.upgrade() {
                        let _ = center.show();
                    }
                    text_controller_for_setup.start_install();
                }
                rfd::MessageDialogResult::No => {
                    let snapshot = update_settings(&settings_for_setup, |value| {
                        value.text_quick_setup_done = true
                    });
                    let _ = snapshot.save();
                    if let Some(ui) = ui_for_setup.upgrade() {
                        ui.set_status_text("已跳过文字快速包；可在模型中心随时安装".into());
                    }
                }
                _ => {}
            }
        });
    }
    if !manual_first_setup {
        let mut startup_errors = Vec::new();
        if let Some(error) = hotkey_error {
            startup_errors.push(format!("全局快捷键注册失败：{error}"));
        }
        if let Some(error) = startup_autostart_error {
            startup_errors.push(format!("开机启动同步失败：{error}"));
        }
        if !startup_errors.is_empty() {
            ui.set_status_text(startup_errors.join("；").into());
        }
    }
    let tray = create_tray(
        &ui,
        &worker,
        &controller,
        &history_controller,
        history_window.as_weak(),
    )?;
    if !start_minimized || manual_first_setup {
        ui.show()?;
        window_focus::force_full_repaint(&ui);
        schedule_fit_window_to_work_area("LocalOCR");
    }
    tray.show()?;
    let history_for_notification = history_controller.clone();
    slint::Timer::single_shot(Duration::from_millis(50), move || {
        let history_for_notification = history_for_notification.clone();
        notification::set_click_handler(move || {
            let history_for_notification = history_for_notification.clone();
            let _ = slint::invoke_from_event_loop(move || {
                history_for_notification.open();
            });
        });
    });
    slint::run_event_loop()?;
    history_store.save_all_now();

    worker.shutdown_blocking(Duration::from_secs(2));
    let _ = tray.hide();
    let _ = ui.hide();
    Ok(())
}

pub(crate) fn show_main_window(ui: &AppWindow, controller: &AppController) {
    #[cfg(windows)]
    let mut native_out_of_sync = false;

    ui.window().set_minimized(false);
    #[cfg(windows)]
    if let Some(hwnd) = window_focus::native_main_window_handle(ui) {
        let native_visible =
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd) } != 0;
        native_out_of_sync = ui.window().is_visible() != native_visible;
    }

    if native_out_of_sync {
        let _ = ui.hide();
    }
    if !ui.window().is_visible() {
        let _ = ui.show();
    }
    controller.flush_deferred_preview();
    schedule_fit_window_to_work_area("LocalOCR");

    #[cfg(windows)]
    {
        if let Some(hwnd) = window_focus::native_main_window_handle(ui) {
            unsafe {
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    SW_RESTORE, SetForegroundWindow, ShowWindow,
                };
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
        }
    }
    window_focus::force_full_repaint(ui);
    ui.window().request_redraw();
}

fn configure_renderer() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("SLINT_BACKEND").is_none() {
        slint::BackendSelector::new()
            .backend_name("winit".into())
            .renderer_name("software".into())
            .select()?;
    }
    Ok(())
}

fn worker_probe(image_path: &str, mode: RecognitionMode) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write as _;
    use std::sync::mpsc;

    let worker = WorkerHandle::spawn(Duration::from_secs(5));
    if let Some(layers) = std::env::var("LOCALOCR_PROBE_GPU_LAYERS")
        .ok()
        .and_then(|value| value.parse::<i32>().ok())
    {
        worker.update_runtime(crate::worker_process::WorkerTuning {
            idle_seconds: 180,
            vlm_threads: 6,
            gpu_layers: layers,
        });
    }
    let stream = std::env::var_os("LOCALOCR_PROBE_STREAM").is_some();
    let warmup_ms = if std::env::var_os("LOCALOCR_PROBE_WARMUP").is_some() {
        let started = std::time::Instant::now();
        worker
            .warmup_blocking(Duration::from_secs(30))
            .map_err(|failure| failure.message)?;
        started.elapsed().as_millis()
    } else {
        0
    };
    let started = std::time::Instant::now();
    let repeats = std::env::var("LOCALOCR_PROBE_REPEATS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    let mut job_ms = 0.0;
    let mut first_job_ms = 0.0;
    let mut last_error: Option<String> = None;
    let mut result_doc: Option<RecognitionResult> = None;
    for _ in 0..repeats {
        let (sender, receiver) =
            mpsc::channel::<Result<RecognitionResult, crate::worker_process::WorkerFailure>>();
        let started_one = std::time::Instant::now();
        worker.submit(
            format!("probe-{}", std::process::id()),
            mode,
            std::path::PathBuf::from(image_path),
            |_| {},
            move |delta| {
                if stream {
                    eprint!("{delta}");
                    let _ = std::io::stderr().flush();
                }
            },
            move |result| {
                let _ = sender.send(result);
            },
        );
        let received = receiver.recv_timeout(Duration::from_secs(300))?;
        job_ms = started_one.elapsed().as_secs_f64() * 1000.0;
        if first_job_ms == 0.0 {
            first_job_ms = job_ms;
        }
        match received {
            Ok(document) => {
                result_doc = Some(document);
            }
            Err(failure) => {
                last_error = Some(failure.message);
                break;
            }
        }
    }
    let _ = started;
    worker.shutdown_blocking(Duration::from_secs(2));

    match result_doc {
        Some(document) => {
            let stats = format!(
                "worker_first_job_ms={first_job_ms:.1} worker_last_job_ms={job_ms:.1} warmup_ms={warmup_ms} repeats={repeats}"
            );
            if let Some(path) = std::env::var_os("LOCALOCR_PROBE_STATS_FILE") {
                let _ = std::fs::write(path, &stats);
            }
            eprintln!("{stats}");
            println!("{}", serde_json::to_string_pretty(&document)?);
            Ok(())
        }
        None => Err(format!(
            "worker probe failed: {}",
            last_error.unwrap_or_else(|| "unknown".into())
        )
        .into()),
    }
}

fn capture_probe(output_path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let frames = capture::capture_monitors()?;
    for (index, frame) in frames.iter().enumerate() {
        println!(
            "[{index}] {} origin=({}, {}) size={}x{} scale={}",
            frame.name,
            frame.x,
            frame.y,
            frame.physical_width(),
            frame.physical_height(),
            frame.scale_factor
        );
    }
    frames[0]
        .image
        .save_with_format(output_path, image::ImageFormat::Png)?;
    println!("saved {}", output_path);
    Ok(())
}

fn wire_main_window(
    ui: &AppWindow,
    controller: &AppController,
    model_center: &ModelCenterWindow,
    model_controller: &PackageController,
    runtime_controller: &PackageController,
    layout_controller: &PackageController,
    text_controller: &PackageController,
    settings_window: &SettingsWindow,
    settings_controller: &SettingsController,
    history_controller: &history_controller::HistoryController,
    history_window: slint::Weak<HistoryWindow>,
    app_settings: &Arc<RwLock<AppSettings>>,
    app_config: &localocr_core::AppConfig,
    preview: &PreviewController,
) {
    ui.window()
        .on_close_requested(|| CloseRequestResponse::HideWindow);

    let center = model_center.as_weak();
    let main_ui = ui.as_weak();
    let config_for_center = app_config.clone();
    let model_controller = model_controller.clone();
    let runtime_controller = runtime_controller.clone();
    let layout_controller = layout_controller.clone();
    let text_controller = text_controller.clone();
    ui.on_model_center_requested(move || {
        if let Some(center) = center.upgrade() {
            if let Some(ui) = main_ui.upgrade() {
                refresh_dependency_status(&ui, &config_for_center);
            }
            model_controller.refresh();
            runtime_controller.refresh();
            layout_controller.refresh();
            text_controller.refresh();
            let _ = center.show();
            schedule_fit_window_to_work_area("LocalOCR · 模型中心");
        }
    });

    let main_ui = ui.as_weak();
    let config_for_dependencies = app_config.clone();
    let settings_for_dependencies = Arc::clone(app_settings);
    model_center.on_dependencies_changed(move || {
        if let Some(ui) = main_ui.upgrade() {
            refresh_dependency_status(&ui, &config_for_dependencies);
        }
        if !preflight::text_model_installed(&config_for_dependencies.models_dir) {
            return;
        }
        let already_done = settings_for_dependencies
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .text_quick_setup_done;
        if already_done {
            return;
        }
        let snapshot = update_settings(&settings_for_dependencies, |value| {
            value.text_quick_setup_done = true
        });
        if let Err(error) = snapshot.save() {
            eprintln!("failed to save first-run setup state: {error}");
        }
        if let Some(ui) = main_ui.upgrade() {
            ui.set_status_text("文字快速包已安装，后续可离线识别".into());
        }
    });

    let settings = settings_window.as_weak();
    let settings_controller = settings_controller.clone();
    ui.on_settings_requested(move || {
        if let Some(settings) = settings.upgrade() {
            settings_controller.refresh(&settings);
            let _ = settings.show();
            schedule_fit_window_to_work_area("LocalOCR · 设置");
        }
    });
    let history_controller = history_controller.clone();
    ui.on_history_requested(move || {
        history_controller.open();
    });

    let weak = ui.as_weak();
    let controller_for_mode = controller.clone();
    let config_for_mode = app_config.clone();
    ui.on_mode_selected(move |mode| {
        if let Some(ui) = weak.upgrade() {
            if !controller_for_mode.is_busy() {
                let label = RecognitionMode::from_key(mode.as_str())
                    .map(mode_label)
                    .unwrap_or("当前模式");
                if ui.get_has_image() {
                    ui.set_status_text(
                        format!("已切换到{label}，点击“重新识别”用当前图片再试一次").into(),
                    );
                } else {
                    ui.set_status_text(
                        format!("已切换到{label}，请截屏、打开图片或粘贴截图").into(),
                    );
                }
            }
            refresh_dependency_status(&ui, &config_for_mode);
        }
    });

    let weak = ui.as_weak();
    let controller_for_capture = controller.clone();
    let config_for_capture = app_config.clone();
    ui.on_capture_requested(move || {
        if let Some(ui) = weak.upgrade() {
            if !ensure_mode_ready(&ui, &controller_for_capture, &config_for_capture) {
                return;
            }
            capture_flow::start_capture_full(
                &ui,
                &controller_for_capture,
                Some(history_window.clone()),
            );
        }
    });

    let weak = ui.as_weak();
    let controller_for_open = controller.clone();
    let config_for_open = app_config.clone();
    ui.on_open_clicked(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if !ensure_mode_ready(&ui, &controller_for_open, &config_for_open) {
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .set_title("选择待识别图片")
            .add_filter("图片", &["png", "jpg", "jpeg", "webp"])
            .pick_file()
        else {
            return;
        };
        let mode = selected_mode(&ui);
        controller_for_open.submit_path(mode, path);
    });

    let weak = ui.as_weak();
    let controller_for_paste = controller.clone();
    let config_for_paste = app_config.clone();
    ui.on_paste_clicked(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if !ensure_mode_ready(&ui, &controller_for_paste, &config_for_paste) {
            return;
        }

        let pasted = arboard::Clipboard::new()
            .and_then(|mut clipboard| clipboard.get_image())
            .map_err(|error| format!("剪贴板中没有可用的图片：{error}"));
        let image_data = match pasted {
            Ok(image) => image,
            Err(message) => {
                ui.set_status_text(message.into());
                return;
            }
        };
        let image = image::RgbaImage::from_raw(
            image_data.width as u32,
            image_data.height as u32,
            image_data.bytes.into_owned(),
        );
        let Some(image) = image else {
            ui.set_status_text("剪贴板图片数据无效".into());
            return;
        };
        controller_for_paste.submit_image(selected_mode(&ui), image, "剪贴板截图");
    });

    let controller_for_cancel = controller.clone();
    ui.on_cancel_clicked(move || {
        controller_for_cancel.cancel_active();
    });

    let weak = ui.as_weak();
    let controller_for_copy = controller.clone();
    ui.on_copy_clicked(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let text = ui.get_result_text().to_string();
        if text.is_empty() {
            return;
        }
        let table_payload = controller_for_copy.latest_table_payload(&text);
        let result = if let Some(payload) = &table_payload {
            paste::set_clipboard_table(&payload.html_fragment, &payload.tsv)
        } else {
            paste::set_clipboard_text(&text)
        };
        match result {
            Ok(()) => {
                controller_for_copy.record_manual_copy(&text);
                ui.set_status_text(if table_payload.is_some() {
                    "表格已复制（保留合并格与边框），可直接 Ctrl+V 到 Excel / Word".into()
                } else {
                    "识别结果已复制并记入历史".into()
                });
            }
            Err(error) => ui.set_status_text(format!("复制失败：{error}").into()),
        }
    });

    {
        let weak = ui.as_weak();
        let controller = controller.clone();
        ui.on_copy_table_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            let text = ui.get_result_text().to_string();
            let Some(payload) = controller.latest_table_payload(&text) else {
                ui.set_status_text(
                    "当前结果没有可识别的表格结构，请先用「表格」或「智能」模式识别".into(),
                );
                return;
            };
            match paste::set_clipboard_table(&payload.html_fragment, &payload.tsv) {
                Ok(()) => {
                    controller.record_manual_copy(&text);
                    ui.set_status_text(
                        "已复制为表格（含合并单元格），在 Excel 或 Word 中 Ctrl+V 即可".into(),
                    );
                }
                Err(error) => ui.set_status_text(format!("表格复制失败：{error}").into()),
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_copy_latex_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            let text = ui.get_result_text().to_string();
            let latex = copy_formats::to_clean_latex(&text);
            match paste::set_clipboard_text(&latex) {
                Ok(()) => ui.set_status_text(
                    "已复制 LaTeX 公式（不含 $$ 符号），在 Word 公式框（Alt+=）中粘贴即可".into(),
                ),
                Err(error) => ui.set_status_text(format!("复制 LaTeX 失败：{error}").into()),
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_copy_typst_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            let text = ui.get_result_text().to_string();
            let typst = copy_formats::to_typst_math(&text);
            match paste::set_clipboard_text(&typst) {
                Ok(()) => ui.set_status_text(
                    "已复制 Typst 公式（$ ... $ 格式），可直接粘贴到 Typst 文档".into(),
                ),
                Err(error) => ui.set_status_text(format!("复制 Typst 失败：{error}").into()),
            }
        });
    }

    let controller_for_export = controller.clone();
    let settings_for_export = Arc::clone(app_settings);
    ui.on_export_clicked(move || {
        let extension = settings_for_export
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .export_extension();
        controller_for_export.export_latest(extension);
    });

    let controller_for_clear = controller.clone();
    ui.on_clear_clicked(move || {
        controller_for_clear.clear_result();
    });

    let controller_for_retry = controller.clone();
    let config_for_retry = app_config.clone();
    let weak = ui.as_weak();
    ui.on_retry_requested(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if !ui.get_has_image() {
            ui.set_status_text("没有可重新识别的图像，请先截屏、打开图片或粘贴截图".into());
            return;
        }
        if !ensure_mode_ready(&ui, &controller_for_retry, &config_for_retry) {
            return;
        }
        controller_for_retry.retry_last(selected_mode(&ui));
    });

    let controller_for_clear_image = controller.clone();
    ui.on_clear_image_requested(move || {
        controller_for_clear_image.clear_image();
    });

    let preview_for_refresh = preview.clone();
    let weak = ui.as_weak();
    ui.on_refresh_document_preview(move || {
        if let Some(ui) = weak.upgrade() {
            let mode = current_result_mode(&ui);
            let syntax = document_preview::PreviewSyntax::from_index(ui.get_preview_syntax());
            preview_for_refresh.request(mode, ui.get_result_text().as_str(), syntax);
        }
    });

    let preview_for_syntax = preview.clone();
    let weak = ui.as_weak();
    ui.on_preview_syntax_selected(move |index| {
        if let Some(ui) = weak.upgrade() {
            ui.set_preview_syntax(index);
            let mode = current_result_mode(&ui);
            preview_for_syntax.request(
                mode,
                ui.get_result_text().as_str(),
                document_preview::PreviewSyntax::from_index(index),
            );
        }
    });

    let preview_for_convert = preview.clone();
    let weak = ui.as_weak();
    ui.on_convert_to_typst(move || {
        if let Some(ui) = weak.upgrade() {
            let mode = current_result_mode(&ui);
            let text = ui.get_result_text().to_string();
            if text.trim().is_empty() {
                return;
            }
            let converted = document_preview::convert_result_to_typst(mode, &text);
            if converted.trim().is_empty() {
                ui.set_status_text("当前内容为空，无法转换为 Typst".into());
                return;
            }
            ui.set_result_text(converted.into());
            ui.set_preview_syntax(1);
            let current = ui.get_result_text().to_string();
            preview_for_convert.request(mode, &current, document_preview::PreviewSyntax::Typst);
            ui.set_status_text("已转换为 Typst 源码，可继续编辑并刷新预览".into());
        }
    });
}

fn create_tray(
    ui: &AppWindow,
    worker: &WorkerHandle,
    controller: &AppController,
    history_controller: &history_controller::HistoryController,
    history_window: slint::Weak<HistoryWindow>,
) -> Result<TrayIcon, Box<dyn std::error::Error>> {
    let tray = TrayIcon::new()?;
    tray.set_tray_image(make_tray_icon());
    tray.set_tooltip_text("LocalOCR · Ctrl+Alt+O 快速文字 · Ctrl+Alt+H 历史".into());
    let ui_weak = ui.as_weak();
    let tray_weak_for_reset = tray.as_weak();
    let controller_for_show = controller.clone();
    tray.on_show_requested(move || {
        if let Some(ui) = ui_weak.upgrade() {
            show_main_window(&ui, &controller_for_show);
        }
        if let Some(tray) = tray_weak_for_reset.upgrade() {
            tray.set_tooltip_text("LocalOCR · Ctrl+Alt+O 快速文字 · Ctrl+Alt+H 历史".into());
        }
    });

    let ui_weak = ui.as_weak();
    tray.on_capture_requested(move || {
        if let Some(ui) = ui_weak.upgrade() {
            ui.invoke_capture_requested();
        }
    });

    let ui_weak = ui.as_weak();
    let controller_for_quick = controller.clone();
    let history_window_for_quick = history_window.clone();
    tray.on_quick_capture_requested(move || {
        if let Some(ui) = ui_weak.upgrade() {
            let settings = controller_for_quick.settings_snapshot();
            trigger_quick_capture(
                &ui,
                &controller_for_quick,
                &settings,
                Some(history_window_for_quick.clone()),
            );
        }
    });

    let ui_weak = ui.as_weak();
    let controller_for_engine = controller.clone();
    tray.on_engine_capture_requested(move || {
        if let Some(ui) = ui_weak.upgrade() {
            let settings = controller_for_engine.settings_snapshot();
            trigger_engine_capture(
                &ui,
                &controller_for_engine,
                &settings,
                Some(history_window.clone()),
            );
        }
    });

    let history_controller = history_controller.clone();
    tray.on_history_requested(move || {
        history_controller.open();
    });

    let ui_weak = ui.as_weak();
    let worker = worker.clone();
    let tray_weak = tray.as_weak();
    tray.on_quit_requested(move || {
        worker.shutdown();
        if let Some(tray) = tray_weak.upgrade() {
            let _ = tray.hide();
        }
        if let Some(ui) = ui_weak.upgrade() {
            let _ = ui.hide();
        }
        let _ = slint::quit_event_loop();
    });

    Ok(tray)
}

fn trigger_quick_capture(
    ui: &AppWindow,
    controller: &AppController,
    settings: &AppSettings,
    history_window: Option<slint::Weak<HistoryWindow>>,
) {
    let config = localocr_core::AppConfig::from_env();
    if !preflight::text_model_installed(&config.models_dir) {
        ui.set_status_text("文字模型尚未安装，请在模型中心安装文字快速包（约 31 MB）".into());
        show_main_window(ui, controller);
        return;
    }

    capture_flow::start_capture_with_options(
        ui,
        controller,
        capture_flow::CaptureOptions {
            initial_mode: "text".to_string(),
            picker_enabled: false,
            auto_copy: true,
            auto_paste: settings.auto_paste_results,
            keep_hidden_after: true,
        },
        settings.clone(),
        history_window,
    );
}

fn trigger_engine_capture(
    ui: &AppWindow,
    controller: &AppController,
    settings: &AppSettings,
    history_window: Option<slint::Weak<HistoryWindow>>,
) {
    let mode_key = if settings.default_engine_mode.trim().is_empty() {
        "auto"
    } else {
        settings.default_engine_mode.as_str()
    };
    let mode = RecognitionMode::from_key(mode_key).unwrap_or(RecognitionMode::Auto);
    let config = localocr_core::AppConfig::from_env();
    let readiness = preflight::check_mode(mode, &config);
    if !readiness.ready {
        ui.set_status_text(format!("无法开始识别：{}", readiness.message).into());
        show_main_window(ui, controller);
        return;
    }
    let keep_hidden = settings.auto_copy_results || settings.screenshot_quick_return;
    capture_flow::start_capture_with_options(
        ui,
        controller,
        capture_flow::CaptureOptions {
            initial_mode: mode.key().to_string(),
            picker_enabled: true,
            auto_copy: settings.auto_copy_results,
            auto_paste: false,
            keep_hidden_after: keep_hidden,
        },
        settings.clone(),
        history_window,
    );
}

fn schedule_fit_window_to_work_area(title: &'static str) {
    slint::Timer::single_shot(Duration::from_millis(100), move || {
        window_focus::fit_window_to_work_area(title);
    });
}

fn make_tray_icon() -> Image {
    let size = 32u32;
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(size, size);
    for pixel in buffer.make_mut_slice() {
        *pixel = Rgba8Pixel {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        };
    }

    for y in 2..30 {
        for x in 2..30 {
            let corner = (x < 6 || x > 25) && (y < 6 || y > 25);
            let corner_outside = corner
                && ((x < 6 && y < 6 && (6 - x) + (6 - y) > 5)
                    || (x > 25 && y < 6 && (x - 25) + (6 - y) > 5)
                    || (x < 6 && y > 25 && (6 - x) + (y - 25) > 5)
                    || (x > 25 && y > 25 && (x - 25) + (y - 25) > 5));
            if corner_outside {
                continue;
            }
            let white_bar = (8..24).contains(&x)
                && ((9..12).contains(&y) || (15..18).contains(&y) || (21..24).contains(&y));
            buffer.make_mut_slice()[(y * size + x) as usize] = if white_bar {
                Rgba8Pixel {
                    r: 255,
                    g: 255,
                    b: 255,
                    a: 255,
                }
            } else {
                Rgba8Pixel {
                    r: 37,
                    g: 99,
                    b: 235,
                    a: 255,
                }
            };
        }
    }

    Image::from_rgba8(buffer)
}

fn selected_mode(ui: &AppWindow) -> RecognitionMode {
    RecognitionMode::from_key(ui.get_selected_mode().as_str()).unwrap_or(RecognitionMode::Text)
}

fn current_result_mode(ui: &AppWindow) -> RecognitionMode {
    RecognitionMode::from_key(ui.get_result_mode().as_str()).unwrap_or_else(|| selected_mode(ui))
}

fn refresh_dependency_status(ui: &AppWindow, config: &localocr_core::AppConfig) {
    let readiness = preflight::check_mode(selected_mode(ui), config);
    ui.set_dependency_ready(readiness.ready && !readiness.partial);
    ui.set_dependency_text(readiness.message.into());
}

fn ensure_mode_ready(
    ui: &AppWindow,
    controller: &AppController,
    config: &localocr_core::AppConfig,
) -> bool {
    let readiness = preflight::check_mode(selected_mode(ui), config);
    ui.set_dependency_ready(readiness.ready && !readiness.partial);
    ui.set_dependency_text(readiness.message.clone().into());
    if readiness.ready {
        return true;
    }
    ui.set_status_text(format!("无法开始识别：{}", readiness.message).into());
    show_main_window(ui, controller);
    false
}

pub(crate) fn mode_label(mode: RecognitionMode) -> &'static str {
    mode.label()
}

pub(crate) struct PreparedResultText {
    pub text: String,
    pub warnings: Vec<String>,
}

pub(crate) fn prepare_result_text(
    mode: RecognitionMode,
    result: &RecognitionResult,
) -> PreparedResultText {
    let mut text = result.text.clone();
    let mut warnings = result.note.iter().cloned().collect::<Vec<_>>();
    for block in result
        .document
        .pages
        .iter()
        .flat_map(|page| page.blocks.iter())
    {
        for warning in &block.warnings {
            if !warnings.contains(warning) {
                warnings.push(warning.clone());
            }
        }
    }
    if mode == RecognitionMode::Auto {
        text =
            localocr_core::export_document(&result.document, localocr_core::ExportFormat::Markdown)
                .unwrap_or(text);
    } else {
        for block in result
            .document
            .pages
            .iter()
            .flat_map(|page| page.blocks.iter())
        {
            if let localocr_core::BlockContent::Table(table) = &block.content {
                let rendered = localocr_core::table_to_markdown(table);
                text = rendered.text;
                for warning in rendered.warnings {
                    if !warnings.contains(&warning) {
                        warnings.push(warning);
                    }
                }
                break;
            }
        }
    }
    let has_content = !text.trim().is_empty();
    let text = if has_content {
        text
    } else {
        "（未识别到可用内容）".to_string()
    };
    PreparedResultText { text, warnings }
}

pub(crate) fn apply_result_text(
    ui: &AppWindow,
    mode: RecognitionMode,
    result: &RecognitionResult,
    prepared: PreparedResultText,
    preview: &PreviewController,
    render_preview: bool,
) {
    let PreparedResultText { text, warnings } = prepared;
    ui.set_result_mode(mode.key().into());
    ui.set_result_text(text.clone().into());
    ui.set_result_has_table(
        copy_formats::table_payload_from_document(&result.document).is_some()
            || copy_formats::table_payload_from_text(&text).is_some(),
    );
    ui.set_result_has_formula(
        mode == RecognitionMode::Formula || document_has_formula(&result.document),
    );
    ui.set_result_meta(format!("{} · {} ms", result.engine, result.elapsed_ms).into());
    ui.set_warning_text(warnings.join(" · ").into());
    ui.set_status_text(format!("{}完成", mode_label(mode)).into());
    ui.set_preview_syntax(0);
    ui.set_result_pane(0);
    ui.set_confirm_clear(false);
    preview.reset();
    if render_preview && !text.trim().is_empty() {
        preview.request(mode, &text, document_preview::PreviewSyntax::Latex);
    }
}

pub(crate) fn error_message(mode: RecognitionMode, error: &str) -> String {
    let tip = match mode {
        RecognitionMode::Text => {
            "文字识别依赖 PP-OCRv6 Small ONNX 模型，识别时不会自动联网。请在模型中心下载并校验文字模型，或检查 LOCALOCR_MODEL_DIR 指向的本地目录。"
        }
        RecognitionMode::Formula | RecognitionMode::Table | RecognitionMode::Handwriting => {
            "该模式需要模型中心中的 PaddleOCR-VL 模型和本地 llama-server。若已手动安装运行时，请设置 LOCALOCR_LLAMA_SERVER；也可用 LOCALOCR_VLM_URL 连接外部本地服务。"
        }
        RecognitionMode::Auto => {
            "智能识别先运行 PP-OCRv6 轻量路由；发现公式、表格或复杂版面时，还需要 PP-DocLayoutV3、PaddleOCR-VL 与 llama-server。请按模型中心提示安装。"
        }
    };
    format!("{tip}\n\n错误信息：\n{error}")
}

pub(crate) fn document_has_formula(document: &localocr_core::RecognitionDocument) -> bool {
    document
        .pages
        .iter()
        .flat_map(|page| page.blocks.iter())
        .any(|block| matches!(block.content, localocr_core::BlockContent::Formula { .. }))
}
