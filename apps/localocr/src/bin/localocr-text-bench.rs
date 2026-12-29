//! Benchmarks the PP-OCRv6 text pipeline across thread counts, detector limits,
//! and ONNX Runtime CPU arena settings on local images.
//!
//! Usage:
//!   cargo run --release -p localocr --bin localocr-text-bench -- <image>...

use std::path::PathBuf;
use std::time::Instant;

use localocr_core::{
    AppConfig, OcrCancellationToken, RecognitionMode, RecognitionRuntime, TextExecutionProvider,
};

fn parse_env_usize(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let images: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    if images.is_empty() {
        return Err("usage: localocr-text-bench <image>...".into());
    }

    let base = AppConfig::from_env();
    let max_threads = parse_env_usize("LOCALOCR_BENCH_MAX_THREADS", 6).clamp(1, 12);
    let repetitions = parse_env_usize("LOCALOCR_BENCH_REPEATS", 2).clamp(1, 10);
    let mut variants = Vec::new();
    for threads in 1..=max_threads {
        variants.push((
            format!("threads={threads}"),
            threads,
            base.text_det_max_side,
            base.text_det_max_pixels,
        ));
    }
    for side in [480, 640, 736, 960, 1280, 1600] {
        variants.push((
            format!("threads={} det_side={side}", base.text_threads),
            base.text_threads,
            side,
            u64::from(side) * u64::from(side),
        ));
    }
    for threads in [2, 4, 6] {
        if threads <= max_threads {
            variants.push((
                format!("threads={threads} det_side=1280"),
                threads,
                1280,
                1_000_000,
            ));
        }
    }
    if std::env::var_os("LOCALOCR_BENCH_DML").is_some() {
        variants.push((
            format!("threads={} directml", base.text_threads),
            base.text_threads,
            base.text_det_max_side,
            base.text_det_max_pixels,
        ));
    }
    if let Ok(pairs) = std::env::var("LOCALOCR_BENCH_PAIRS") {
        variants.clear();
        for pair in pairs.split(';').filter(|item| !item.trim().is_empty()) {
            if pair.trim() == "adaptive" {
                variants.push((
                    "adaptive".to_string(),
                    base.text_threads,
                    base.text_det_max_side,
                    base.text_det_max_pixels,
                ));
                continue;
            }
            let (side, pixels) = pair
                .split_once('x')
                .and_then(|(s, p)| s.parse::<u32>().ok().zip(p.parse::<u64>().ok()))
                .unwrap_or((base.text_det_max_side, base.text_det_max_pixels));
            variants.push((
                format!("det={side}/{pixels}"),
                base.text_threads,
                side,
                pixels,
            ));
        }
    }

    let cancellation = OcrCancellationToken::new();
    println!("timestamp_ms,name,width,height,variant,cold_ms,warm_ms,chars");
    for image in &images {
        let name = image
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (width, height) = image::image_dimensions(image).unwrap_or((0, 0));
        println!("image={name} size={width}x{height} repeats={repetitions}");
        for (label, threads, det_side, det_pixels) in &variants {
            let mut config = base.clone();
            config.text_threads = *threads;
            config.text_det_max_side = *det_side;
            config.text_det_max_pixels = *det_pixels;
            config.text_det_adaptive = label == "adaptive";
            if label.contains("directml") {
                config.text_execution_provider = TextExecutionProvider::DirectMl;
            }
            let mut runtime = RecognitionRuntime::new(config);
            let mut timings = Vec::new();
            let mut chars = 0;
            for _ in 0..repetitions {
                let started = Instant::now();
                match runtime.recognize(RecognitionMode::Text, image, &cancellation) {
                    Ok(result) => {
                        timings.push(started.elapsed().as_secs_f64() * 1000.0);
                        chars = result.text.chars().count();
                    }
                    Err(error) => {
                        println!("  {label:<36} ERROR {error}");
                        break;
                    }
                }
            }
            if timings.len() == repetitions {
                let cold = timings[0];
                let warm = if timings.len() > 1 {
                    timings[1..].iter().sum::<f64>() / (timings.len() - 1) as f64
                } else {
                    cold
                };
                println!("  {label:<36} cold={cold:7.1}ms warm={warm:7.1}ms chars={chars}");
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_millis())
                    .unwrap_or(0);
                println!("{stamp},{name},{width},{height},{label},{cold:.1},{warm:.1},{chars}");
            }
        }
    }
    Ok(())
}
