use serde::{Deserialize, Serialize};

use crate::RecognitionDocument;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecognitionMode {
    Text,
    Formula,
    Table,
    Handwriting,
    Auto,
}

impl RecognitionMode {
    pub const ALL: [Self; 5] = [
        Self::Text,
        Self::Formula,
        Self::Table,
        Self::Handwriting,
        Self::Auto,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Text => "文字识别",
            Self::Formula => "公式识别",
            Self::Table => "表格识别",
            Self::Handwriting => "手写识别",
            Self::Auto => "智能识别",
        }
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Formula => "formula",
            Self::Table => "table",
            Self::Handwriting => "handwriting",
            Self::Auto => "auto",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "text" => Some(Self::Text),
            "formula" => Some(Self::Formula),
            "table" => Some(Self::Table),
            "handwriting" => Some(Self::Handwriting),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextRegion {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub text: String,
    pub confidence: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecognitionResult {
    pub mode: RecognitionMode,
    pub engine: String,
    pub text: String,
    pub regions: Vec<TextRegion>,
    pub elapsed_ms: u64,
    pub note: Option<String>,
    pub document: RecognitionDocument,
}

#[cfg(test)]
mod tests {
    use super::RecognitionMode;

    #[test]
    fn mode_keys_round_trip_and_reject_unknown_values() {
        for mode in RecognitionMode::ALL {
            assert_eq!(RecognitionMode::from_key(mode.key()), Some(mode));
        }
        assert_eq!(RecognitionMode::from_key("unknown"), None);
    }
}
