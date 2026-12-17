//! Prints per-stage OCR timings for benchmark images.
//!
//! Usage:
//!   cargo run --release -p rapidocr-core --example bench_stages -- <image>...
//!
//! The pipeline mirrors localocr's text path: no classification, four intra-op
//! threads, detector input limited to 1600 px / 1.5 MP.

use std::{env, path::PathBuf, time::Instant};

use rapidocr_core::{
    config::{DetInputLimits, DetOverflowBehavior, InferenceOptions, PipelineConfig},
    model::{model_set_by_name, ModelCache, ModelDownloadMode, DEFAULT_MODEL_SET_NAME},
    OcrRuntime, RapidOcr,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let images: Vec<PathBuf> = env::args().skip(1).map(PathBuf::from).collect();
    if images.is_empty() {
        return Err(
            "usage: cargo run --release -p rapidocr-core --example bench_stages -- <image>..."
                .into(),
        );
    }
    let runs = env::var("BENCH_RUNS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(3)
        .max(1);
    let model_dir = env::var_os("LOCALOCR_MODEL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA"))
                .join("LocalOCR")
                .join("models")
        });

    let cache = ModelCache::new(model_dir);
    let model_set = model_set_by_name(DEFAULT_MODEL_SET_NAME).expect("default model set");
    let pipeline = PipelineConfig::without_cls();
    cache.ensure_model_set_for_pipeline(model_set, pipeline, ModelDownloadMode::Never)?;

    let threads = env::var("BENCH_THREADS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(4)
        .max(1);
    let batch = env::var("BENCH_BATCH")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0);
    let inference = InferenceOptions::new().with_intra_threads(threads);
    let mut config = cache
        .config_for(model_set)
        .with_pipeline(pipeline)
        .with_inference_options(inference);
    if let (Some(batch), Some(rec)) = (batch, config.rec.as_mut()) {
        rec.batch_size = batch;
    }
    if let Some(detector) = config.det.as_mut() {
        detector.input_limits =
            DetInputLimits::new(Some(1600), Some(1_500_000), DetOverflowBehavior::Downscale);
    }

    let runtime = OcrRuntime::new()?;
    let load_start = Instant::now();
    let mut ocr = RapidOcr::new_with_runtime(config, &runtime)?;
    eprintln!(
        "engine_load_ms={:.1} threads={threads} batch={}",
        load_start.elapsed().as_secs_f64() * 1000.0,
        ocr.config()
            .rec
            .as_ref()
            .map(|rec| rec.batch_size)
            .unwrap_or(0)
    );

    for path in &images {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        for run in 1..=runs {
            let timed = if run == 1 {
                ocr.run_path_timed(path)?
            } else {
                let image = image::open(path)?.to_rgb8();
                ocr.run_image_timed(&image)?
            };
            let timings = &timed.timings;
            println!(
                concat!(
                    "{{\"image\":\"{}\",\"run\":{},\"lines\":{},",
                    "\"total_ms\":{:.1},\"image_load_ms\":{:.1},\"pipeline_preprocess_ms\":{:.1},",
                    "\"det_preprocess_ms\":{:.1},\"det_inference_ms\":{:.1},\"det_postprocess_ms\":{:.1},",
                    "\"crop_ms\":{:.1},\"rec_preprocess_ms\":{:.1},\"rec_inference_ms\":{:.1},",
                    "\"rec_decode_ms\":{:.1},\"output_filter_ms\":{:.1}}}"
                ),
                name,
                run,
                timed.output.lines.len(),
                timings.total_ms,
                timings.image_load_ms,
                timings.pipeline_preprocess_ms,
                timings.det_preprocess_ms,
                timings.det_inference_ms,
                timings.det_postprocess_ms,
                timings.crop_ms,
                timings.rec_preprocess_ms,
                timings.rec_inference_ms,
                timings.rec_decode_ms,
                timings.output_filter_ms,
            );
        }
    }
    Ok(())
}
