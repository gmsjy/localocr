//! Measures recognition and result-preview latency on local images.
//!
//! Usage:
//!   cargo run --release -p localocr --bin localocr-bench -- <image>...

use std::path::PathBuf;
use std::time::Instant;

use localocr_core::{AppConfig, OcrCancellationToken, RecognitionMode, RecognitionRuntime};

#[path = "../document_preview.rs"]
#[allow(dead_code)]
mod document_preview;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let images: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    if images.is_empty() {
        return Err("usage: localocr-bench <image>...".into());
    }

    let config = AppConfig::from_env();
    let mut runtime = RecognitionRuntime::new(config);
    let cancellation = OcrCancellationToken::new();

    for image in &images {
        let name = image
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();

        let started = Instant::now();
        let _cold = runtime.recognize(RecognitionMode::Text, image, &cancellation)?;
        let cold_ms = started.elapsed().as_secs_f64() * 1000.0;

        let started = Instant::now();
        let warm = runtime.recognize(RecognitionMode::Text, image, &cancellation)?;
        let warm_ms = started.elapsed().as_secs_f64() * 1000.0;

        let started = Instant::now();
        let preview_cold = document_preview::render_preview(
            RecognitionMode::Text,
            &warm.text,
            document_preview::PreviewSyntax::Latex,
        );
        let preview_cold_ms = started.elapsed().as_secs_f64() * 1000.0;

        let started = Instant::now();
        let preview_warm = document_preview::render_preview(
            RecognitionMode::Text,
            &warm.text,
            document_preview::PreviewSyntax::Latex,
        );
        let preview_warm_ms = started.elapsed().as_secs_f64() * 1000.0;

        println!(
            concat!(
                "{{\"image\":\"{}\",\"regions\":{},\"chars\":{},",
                "\"cold_ms\":{:.1},\"warm_ms\":{:.1},",
                "\"preview_cold_ms\":{:.1},\"preview_warm_ms\":{:.1},",
                "\"preview_ok\":{},\"preview_note\":\"{}\"}}"
            ),
            name,
            warm.regions.len(),
            warm.text.chars().count(),
            cold_ms,
            warm_ms,
            preview_cold_ms,
            preview_warm_ms,
            preview_cold.is_some() && preview_warm.is_some(),
            preview_warm
                .as_ref()
                .map(|preview| preview.note.replace('"', "'"))
                .unwrap_or_default(),
        );
    }
    Ok(())
}
