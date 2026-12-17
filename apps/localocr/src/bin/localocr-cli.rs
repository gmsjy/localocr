use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use localocr_core::models::{
    ModelInstallStage, ModelManager, PADDLEOCR_VL_PACKAGE_ID, builtin_catalog,
};
use localocr_core::{
    AppConfig, LLAMA_CPU_RUNTIME_ID, LayoutInstallStage, LayoutModelManager, OcrCancellationToken,
    PADDLE_LAYOUT_MODEL_ID, PPOCRV6_TEXT_MODEL_ID, RecognitionMode, RecognitionRuntime,
    RuntimeInstallStage, RuntimeManager, TextModelManager, builtin_layout_package,
    builtin_runtime_catalog, builtin_text_package, recognize_file,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            let mut source = error.source();
            while let Some(cause) = source {
                eprintln!("  caused by: {cause}");
                source = cause.source();
            }
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args().skip(1);
    match arguments.next().as_deref() {
        Some("model") => return run_model_command(arguments.collect()),
        Some("runtime") => return run_runtime_command(arguments.collect()),
        Some("layout") => return run_layout_command(arguments.collect()),
        Some("text") => return run_text_command(arguments.collect()),
        Some("recognize") => return run_recognize(arguments.collect()),
        Some(first) => {
            return run_recognize(
                std::iter::once(first.to_string())
                    .chain(arguments)
                    .collect(),
            );
        }
        None => {
            print_recognition_help();
            return Ok(());
        }
    }
}

fn run_recognize(arguments: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let mut mode = RecognitionMode::Text;
    let mut json = false;
    let mut stream = false;
    let mut image: Option<PathBuf> = None;
    let mut args = arguments.into_iter();

    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--mode" => {
                let value = args.next().ok_or("--mode requires a value")?;
                mode = match value.as_str() {
                    "text" => RecognitionMode::Text,
                    "formula" => RecognitionMode::Formula,
                    "table" => RecognitionMode::Table,
                    "handwriting" => RecognitionMode::Handwriting,
                    "auto" => RecognitionMode::Auto,
                    other => {
                        return Err(format!(
                            "unknown mode {other:?}; use text, formula, table, handwriting, or auto"
                        )
                        .into());
                    }
                };
            }
            "--json" => json = true,
            "--stream" => stream = true,
            "-h" | "--help" => {
                print_recognition_help();
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option {other:?}").into());
            }
            other => {
                if image.replace(PathBuf::from(other)).is_some() {
                    return Err("only one image path is supported".into());
                }
            }
        }
    }

    let image = image.ok_or("missing image path; use --help for usage")?;
    let config = AppConfig::from_env();
    let result = if stream {
        let started = std::time::Instant::now();
        let mut runtime = RecognitionRuntime::new(config);
        runtime.recognize_with_stream(
            mode,
            &image,
            &OcrCancellationToken::new(),
            &mut |_| {},
            &mut |delta| {
                eprintln!("[{:>7.2}s] {delta}", started.elapsed().as_secs_f64());
            },
        )?
    } else {
        recognize_file(mode, &image, &config)?
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        println!("{}", result.text);
        eprintln!("{} · {} ms", result.engine, result.elapsed_ms);
        if let Some(note) = result.note {
            eprintln!("note: {note}");
        }
    }

    Ok(())
}

fn run_layout_command(arguments: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let Some(command) = arguments.first().map(String::as_str) else {
        return Err("usage: localocr-cli layout <list|install> [package-id]".into());
    };
    let config = AppConfig::from_env();
    let manager = LayoutModelManager::new(&config.models_dir)?;
    let package = builtin_layout_package();
    match command {
        "list" => {
            let installed = manager.installed_model(PADDLE_LAYOUT_MODEL_ID).is_some();
            println!(
                "{} {} {:.1} MB {} {}",
                package.id,
                package.version,
                package.size_bytes as f64 / 1_000_000.0,
                if installed {
                    "installed"
                } else {
                    "not-installed"
                },
                package.license
            );
            Ok(())
        }
        "install" => {
            let requested = arguments
                .get(1)
                .map(String::as_str)
                .unwrap_or(PADDLE_LAYOUT_MODEL_ID);
            if requested != package.id {
                return Err(format!("unknown layout model package {requested:?}").into());
            }
            eprintln!(
                "Installing {} ({:.1} MB) into {}",
                package.display_name,
                package.size_bytes as f64 / 1_000_000.0,
                config.models_dir.display()
            );
            let mut last_percent = 255u8;
            let path = manager.install(&package, &AtomicBool::new(false), |progress| {
                let percent = progress.percent();
                if percent != last_percent || progress.stage != LayoutInstallStage::Downloading {
                    last_percent = percent;
                    eprintln!("[{percent:3}%] {:?}", progress.stage);
                }
            })?;
            println!("{}", path.display());
            Ok(())
        }
        "-h" | "--help" => {
            println!("usage: localocr-cli layout <list|install> [package-id]");
            Ok(())
        }
        other => Err(format!("unknown layout command {other:?}").into()),
    }
}

fn run_model_command(arguments: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let Some(command) = arguments.first().map(String::as_str) else {
        return Err("usage: localocr-cli model <list|install> [package-id]".into());
    };
    let config = AppConfig::from_env();
    let manager = ModelManager::new(&config.models_dir)?;
    match command {
        "list" => {
            for package in builtin_catalog().packages {
                let installed = manager.installed_package(&package.id).is_some();
                println!(
                    "{} {} {:.2} GB {} {}",
                    package.id,
                    package.version,
                    package.total_size_bytes() as f64 / 1_000_000_000.0,
                    if installed {
                        "installed"
                    } else {
                        "not-installed"
                    },
                    package.license
                );
            }
            Ok(())
        }
        "install" => {
            let requested = arguments
                .get(1)
                .map(String::as_str)
                .unwrap_or(PADDLEOCR_VL_PACKAGE_ID);
            let package = builtin_catalog()
                .packages
                .into_iter()
                .find(|package| package.id == requested)
                .ok_or_else(|| format!("unknown model package {requested:?}"))?;
            eprintln!(
                "Installing {} ({:.2} GB) into {}",
                package.display_name,
                package.total_size_bytes() as f64 / 1_000_000_000.0,
                manager.models_dir().display()
            );
            let mut last_percent = 255u8;
            let path = manager.install_model(&package, &AtomicBool::new(false), |progress| {
                let percent = progress.percent();
                if percent != last_percent || progress.stage != ModelInstallStage::Downloading {
                    last_percent = percent;
                    eprintln!("[{percent:3}%] {:?} {}", progress.stage, progress.file_name);
                }
            })?;
            println!("{}", path.display());
            Ok(())
        }
        "-h" | "--help" => {
            println!("usage: localocr-cli model <list|install> [package-id]");
            Ok(())
        }
        other => Err(format!("unknown model command {other:?}").into()),
    }
}

fn run_text_command(arguments: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let Some(command) = arguments.first().map(String::as_str) else {
        return Err("usage: localocr-cli text <list|install|remove> [package-id]".into());
    };
    let config = AppConfig::from_env();
    let manager = TextModelManager::new(&config.models_dir)?;
    let package = builtin_text_package();
    match command {
        "list" => {
            let installed = manager.installed_model(PPOCRV6_TEXT_MODEL_ID).is_some();
            println!(
                "{} {} {:.1} MB {} {}",
                package.id,
                package.version,
                package.total_size_bytes() as f64 / 1_000_000.0,
                if installed {
                    "installed"
                } else {
                    "not-installed"
                },
                package.license
            );
            Ok(())
        }
        "install" => {
            let requested = arguments
                .get(1)
                .map(String::as_str)
                .unwrap_or(PPOCRV6_TEXT_MODEL_ID);
            if requested != package.id {
                return Err(format!("unknown text model package {requested:?}").into());
            }
            eprintln!(
                "Installing {} ({:.1} MB) into {}",
                package.display_name,
                package.total_size_bytes() as f64 / 1_000_000.0,
                config.models_dir.display()
            );
            let mut last_percent = 255u8;
            let path = manager.install(&package, &AtomicBool::new(false), |progress| {
                let percent = progress.percent();
                if percent != last_percent || progress.stage != ModelInstallStage::Downloading {
                    last_percent = percent;
                    eprintln!("[{percent:3}%] {:?} {}", progress.stage, progress.file_name);
                }
            })?;
            println!("{}", path.display());
            Ok(())
        }
        "remove" => {
            let requested = arguments
                .get(1)
                .map(String::as_str)
                .unwrap_or(PPOCRV6_TEXT_MODEL_ID);
            if requested != package.id {
                return Err(format!("unknown text model package {requested:?}").into());
            }
            manager.remove(&package)?;
            println!("removed {}", package.id);
            Ok(())
        }
        "-h" | "--help" => {
            println!("usage: localocr-cli text <list|install|remove> [package-id]");
            Ok(())
        }
        other => Err(format!("unknown text command {other:?}").into()),
    }
}

fn run_runtime_command(arguments: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let Some(command) = arguments.first().map(String::as_str) else {
        return Err("usage: localocr-cli runtime <list|install> [runtime-id]".into());
    };
    let config = AppConfig::from_env();
    let manager = RuntimeManager::new(&config.runtimes_dir)?;
    match command {
        "list" => {
            for package in builtin_runtime_catalog() {
                let installed = manager.installed_runtime(&package.id).is_some();
                println!(
                    "{} {} {:.1} MB {} {}",
                    package.id,
                    package.version,
                    package.size_bytes as f64 / 1_000_000.0,
                    if installed {
                        "installed"
                    } else {
                        "not-installed"
                    },
                    package.license
                );
            }
            Ok(())
        }
        "install" => {
            let requested = arguments
                .get(1)
                .map(String::as_str)
                .unwrap_or(LLAMA_CPU_RUNTIME_ID);
            let package = builtin_runtime_catalog()
                .into_iter()
                .find(|package| package.id == requested)
                .ok_or_else(|| format!("unknown runtime package {requested:?}"))?;
            eprintln!(
                "Installing {} into {}",
                package.display_name,
                manager.runtimes_dir().display()
            );
            let mut last_percent = 255u8;
            let path = manager.install_runtime(&package, &AtomicBool::new(false), |progress| {
                let percent = progress.percent();
                if percent != last_percent || progress.stage != RuntimeInstallStage::Downloading {
                    last_percent = percent;
                    eprintln!("[{percent:3}%] {:?}", progress.stage);
                }
            })?;
            println!("{}", path.display());
            Ok(())
        }
        "-h" | "--help" => {
            println!("usage: localocr-cli runtime <list|install> [runtime-id]");
            Ok(())
        }
        other => Err(format!("unknown runtime command {other:?}").into()),
    }
}

fn print_recognition_help() {
    println!(
        "Usage:\n  localocr-cli [recognize] [--mode text|formula|table|handwriting|auto] [--json] [--stream] <image>\n  localocr-cli model <list|install> [package-id]\n  localocr-cli runtime <list|install> [runtime-id]\n  localocr-cli layout <list|install> [package-id]\n  localocr-cli text <list|install|remove> [package-id]"
    );
}
