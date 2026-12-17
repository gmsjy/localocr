use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use reqwest::StatusCode;
use reqwest::blocking::Client;

pub(crate) enum DownloadError {
    Cancelled,
    Failed(String),
}

pub(crate) fn download_resumable<F>(
    client: &Client,
    urls: &[String],
    part_path: &Path,
    expected_size: u64,
    cancelled: &AtomicBool,
    mut on_progress: F,
) -> Result<(), DownloadError>
where
    F: FnMut(u64),
{
    let mut last_error = String::new();
    for url in urls {
        if cancelled.load(Ordering::Acquire) {
            return Err(DownloadError::Cancelled);
        }
        match download_from_url(
            client,
            url,
            part_path,
            expected_size,
            cancelled,
            &mut on_progress,
        ) {
            Ok(()) => return Ok(()),
            Err(DownloadError::Cancelled) => return Err(DownloadError::Cancelled),
            Err(DownloadError::Failed(error)) => last_error = error,
        }
    }
    Err(DownloadError::Failed(if last_error.is_empty() {
        "no download source is configured".to_string()
    } else {
        last_error
    }))
}

fn download_from_url<F>(
    client: &Client,
    url: &str,
    part_path: &Path,
    expected_size: u64,
    cancelled: &AtomicBool,
    on_progress: &mut F,
) -> Result<(), DownloadError>
where
    F: FnMut(u64),
{
    if part_path
        .metadata()
        .map(|metadata| metadata.len() > expected_size)
        .unwrap_or(false)
    {
        let _ = fs::remove_file(part_path);
    }
    let existing = part_path
        .metadata()
        .map(|metadata| metadata.len())
        .unwrap_or(0);

    let mut request = client.get(url);
    if existing > 0 {
        request = request.header(reqwest::header::RANGE, format!("bytes={existing}-"));
    }
    let mut response = request
        .send()
        .map_err(|error| DownloadError::Failed(describe_error(&error)))?;
    let status = response.status();
    let append = match status {
        StatusCode::PARTIAL_CONTENT if existing > 0 => true,
        StatusCode::OK => false,
        StatusCode::RANGE_NOT_SATISFIABLE if existing == expected_size => return Ok(()),
        other => {
            return Err(DownloadError::Failed(format!(
                "{url} returned HTTP {other}"
            )));
        }
    };
    if status == StatusCode::OK && existing > 0 {
        let _ = fs::remove_file(part_path);
    }

    let mut output = OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .open(part_path)
        .map_err(|error| DownloadError::Failed(error.to_string()))?;
    let mut downloaded = if append { existing } else { 0 };
    let mut last_reported = downloaded;
    let mut buffer = vec![0u8; 256 * 1024];

    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err(DownloadError::Cancelled);
        }
        let read = response
            .read(&mut buffer)
            .map_err(|error| DownloadError::Failed(describe_error(&error)))?;
        if read == 0 {
            break;
        }
        output
            .write_all(&buffer[..read])
            .map_err(|error| DownloadError::Failed(error.to_string()))?;
        downloaded = downloaded.saturating_add(read as u64);
        if downloaded.saturating_sub(last_reported) >= 1024 * 1024 || downloaded == expected_size {
            on_progress(downloaded);
            last_reported = downloaded;
        }
    }
    output
        .flush()
        .map_err(|error| DownloadError::Failed(error.to_string()))?;
    on_progress(downloaded);
    Ok(())
}

fn describe_error(error: &(dyn std::error::Error + 'static)) -> String {
    let mut description = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        description.push_str(": ");
        description.push_str(&cause.to_string());
        source = cause.source();
    }
    description
}
