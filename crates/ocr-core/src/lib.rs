mod config;
mod document;
mod download;
mod error;
mod export;
mod layout_engine;
mod layout_model;
pub mod models;
mod otsl;
pub mod protocol;
mod rapid_engine;
mod runtime;
mod runtimes;
mod text_model;
mod types;
mod vlm;
mod vlm_server;

use std::path::Path;

pub use config::{AppConfig, TextExecutionProvider, VlmConfig, adaptive_text_det_limits};
pub use document::{
    BlockContent, BlockRole, BoundingBox, DocumentBlock, DocumentPage, RecognitionDocument, Table,
    TableCell,
};
pub use error::OcrError;
pub use export::{ExportError, ExportFormat, export_document};
pub use layout_engine::{LayoutDetection, LayoutEngine, LayoutKind};
pub use layout_model::{
    InstalledLayoutModelManifest, LayoutInstallProgress, LayoutInstallStage, LayoutModelError,
    LayoutModelManager, LayoutModelPackage, PADDLE_LAYOUT_MODEL_ID, builtin_layout_package,
};
pub use otsl::{
    MarkdownTable, OtslError, parse_markdown_table, parse_otsl, table_to_clipboard_html,
    table_to_csv, table_to_html, table_to_markdown, table_to_tsv,
};
pub use rapidocr_core::OcrCancellationToken;
pub use rapidocr_core::OcrErrorKind;
pub use runtime::RecognitionRuntime;
pub use runtimes::{
    InstalledRuntimeManifest, LLAMA_CPU_RUNTIME_ID, RuntimeBackend, RuntimeError,
    RuntimeInstallProgress, RuntimeInstallStage, RuntimeManager, RuntimePackage,
    builtin_runtime_catalog,
};
pub use text_model::{
    InstalledTextModelManifest, PPOCRV6_TEXT_MODEL_ID, TextModelManager, TextModelPackage,
    builtin_text_package,
};
pub use types::{RecognitionMode, RecognitionResult, TextRegion};

pub fn recognize_file(
    mode: RecognitionMode,
    image_path: impl AsRef<Path>,
    config: &AppConfig,
) -> Result<RecognitionResult, OcrError> {
    let mut runtime = RecognitionRuntime::new(config.clone());
    runtime.recognize(mode, image_path.as_ref(), &OcrCancellationToken::new())
}
