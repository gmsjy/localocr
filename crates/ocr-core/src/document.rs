use serde::{Deserialize, Serialize};

use crate::{RecognitionMode, TextRegion, parse_markdown_table};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecognitionDocument {
    pub pages: Vec<DocumentPage>,
}

impl RecognitionDocument {
    pub fn single_page(blocks: Vec<DocumentBlock>) -> Self {
        Self {
            pages: vec![DocumentPage {
                width: None,
                height: None,
                blocks,
            }],
        }
    }

    pub fn contains_table(&self) -> bool {
        self.pages
            .iter()
            .flat_map(|page| page.blocks.iter())
            .any(|block| matches!(block.content, BlockContent::Table(_)))
    }

    pub fn from_edited_text(mode: RecognitionMode, original: &Self, text: &str) -> Self {
        let engine_id = original
            .pages
            .iter()
            .flat_map(|page| page.blocks.iter())
            .next()
            .map(|block| block.engine_id.clone())
            .unwrap_or_else(|| "manual-edit".to_string());
        let content = match mode {
            RecognitionMode::Text => BlockContent::Text {
                text: text.to_string(),
            },
            RecognitionMode::Formula => BlockContent::Formula {
                latex: text.to_string(),
                display: true,
            },
            RecognitionMode::Table => parse_markdown_table(text)
                .map(BlockContent::Table)
                .unwrap_or_else(|_| BlockContent::Text {
                    text: text.to_string(),
                }),
            RecognitionMode::Handwriting => BlockContent::Handwriting {
                text: text.to_string(),
            },
            RecognitionMode::Auto => return parse_auto_edited_document(original, text),
        };
        Self::single_page(vec![DocumentBlock {
            id: "edited-1".to_string(),
            role: BlockRole::from(mode),
            bbox: None,
            content,
            engine_id,
            warnings: Vec::new(),
        }])
    }
}

fn parse_auto_edited_document(original: &RecognitionDocument, text: &str) -> RecognitionDocument {
    let fallback_engine = original
        .pages
        .iter()
        .flat_map(|page| page.blocks.iter())
        .next()
        .map(|block| block.engine_id.clone())
        .unwrap_or_else(|| "manual-edit".to_string());
    let lines = text
        .replace("\r\n", "\n")
        .lines()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut blocks: Vec<DocumentBlock> = Vec::new();
    let mut index = 0usize;

    while index < lines.len() {
        let line = &lines[index];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            index += 1;
            continue;
        }
        if trimmed.starts_with("> 注意：") {
            let warning = trimmed
                .strip_prefix("> 注意：")
                .unwrap_or(trimmed)
                .trim()
                .to_string();
            index += 1;
            if let Some(previous) = blocks.last_mut() {
                if !warning.is_empty() {
                    previous.warnings.push(warning);
                }
            } else if !warning.is_empty() {
                push_auto_block(
                    &mut blocks,
                    BlockRole::Text,
                    BlockContent::Text { text: warning },
                    original,
                    &fallback_engine,
                );
            }
            continue;
        }
        if trimmed == "$$" {
            let mut formula_lines = Vec::new();
            index += 1;
            while index < lines.len() && lines[index].trim() != "$$" {
                formula_lines.push(lines[index].as_str());
                index += 1;
            }
            if index < lines.len() {
                index += 1;
            }
            let latex = formula_lines.join("\n").trim().to_string();
            if !latex.is_empty() {
                push_auto_block(
                    &mut blocks,
                    BlockRole::Formula,
                    BlockContent::Formula {
                        latex,
                        display: true,
                    },
                    original,
                    &fallback_engine,
                );
            }
            continue;
        }
        if trimmed.starts_with('|') {
            let mut table_lines = Vec::new();
            while index < lines.len() {
                let candidate = lines[index].trim();
                if candidate.is_empty() || !candidate.starts_with('|') {
                    break;
                }
                table_lines.push(lines[index].as_str());
                index += 1;
            }
            let markdown = table_lines.join("\n");
            match parse_markdown_table(&markdown) {
                Ok(table) => push_auto_block(
                    &mut blocks,
                    BlockRole::Table,
                    BlockContent::Table(table),
                    original,
                    &fallback_engine,
                ),
                Err(_) => push_auto_block(
                    &mut blocks,
                    BlockRole::Text,
                    BlockContent::Text { text: markdown },
                    original,
                    &fallback_engine,
                ),
            }
            continue;
        }

        let mut text_lines = Vec::new();
        while index < lines.len() {
            let candidate = &lines[index];
            let candidate_trimmed = candidate.trim();
            if candidate_trimmed.is_empty()
                || candidate_trimmed == "$$"
                || candidate_trimmed.starts_with('|')
                || candidate_trimmed.starts_with("> 注意：")
            {
                break;
            }
            text_lines.push(candidate.as_str());
            index += 1;
        }
        let text = text_lines.join("\n").trim().to_string();
        if !text.is_empty() {
            push_auto_block(
                &mut blocks,
                BlockRole::Text,
                BlockContent::Text { text },
                original,
                &fallback_engine,
            );
        }
    }

    RecognitionDocument::single_page(blocks)
}

fn push_auto_block(
    blocks: &mut Vec<DocumentBlock>,
    role: BlockRole,
    content: BlockContent,
    original: &RecognitionDocument,
    fallback_engine: &str,
) {
    let engine_id = original
        .pages
        .iter()
        .flat_map(|page| page.blocks.iter())
        .find(|block| block.role == role)
        .map(|block| block.engine_id.clone())
        .unwrap_or_else(|| fallback_engine.to_string());
    blocks.push(DocumentBlock {
        id: format!("edited-{}", blocks.len() + 1),
        role,
        bbox: None,
        content,
        engine_id,
        warnings: Vec::new(),
    });
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentPage {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub blocks: Vec<DocumentBlock>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockRole {
    Text,
    Formula,
    Table,
    Handwriting,
}

impl From<RecognitionMode> for BlockRole {
    fn from(mode: RecognitionMode) -> Self {
        match mode {
            RecognitionMode::Text => Self::Text,
            RecognitionMode::Formula => Self::Formula,
            RecognitionMode::Table => Self::Table,
            RecognitionMode::Handwriting => Self::Handwriting,
            RecognitionMode::Auto => Self::Text,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BoundingBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentBlock {
    pub id: String,
    pub role: BlockRole,
    pub bbox: Option<BoundingBox>,
    pub content: BlockContent,
    pub engine_id: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BlockContent {
    Text { text: String },
    Formula { latex: String, display: bool },
    Table(Table),
    Handwriting { text: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Table {
    pub rows: usize,
    pub cols: usize,
    pub cells: Vec<TableCell>,
}

impl Table {
    pub fn cell_at_start(&self, row: usize, col: usize) -> Option<&TableCell> {
        self.cells
            .iter()
            .find(|cell| cell.row == row && cell.col == col)
    }

    pub fn text_at(&self, row: usize, col: usize) -> Option<&str> {
        self.cells
            .iter()
            .find(|cell| {
                cell.row <= row
                    && row < cell.row + cell.rowspan
                    && cell.col <= col
                    && col < cell.col + cell.colspan
            })
            .map(|cell| cell.text.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableCell {
    pub row: usize,
    pub col: usize,
    pub rowspan: usize,
    pub colspan: usize,
    pub text: String,
    pub header: bool,
}

pub(crate) fn document_from_regions(
    regions: &[TextRegion],
    engine_id: &str,
) -> RecognitionDocument {
    let blocks = regions
        .iter()
        .enumerate()
        .map(|(index, region)| DocumentBlock {
            id: format!("text-{}", index + 1),
            role: BlockRole::Text,
            bbox: Some(BoundingBox {
                x: region.x,
                y: region.y,
                width: region.width,
                height: region.height,
            }),
            content: BlockContent::Text {
                text: region.text.clone(),
            },
            engine_id: engine_id.to_string(),
            warnings: Vec::new(),
        })
        .collect();
    RecognitionDocument::single_page(blocks)
}

pub(crate) fn single_block_document(
    role: BlockRole,
    content: BlockContent,
    engine_id: &str,
    warnings: Vec<String>,
) -> RecognitionDocument {
    RecognitionDocument::single_page(vec![DocumentBlock {
        id: "block-1".to_string(),
        role,
        bbox: None,
        content,
        engine_id: engine_id.to_string(),
        warnings,
    }])
}

#[cfg(test)]
mod tests {
    use super::{BlockContent, BlockRole, RecognitionDocument};
    use crate::{DocumentBlock, ExportFormat, RecognitionMode, export_document, parse_otsl};

    #[test]
    fn auto_edit_round_trip_keeps_formula_and_table_structure() {
        let original = RecognitionDocument::single_page(vec![
            DocumentBlock {
                id: "auto-1".into(),
                role: BlockRole::Text,
                bbox: None,
                content: BlockContent::Text {
                    text: "说明文字".into(),
                },
                engine_id: "ppocr".into(),
                warnings: Vec::new(),
            },
            DocumentBlock {
                id: "auto-2".into(),
                role: BlockRole::Formula,
                bbox: None,
                content: BlockContent::Formula {
                    latex: "\\frac{1}{2}".into(),
                    display: true,
                },
                engine_id: "vlm".into(),
                warnings: Vec::new(),
            },
            DocumentBlock {
                id: "auto-3".into(),
                role: BlockRole::Table,
                bbox: None,
                content: BlockContent::Table(
                    parse_otsl("<fcel>A<fcel>B<nl><fcel>1<fcel>2<nl>").unwrap(),
                ),
                engine_id: "vlm".into(),
                warnings: Vec::new(),
            },
        ]);
        let markdown = export_document(&original, ExportFormat::Markdown).unwrap();
        let edited_markdown = markdown.replace("| 1 | 2 |", "| 9 | 2 |");
        assert_ne!(edited_markdown, markdown);
        let edited = RecognitionDocument::from_edited_text(
            RecognitionMode::Auto,
            &original,
            &format!("{edited_markdown}\n\n新增结尾"),
        );
        let blocks = &edited.pages[0].blocks;
        assert_eq!(blocks.len(), 4);
        assert!(
            matches!(blocks[1].content, BlockContent::Formula { ref latex, display: true } if latex == "\\frac{1}{2}")
        );
        assert!(matches!(
            &blocks[2].content,
            BlockContent::Table(table) if table.text_at(1, 0) == Some("9")
        ));
        assert!(matches!(blocks[3].content, BlockContent::Text { ref text } if text == "新增结尾"));
    }
}
