use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{RecognitionMode, RecognitionResult};

pub const PROTOCOL_VERSION: u16 = 2;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerRequest {
    Hello {
        protocol: u16,
        client: String,
    },
    Recognize {
        id: String,
        mode: RecognitionMode,
        image_path: PathBuf,
    },
    Cancel {
        id: String,
    },
    Warmup {
        id: String,
    },
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressStage {
    LoadingModel,
    StartingVlm,
    Recognizing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressInfo {
    pub stage: ProgressStage,
    pub current: Option<usize>,
    pub total: Option<usize>,
    pub detail: Option<String>,
}

impl ProgressInfo {
    pub fn stage(stage: ProgressStage) -> Self {
        Self {
            stage,
            current: None,
            total: None,
            detail: None,
        }
    }

    pub fn region(stage: ProgressStage, current: usize, total: usize, detail: &str) -> Self {
        Self {
            stage,
            current: Some(current),
            total: Some(total.max(1)),
            detail: Some(detail.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerErrorCode {
    InvalidRequest,
    ModelMissing,
    ModelLoad,
    EngineUnavailable,
    ImageInvalid,
    ResourceLimit,
    VlmUnavailable,
    VlmError,
    InvalidResponse,
    Cancelled,
    Timeout,
    Internal,
}

impl WorkerErrorCode {
    pub const fn retryable(&self) -> bool {
        matches!(
            self,
            Self::EngineUnavailable | Self::VlmUnavailable | Self::Timeout
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerEvent {
    Hello {
        protocol: u16,
        worker: String,
        capabilities: Vec<String>,
    },
    Progress {
        id: String,
        stage: ProgressStage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        current: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Partial {
        id: String,
        delta: String,
    },
    Result {
        id: String,
        document: RecognitionResult,
    },
    WarmedUp {
        id: String,
    },
    Error {
        id: String,
        code: WorkerErrorCode,
        message: String,
        retryable: bool,
    },
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{PROTOCOL_VERSION, ProgressStage, WorkerErrorCode, WorkerEvent, WorkerRequest};
    use crate::RecognitionMode;

    #[test]
    fn request_round_trip_uses_tagged_json() {
        let request = WorkerRequest::Recognize {
            id: "job-1".into(),
            mode: RecognitionMode::Formula,
            image_path: PathBuf::from(r"C:\temp\input.png"),
        };
        let json = serde_json::to_string(&request).unwrap();
        assert!(json.contains(r#""type":"recognize""#));
        assert!(json.contains(r#""mode":"formula""#));
        assert_eq!(
            serde_json::from_str::<WorkerRequest>(&json).unwrap(),
            request
        );
    }

    #[test]
    fn event_round_trip_keeps_error_metadata() {
        let event = WorkerEvent::Error {
            id: "job-1".into(),
            code: WorkerErrorCode::VlmUnavailable,
            message: "not running".into(),
            retryable: true,
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains(r#""type":"error""#));
        assert_eq!(serde_json::from_str::<WorkerEvent>(&json).unwrap(), event);
    }

    #[test]
    fn hello_has_stable_protocol_version() {
        let event = WorkerEvent::Hello {
            protocol: PROTOCOL_VERSION,
            worker: "test".into(),
            capabilities: vec!["text".into()],
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains(r#""protocol":2"#));
    }

    #[test]
    fn partial_event_round_trips_as_delta() {
        let event = WorkerEvent::Partial {
            id: "job-1".into(),
            delta: "<fcel>A<nl>".into(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains(r#""type":"partial""#));
        assert_eq!(serde_json::from_str::<WorkerEvent>(&json).unwrap(), event);
    }

    #[test]
    fn progress_stage_serializes_as_snake_case() {
        let value = serde_json::to_string(&ProgressStage::LoadingModel).unwrap();
        assert_eq!(value, r#""loading_model""#);
    }

    #[test]
    fn progress_event_keeps_optional_region_details_and_old_payloads() {
        let event = WorkerEvent::Progress {
            id: "job-1".into(),
            stage: ProgressStage::Recognizing,
            current: Some(2),
            total: Some(5),
            detail: Some("formula".into()),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains(r#""current":2"#));
        assert!(json.contains(r#""detail":"formula""#));
        assert_eq!(serde_json::from_str::<WorkerEvent>(&json).unwrap(), event);

        let legacy = r#"{"type":"progress","id":"job-1","stage":"recognizing"}"#;
        assert_eq!(
            serde_json::from_str::<WorkerEvent>(legacy).unwrap(),
            WorkerEvent::Progress {
                id: "job-1".into(),
                stage: ProgressStage::Recognizing,
                current: None,
                total: None,
                detail: None,
            }
        );
    }
}
