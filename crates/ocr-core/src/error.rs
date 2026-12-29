use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum OcrError {
    #[error("OCR operation was cancelled")]
    Cancelled,

    #[error("PP-OCRv6 recognition failed: {0}")]
    RapidOcr(#[from] rapidocr_core::OcrError),

    #[error("failed to read image {path}: {source}")]
    ReadImage {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("unsupported image format for VLM request: {0} (use PNG, JPEG, or WebP)")]
    UnsupportedImageFormat(PathBuf),

    #[error("image processing failed: {0}")]
    Image(#[from] image::ImageError),

    #[error("layout analysis failed: {0}")]
    Layout(String),

    #[error("failed to build VLM request: {0}")]
    BuildRequest(#[from] reqwest::Error),

    #[error("local VLM request failed: {0}")]
    VlmTransport(String),

    #[error("required local model or runtime is missing: {0}")]
    ModelMissing(String),

    #[error("local VLM returned HTTP {status}: {body}")]
    VlmHttp { status: u16, body: String },

    #[error("local VLM timed out: {0}")]
    Timeout(String),

    #[error("invalid response from local VLM: {0}")]
    VlmResponse(String),
}
