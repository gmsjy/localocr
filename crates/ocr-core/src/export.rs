use crate::{
    BlockContent, DocumentBlock, RecognitionDocument, Table, table_to_csv, table_to_html,
    table_to_markdown, table_to_tsv,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Markdown,
    Html,
    Csv,
    Tsv,
    PlainText,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExportError {
    #[error("the current result does not contain a structured table")]
    NoTable,
}

pub fn export_document(
    document: &RecognitionDocument,
    format: ExportFormat,
) -> Result<String, ExportError> {
    let blocks = document
        .pages
        .iter()
        .flat_map(|page| page.blocks.iter())
        .collect::<Vec<_>>();
    match format {
        ExportFormat::PlainText => Ok(export_plain_text(&blocks)),
        ExportFormat::Markdown => Ok(export_markdown(&blocks)),
        ExportFormat::Html => Ok(export_html(&blocks)),
        ExportFormat::Csv | ExportFormat::Tsv => export_tables(&blocks, format),
    }
}

fn export_plain_text(blocks: &[&DocumentBlock]) -> String {
    blocks
        .iter()
        .map(|block| match &block.content {
            BlockContent::Text { text } | BlockContent::Handwriting { text } => text.clone(),
            BlockContent::Formula { latex, .. } => latex.clone(),
            BlockContent::Table(table) => table_to_tsv(table),
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn export_markdown(blocks: &[&DocumentBlock]) -> String {
    let mut sections = Vec::new();
    for block in blocks {
        let mut section = match &block.content {
            BlockContent::Text { text } | BlockContent::Handwriting { text } => text.clone(),
            BlockContent::Formula { latex, display } => {
                if *display {
                    format!("$$\n{latex}\n$$")
                } else {
                    format!("${latex}$")
                }
            }
            BlockContent::Table(table) => {
                let rendered = table_to_markdown(table);
                let mut section = rendered.text;
                for warning in rendered.warnings {
                    section.push_str("\n\n> 注意：");
                    section.push_str(&warning);
                }
                section
            }
        };
        for warning in &block.warnings {
            section.push_str("\n\n> 注意：");
            section.push_str(warning);
        }
        sections.push(section);
    }
    sections.join("\n\n")
}

fn export_html(blocks: &[&DocumentBlock]) -> String {
    let mut output = String::from(
        "<!doctype html>\n<html lang=\"zh-CN\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>LocalOCR 识别结果</title>\n\
         <style>body{font-family:system-ui,sans-serif;line-height:1.6;margin:2rem;}\
         table{border-collapse:collapse;margin:1rem 0;}th,td{border:1px solid #94a3b8;\
         padding:.4rem .6rem;vertical-align:top;}th{background:#f1f5f9;}\
         .formula{font-family:ui-monospace,monospace;white-space:pre-wrap;}\
         .warning{color:#92400e;background:#fffbeb;padding:.5rem .75rem;}\
         </style>\n</head>\n<body>\n",
    );
    for block in blocks {
        match &block.content {
            BlockContent::Text { text } | BlockContent::Handwriting { text } => {
                output.push_str("<p>");
                output.push_str(&escape_html(text).replace('\n', "<br>"));
                output.push_str("</p>\n");
            }
            BlockContent::Formula { latex, display } => {
                output.push_str(if *display {
                    "<div class=\"formula\">"
                } else {
                    "<span class=\"formula\">"
                });
                output.push_str(&escape_html(latex));
                output.push_str(if *display { "</div>\n" } else { "</span>\n" });
            }
            BlockContent::Table(table) => {
                output.push_str(&table_to_html(table));
                output.push('\n');
            }
        }
        for warning in &block.warnings {
            output.push_str("<p class=\"warning\">");
            output.push_str(&escape_html(warning));
            output.push_str("</p>\n");
        }
    }
    output.push_str("</body>\n</html>\n");
    output
}

fn export_tables(blocks: &[&DocumentBlock], format: ExportFormat) -> Result<String, ExportError> {
    let tables = blocks
        .iter()
        .filter_map(|block| match &block.content {
            BlockContent::Table(table) => Some(table),
            _ => None,
        })
        .collect::<Vec<&Table>>();
    if tables.is_empty() {
        return Err(ExportError::NoTable);
    }
    Ok(tables
        .into_iter()
        .map(|table| match format {
            ExportFormat::Csv => table_to_csv(table, ','),
            ExportFormat::Tsv => table_to_tsv(table),
            _ => unreachable!("only delimited formats are passed here"),
        })
        .collect::<Vec<_>>()
        .join("\r\n"))
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::{ExportError, ExportFormat, export_document};
    use crate::{BlockContent, BlockRole, DocumentBlock, RecognitionDocument, parse_otsl};

    fn table_document() -> RecognitionDocument {
        RecognitionDocument::single_page(vec![DocumentBlock {
            id: "table-1".into(),
            role: BlockRole::Table,
            bbox: None,
            content: BlockContent::Table(
                parse_otsl("<fcel>A&B<fcel>C<nl><fcel><x><fcel>D<nl>").unwrap(),
            ),
            engine_id: "test".into(),
            warnings: Vec::new(),
        }])
    }

    #[test]
    fn exports_structured_tables_in_all_formats() {
        let document = table_document();
        assert!(
            export_document(&document, ExportFormat::Markdown)
                .unwrap()
                .contains("A&B")
        );
        let html = export_document(&document, ExportFormat::Html).unwrap();
        assert!(html.contains("A&amp;B"));
        assert!(html.contains("&lt;x&gt;"));
        assert_eq!(
            export_document(&document, ExportFormat::Csv).unwrap(),
            "A&B,C\r\n<x>,D\r\n"
        );
        assert!(
            export_document(&document, ExportFormat::Tsv)
                .unwrap()
                .contains("A&B\tC")
        );
    }

    #[test]
    fn csv_requires_a_table_block() {
        let document = RecognitionDocument::single_page(vec![DocumentBlock {
            id: "text-1".into(),
            role: BlockRole::Text,
            bbox: None,
            content: BlockContent::Text {
                text: "plain".into(),
            },
            engine_id: "test".into(),
            warnings: Vec::new(),
        }]);
        assert_eq!(
            export_document(&document, ExportFormat::Csv),
            Err(ExportError::NoTable)
        );
    }

    #[test]
    fn markdown_export_includes_table_conversion_warnings() {
        let document = RecognitionDocument::single_page(vec![DocumentBlock {
            id: "table-1".into(),
            role: BlockRole::Table,
            bbox: None,
            content: BlockContent::Table(parse_otsl("<fcel>A<lcel><nl>").unwrap()),
            engine_id: "test".into(),
            warnings: Vec::new(),
        }]);
        let markdown = export_document(&document, ExportFormat::Markdown).unwrap();
        assert!(markdown.contains("合并单元格"));
    }
}
