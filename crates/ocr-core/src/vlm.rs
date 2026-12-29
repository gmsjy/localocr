use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::StreamExt;
use image::ImageEncoder;
use image::imageops::FilterType;
use reqwest::Client;
use serde_json::{Value, json};
use tokio::time::Duration as TokioDuration;

use crate::{OcrCancellationToken, OcrError, RecognitionMode, VlmConfig};

#[allow(dead_code)]
pub(crate) fn recognize(
    mode: RecognitionMode,
    image_path: &Path,
    config: &VlmConfig,
    cancellation: &OcrCancellationToken,
) -> Result<String, OcrError> {
    recognize_stream(mode, image_path, config, cancellation, &mut |_| {})
}

pub(crate) fn recognize_stream(
    mode: RecognitionMode,
    image_path: &Path,
    config: &VlmConfig,
    cancellation: &OcrCancellationToken,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String, OcrError> {
    let image = image::open(image_path).map_err(OcrError::Image)?.to_rgb8();
    recognize_image_stream(mode, &image, config, cancellation, on_delta)
}

#[allow(dead_code)]
pub(crate) fn recognize_image(
    mode: RecognitionMode,
    image: &image::RgbImage,
    config: &VlmConfig,
    cancellation: &OcrCancellationToken,
) -> Result<String, OcrError> {
    recognize_image_stream(mode, image, config, cancellation, &mut |_| {})
}

pub(crate) fn recognize_image_stream(
    mode: RecognitionMode,
    image: &image::RgbImage,
    config: &VlmConfig,
    cancellation: &OcrCancellationToken,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String, OcrError> {
    check_cancelled(cancellation)?;
    let (width, height) = constrained_dimensions(
        image.width(),
        image.height(),
        config.image_max_side,
        config.image_max_pixels,
    );
    let resized = (width != image.width() || height != image.height())
        .then(|| image::imageops::resize(image, width, height, FilterType::CatmullRom));
    let image = resized.as_ref().unwrap_or(image);
    let mut image_bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut image_bytes)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(OcrError::Image)?;
    recognize_bytes_stream(
        mode,
        &image_bytes,
        "image/png",
        config,
        cancellation,
        on_delta,
    )
}

fn constrained_dimensions(width: u32, height: u32, max_side: u32, max_pixels: u64) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (width, height);
    }
    let max_side = max_side.max(1);
    let max_pixels = max_pixels.max(1);
    let longest = width.max(height);
    let mut scale = 1.0f64;
    if longest > max_side {
        scale = scale.min(f64::from(max_side) / f64::from(longest));
    }
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels > max_pixels {
        scale = scale.min((max_pixels as f64 / pixels as f64).sqrt());
    }
    if scale >= 1.0 {
        return (width, height);
    }

    let mut scaled_width = ((f64::from(width) * scale).floor() as u32).max(1);
    let mut scaled_height = ((f64::from(height) * scale).floor() as u32).max(1);
    while u64::from(scaled_width).saturating_mul(u64::from(scaled_height)) > max_pixels {
        if scaled_width >= scaled_height && scaled_width > 1 {
            scaled_width -= 1;
        } else if scaled_height > 1 {
            scaled_height -= 1;
        } else {
            break;
        }
    }
    (scaled_width.min(max_side), scaled_height.min(max_side))
}

fn recognize_bytes_stream(
    mode: RecognitionMode,
    image_bytes: &[u8],
    mime: &str,
    config: &VlmConfig,
    cancellation: &OcrCancellationToken,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String, OcrError> {
    check_cancelled(cancellation)?;
    let image_url = format!("data:{mime};base64,{}", STANDARD.encode(image_bytes));
    let prompt = config.prompt_for(mode);

    let body = json!({
        "model": config.model,
        "messages": [{
            "role": "user",
            "content": [
                {"type": "image_url", "image_url": {"url": image_url}},
                {"type": "text", "text": prompt}
            ]
        }],
        "temperature": 0.0,
        "max_tokens": config.max_tokens,
        "stream": true
    });

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| OcrError::VlmTransport(error.to_string()))?;
    runtime.block_on(async {
        let timeout_seconds = config.timeout_seconds.max(1);
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(
                timeout_seconds.min(config.health_timeout_seconds.max(1)),
            ))
            .timeout(Duration::from_secs(timeout_seconds))
            .build()?;
        let mut request = client.post(&config.endpoint).json(&body);
        if let Some(api_key) = &config.api_key {
            request = request.bearer_auth(api_key);
        }

        let deadline = tokio::time::sleep(Duration::from_secs(timeout_seconds));
        tokio::pin!(deadline);
        let response = tokio::select! {
            biased;
            () = wait_for_cancellation(cancellation) => return Err(OcrError::Cancelled),
            () = &mut deadline => return Err(vlm_timeout_error(timeout_seconds)),
            response = request.send() => response.map_err(|error| {
                map_vlm_transport_error(error, timeout_seconds, &config.endpoint)
            })?,
        };
        let status = response.status();
        if !status.is_success() {
            let payload = tokio::select! {
                biased;
                () = wait_for_cancellation(cancellation) => return Err(OcrError::Cancelled),
                () = &mut deadline => return Err(vlm_timeout_error(timeout_seconds)),
                payload = response.text() => payload.map_err(|error| {
                    map_vlm_transport_error(error, timeout_seconds, &config.endpoint)
                })?,
            };
            return Err(OcrError::VlmHttp {
                status: status.as_u16(),
                body: truncate(&payload, 600),
            });
        }

        let mut stream = response.bytes_stream();
        let mut raw = Vec::new();
        let mut buffer = String::new();
        let mut full = String::new();
        let mut saw_data = false;
        let mut saw_delta = false;
        loop {
            let next = tokio::select! {
                biased;
                () = wait_for_cancellation(cancellation) => return Err(OcrError::Cancelled),
                () = &mut deadline => return Err(vlm_timeout_error(timeout_seconds)),
                next = stream.next() => next,
            };
            let Some(chunk) = next else {
                break;
            };
            let chunk = chunk.map_err(|error| {
                map_vlm_transport_error(error, timeout_seconds, &config.endpoint)
            })?;
            raw.extend_from_slice(&chunk);
            buffer.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(position) = buffer.find('\n') {
                let line = buffer[..position].trim_end_matches('\r').to_string();
                buffer.drain(..=position);
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim();
                if data.is_empty() {
                    continue;
                }
                if data == "[DONE]" {
                    return finish_stream(mode, &full);
                }
                saw_data = true;
                let value: Value = serde_json::from_str(data).map_err(|error| {
                    OcrError::VlmResponse(format!("stream JSON decode failed: {error}"))
                })?;
                if let Some(error) = value.pointer("/error/message").and_then(Value::as_str) {
                    return Err(OcrError::VlmResponse(error.to_string()));
                }
                if let Some(delta) = value.pointer("/choices/0/delta/content") {
                    for piece in content_pieces(delta) {
                        saw_delta = true;
                        full.push_str(&piece);
                        on_delta(&piece);
                    }
                } else if !saw_delta
                    && let Some(content) = value.pointer("/choices/0/message/content")
                {
                    for piece in content_pieces(content) {
                        full.push_str(&piece);
                        on_delta(&piece);
                    }
                }
            }
        }
        if !saw_data {
            let value: Value = serde_json::from_slice(&raw)
                .map_err(|error| OcrError::VlmResponse(format!("JSON decode failed: {error}")))?;
            let text = extract_content(&value)?;
            on_delta(&text);
            return Ok(normalize_model_output(mode, &text));
        }
        finish_stream(mode, &full)
    })
}

fn finish_stream(mode: RecognitionMode, text: &str) -> Result<String, OcrError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(OcrError::VlmResponse("model returned empty content".into()));
    }
    Ok(normalize_model_output(mode, text))
}

fn content_pieces(content: &Value) -> Vec<String> {
    match content {
        Value::String(text) => vec![text.clone()],
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| {
                part.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| part.as_str())
                    .map(str::to_string)
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn check_cancelled(cancellation: &OcrCancellationToken) -> Result<(), OcrError> {
    if cancellation.is_cancelled() {
        Err(OcrError::Cancelled)
    } else {
        Ok(())
    }
}

fn vlm_timeout_error(timeout_seconds: u64) -> OcrError {
    OcrError::Timeout(format!("VLM 请求超过 {timeout_seconds} 秒未完成"))
}

fn map_vlm_transport_error(
    error: reqwest::Error,
    timeout_seconds: u64,
    endpoint: &str,
) -> OcrError {
    if error.is_timeout() {
        vlm_timeout_error(timeout_seconds)
    } else {
        OcrError::VlmTransport(format!(
            "{error}. Start a local llama-server at {endpoint} or set LOCALOCR_VLM_URL"
        ))
    }
}

async fn wait_for_cancellation(cancellation: &OcrCancellationToken) {
    while !cancellation.is_cancelled() {
        tokio::time::sleep(TokioDuration::from_millis(10)).await;
    }
}

fn normalize_model_output(mode: RecognitionMode, output: &str) -> String {
    let mut text = output.trim();
    if let Some(unfenced) = strip_code_fence(text) {
        text = unfenced.trim();
    }
    if mode != RecognitionMode::Formula {
        return text.to_string();
    }
    for (opening, closing) in [("$$", "$$"), ("\\[", "\\]"), ("\\(", "\\)"), ("$", "$")] {
        if let Some(inner) = text
            .strip_prefix(opening)
            .and_then(|value| value.strip_suffix(closing))
        {
            return inner.trim().to_string();
        }
    }
    text.to_string()
}

fn strip_code_fence(text: &str) -> Option<&str> {
    let first_line_end = text.find('\n')?;
    let first_line = text[..first_line_end].trim();
    if !first_line.starts_with("```") {
        return None;
    }
    let body = &text[first_line_end + 1..];
    body.trim_end().strip_suffix("```").map(str::trim)
}

fn extract_content(value: &Value) -> Result<String, OcrError> {
    let content = value.pointer("/choices/0/message/content").ok_or_else(|| {
        let error = value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("missing choices[0].message.content");
        OcrError::VlmResponse(error.to_string())
    })?;

    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| {
                part.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| part.as_str())
            })
            .collect::<Vec<_>>()
            .join(""),
        _ => {
            return Err(OcrError::VlmResponse(
                "content is neither a string nor an array".to_string(),
            ));
        }
    };

    let text = text.trim();
    if text.is_empty() {
        return Err(OcrError::VlmResponse("model returned empty content".into()));
    }
    Ok(text.to_string())
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let shortened = chars.by_ref().take(max_chars).collect::<String>();
    if chars.next().is_some() {
        format!("{shortened}...")
    } else {
        shortened
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{constrained_dimensions, extract_content, normalize_model_output, recognize_image};
    use crate::{OcrCancellationToken, OcrError, RecognitionMode, VlmConfig};
    use image::{Rgb, RgbImage};
    use serde_json::json;

    #[test]
    fn constrains_large_vlm_inputs_without_upscaling() {
        assert_eq!(
            constrained_dimensions(4000, 1000, 2000, 10_000_000),
            (2000, 500)
        );
        assert_eq!(
            constrained_dimensions(1000, 1000, 2000, 250_000),
            (500, 500)
        );
        assert_eq!(
            constrained_dimensions(800, 600, 2048, 4_000_000),
            (800, 600)
        );
        let (width, height) = constrained_dimensions(7000, 5000, 2048, 4_000_000);
        assert!(width <= 2048 && height <= 2048);
        assert!(u64::from(width) * u64::from(height) <= 4_000_000);
    }

    #[test]
    fn extracts_string_and_part_array_content() {
        let string_content = json!({
            "choices": [{"message": {"content": "x^2 + 1"}}]
        });
        assert_eq!(extract_content(&string_content).unwrap(), "x^2 + 1");

        let parts_content = json!({
            "choices": [{"message": {"content": [
                {"type": "text", "text": "<table>"},
                {"type": "text", "text": "</table>"}
            ]}}]
        });
        assert_eq!(extract_content(&parts_content).unwrap(), "<table></table>");
    }

    #[test]
    fn reports_empty_content() {
        let value = json!({"choices": [{"message": {"content": "  "}}]});
        assert!(extract_content(&value).is_err());
    }

    #[test]
    fn normalizes_formula_delimiters_and_code_fences() {
        assert_eq!(
            normalize_model_output(RecognitionMode::Formula, "\\(x^2 + 1\\)"),
            "x^2 + 1"
        );
        assert_eq!(
            normalize_model_output(RecognitionMode::Formula, "$$\\frac{1}{2}$$"),
            "\\frac{1}{2}"
        );
        assert_eq!(
            normalize_model_output(RecognitionMode::Table, "```otsl\n<fcel>A<nl>\n```"),
            "<fcel>A<nl>"
        );
    }

    #[test]
    fn parses_sse_deltas_and_returns_normalized_content() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0u8; 8192];
            let _ = socket.read(&mut request);
            let body = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"```otsl\\n\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"<fcel>A<nl>\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"\\n```\"}}]}\n\n",
                "data: [DONE]\n\n"
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).unwrap();
        });
        let config = VlmConfig {
            endpoint: format!("http://{address}/v1/chat/completions"),
            model: "test".into(),
            api_key: None,
            timeout_seconds: 10,
            max_tokens: 16,
            text_prompt: "OCR:".into(),
            formula_prompt: "Formula Recognition:".into(),
            table_prompt: "Table Recognition:".into(),
            handwriting_prompt: "OCR:".into(),
            managed_startup: false,
            health_timeout_seconds: 5,
            gpu_layers: None,
            threads: None,
            image_max_side: 2048,
            image_max_pixels: 4_000_000,
        };
        let deltas = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let captured = std::sync::Arc::clone(&deltas);
        let text = super::recognize_image_stream(
            RecognitionMode::Table,
            &RgbImage::from_pixel(1, 1, Rgb([255, 255, 255])),
            &config,
            &OcrCancellationToken::new(),
            &mut |delta| {
                captured
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(delta.to_string());
            },
        )
        .unwrap();

        server.join().unwrap();
        assert_eq!(text, "<fcel>A<nl>");
        assert_eq!(
            deltas
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .concat(),
            "```otsl\n<fcel>A<nl>\n```"
        );
    }

    #[test]
    fn cancellation_aborts_a_blocked_vlm_request() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let (accepted_tx, accepted_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            accepted_tx.send(()).unwrap();
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            drop(stream);
        });
        let config = VlmConfig {
            endpoint: format!("http://{address}/v1/chat/completions"),
            model: "test".into(),
            api_key: None,
            timeout_seconds: 10,
            max_tokens: 16,
            text_prompt: "OCR:".into(),
            formula_prompt: "Formula Recognition:".into(),
            table_prompt: "Table Recognition:".into(),
            handwriting_prompt: "OCR:".into(),
            managed_startup: false,
            health_timeout_seconds: 5,
            gpu_layers: None,
            threads: None,
            image_max_side: 2048,
            image_max_pixels: 4_000_000,
        };
        let cancellation = OcrCancellationToken::new();
        let worker_cancellation = cancellation.clone();
        let (result_tx, result_rx) = mpsc::channel();
        let requester = thread::spawn(move || {
            let started = Instant::now();
            let result = recognize_image(
                RecognitionMode::Formula,
                &RgbImage::from_pixel(1, 1, Rgb([255, 255, 255])),
                &config,
                &worker_cancellation,
            );
            result_tx.send((result, started.elapsed())).unwrap();
        });

        accepted_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        thread::sleep(Duration::from_millis(50));
        cancellation.cancel();
        let (result, elapsed) = result_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let error = result.expect_err("the blocked request should be cancelled");
        assert!(matches!(error, OcrError::Cancelled));
        assert!(elapsed < Duration::from_secs(1));

        let _ = release_tx.send(());
        server.join().unwrap();
        requester.join().unwrap();
    }

    #[test]
    fn timeout_cuts_off_an_active_sse_stream() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0u8; 8192];
            let _ = socket.read(&mut request);
            let headers =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            if socket.write_all(headers.as_bytes()).is_err() {
                return;
            }
            for _ in 0..100 {
                if stop_rx.try_recv().is_ok() {
                    break;
                }
                let chunk = "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n";
                if socket
                    .write_all(chunk.as_bytes())
                    .and_then(|_| socket.flush())
                    .is_err()
                {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
        });
        let config = VlmConfig {
            endpoint: format!("http://{address}/v1/chat/completions"),
            model: "test".into(),
            api_key: None,
            timeout_seconds: 1,
            max_tokens: 16,
            text_prompt: "OCR:".into(),
            formula_prompt: "Formula Recognition:".into(),
            table_prompt: "Table Recognition:".into(),
            handwriting_prompt: "OCR:".into(),
            managed_startup: false,
            health_timeout_seconds: 5,
            gpu_layers: None,
            threads: None,
            image_max_side: 2048,
            image_max_pixels: 4_000_000,
        };
        let started = Instant::now();
        let result = super::recognize_image_stream(
            RecognitionMode::Formula,
            &RgbImage::from_pixel(1, 1, Rgb([255, 255, 255])),
            &config,
            &OcrCancellationToken::new(),
            &mut |_| {},
        );
        let elapsed = started.elapsed();
        let _ = stop_tx.send(());
        let _ = server.join();
        assert!(
            matches!(result, Err(OcrError::Timeout(_))),
            "expected timeout, got {result:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(800) && elapsed < Duration::from_secs(2),
            "elapsed: {elapsed:?}"
        );
    }
}
