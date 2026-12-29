use localocr_core::{
    BlockContent, RecognitionDocument, Table, parse_markdown_table, table_to_clipboard_html,
    table_to_tsv,
};
use tylax::{L2TOptions, latex_to_typst_with_options};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TablePayload {
    pub html_fragment: String,
    pub tsv: String,
}

pub fn table_payload_from_document(document: &RecognitionDocument) -> Option<TablePayload> {
    let tables = document
        .pages
        .iter()
        .flat_map(|page| page.blocks.iter())
        .filter_map(|block| match &block.content {
            BlockContent::Table(table) if table.rows > 0 && table.cols > 0 => Some(table),
            _ => None,
        })
        .collect::<Vec<&Table>>();
    payload_from_tables(&tables)
}

pub fn table_payload_from_text(text: &str) -> Option<TablePayload> {
    if let Ok(table) = parse_markdown_table(text) {
        return payload_from_tables(&[&table]);
    }
    // Mixed text (e.g. smart OCR output) may contain one or more Markdown table blocks.
    let lines = text.replace("\r\n", "\n");
    let all_lines = lines.lines().collect::<Vec<_>>();
    let mut owned_tables = Vec::new();
    let mut index = 0usize;
    while index + 1 < all_lines.len() {
        if looks_like_markdown_separator(all_lines[index + 1]) {
            let start = index;
            index += 2;
            while index < all_lines.len() && all_lines[index].contains('|') {
                index += 1;
            }
            let chunk = all_lines[start..index].join("\n");
            if let Ok(table) = parse_markdown_table(&chunk) {
                owned_tables.push(table);
            }
        } else {
            index += 1;
        }
    }
    let refs = owned_tables.iter().collect::<Vec<_>>();
    payload_from_tables(&refs)
}

fn looks_like_markdown_separator(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('|') || !trimmed.contains('-') {
        return false;
    }
    trimmed.trim_matches('|').split('|').all(|part| {
        let cell = part.trim();
        !cell.is_empty() && cell.chars().all(|c| matches!(c, '-' | ':' | ' '))
    })
}

fn payload_from_tables(tables: &[&Table]) -> Option<TablePayload> {
    if tables.is_empty() {
        return None;
    }
    let html_body = tables
        .iter()
        .map(|table| table_to_clipboard_html(table))
        .collect::<Vec<_>>()
        .join("<br>");
    let tsv = tables
        .iter()
        .map(|table| table_to_tsv(table).trim_end_matches("\r\n").to_string())
        .collect::<Vec<_>>()
        .join("\r\n\r\n");
    Some(TablePayload {
        html_fragment: html_body,
        tsv,
    })
}

pub fn text_contains_latex(text: &str) -> bool {
    let t = text.trim();
    t.contains(r"\frac")
        || t.contains(r"\sqrt")
        || t.contains(r"\sum")
        || t.contains(r"\int")
        || t.contains("$$")
        || t.contains(r"\[")
        || (t.starts_with('$') && t.ends_with('$') && t.len() > 2)
}

pub fn table_payload_for_copy(
    text: &str,
    stored_html_fragment: Option<&str>,
) -> Option<TablePayload> {
    let parsed = table_payload_from_text(text);
    if let Some(fragment) = stored_html_fragment.filter(|part| !part.trim().is_empty()) {
        let tsv = parsed
            .as_ref()
            .map(|payload| payload.tsv.clone())
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| text.to_string());
        return Some(TablePayload {
            html_fragment: fragment.to_string(),
            tsv,
        });
    }
    parsed
}

/// Extracts clean LaTeX body (without `$$` / `\[` / `$` wrappers or code fences)
/// so it can be pasted directly into Word's equation editor (Alt+=) or LaTeX editors.
pub fn to_clean_latex(text: &str) -> String {
    let unfenced = strip_code_fence(text);
    let source = unfenced.replace("\r\n", "\n");
    let blocks = extract_math_blocks(&source);
    if !blocks.is_empty() {
        return blocks.join("\n\n");
    }
    strip_math_delimiters(source.trim()).to_string()
}

/// Converts LaTeX into Typst math source wrapped in `$ ... $` for direct paste into Typst documents.
pub fn to_typst_math(text: &str) -> String {
    let unfenced = strip_code_fence(text);
    let source = unfenced.trim();
    if looks_like_typst_math_source(source) {
        let body = source
            .strip_prefix('$')
            .and_then(|s| s.strip_suffix('$'))
            .map(str::trim)
            .unwrap_or(source);
        return format!("$ {body} $");
    }
    let blocks = extract_math_blocks(&unfenced);
    let parts = if blocks.is_empty() {
        vec![strip_math_delimiters(source).to_string()]
    } else {
        blocks
    };
    let converted = parts
        .iter()
        .map(|part| {
            let mut options = L2TOptions::default();
            options.frac_to_slash = false;
            let body = latex_to_typst_with_options(part.trim(), &options);
            let body = body.trim();
            if body.is_empty() {
                format!("$ {part} $")
            } else {
                format!("$ {body} $")
            }
        })
        .collect::<Vec<_>>();
    converted.join("\n\n")
}

fn looks_like_typst_math_source(text: &str) -> bool {
    !text.contains('\\')
        && (text.contains("frac(")
            || text.contains("sqrt(")
            || text.contains("sum_")
            || text.contains("integral")
            || (text.starts_with('$') && text.ends_with('$')))
}

fn strip_code_fence(text: &str) -> &str {
    let trimmed = text.trim();
    if !trimmed.starts_with("```") {
        return trimmed;
    }
    let Some(first_newline) = trimmed.find('\n') else {
        return trimmed;
    };
    let body = &trimmed[first_newline + 1..];
    body.trim_end()
        .strip_suffix("```")
        .map(str::trim)
        .unwrap_or(body.trim())
}

fn extract_math_blocks(source: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    for (open, close) in [("$$", "$$"), (r"\[", r"\]")] {
        let mut rest = source;
        while let Some(start) = rest.find(open) {
            let after_open = &rest[start + open.len()..];
            let Some(end) = after_open.find(close) else {
                break;
            };
            let body = after_open[..end].trim();
            if !body.is_empty() {
                blocks.push(body.to_string());
            }
            rest = &after_open[end + close.len()..];
        }
    }
    blocks
}

fn strip_math_delimiters(input: &str) -> &str {
    let mut text = input.trim();
    for (opening, closing) in [("$$", "$$"), (r"\[", r"\]"), (r"\(", r"\)"), ("$", "$")] {
        if let Some(inner) = text
            .strip_prefix(opening)
            .and_then(|value| value.strip_suffix(closing))
        {
            text = inner.trim();
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use localocr_core::{parse_otsl, table_to_markdown};

    #[test]
    fn table_payload_keeps_merged_cells_in_html_and_tsv_fallback() {
        let table = parse_otsl("<fcel>项目<lcel><fcel>数值<nl><fcel>A<fcel>B<fcel>42<nl>").unwrap();
        let doc = RecognitionDocument::single_page(vec![localocr_core::DocumentBlock {
            id: "t1".into(),
            role: localocr_core::BlockRole::Table,
            bbox: None,
            content: BlockContent::Table(table),
            engine_id: "test".into(),
            warnings: vec![],
        }]);
        let payload = table_payload_from_document(&doc).unwrap();
        assert!(payload.html_fragment.contains("colspan=\"2\""));
        assert!(payload.html_fragment.contains("border-collapse:collapse"));
        assert!(payload.html_fragment.contains("项目"));
        assert!(payload.tsv.contains("42"));
        assert!(payload.tsv.contains('\t'));
    }

    #[test]
    fn markdown_table_roundtrip_and_mixed_text_table_extraction() {
        let table = parse_otsl("<fcel>A<fcel>B<nl><fcel>1<fcel>2<nl>").unwrap();
        let md = table_to_markdown(&table).text;
        let payload = table_payload_from_text(&md).unwrap();
        assert!(payload.html_fragment.contains("<table"));
        assert!(payload.tsv.contains("A\tB"));

        let mixed = format!("说明文字\n\n{md}\n\n后续段落");
        let payload2 = table_payload_from_text(&mixed).unwrap();
        assert!(payload2.tsv.contains("A\tB"));
    }

    #[test]
    fn stored_html_preserves_merged_cells_when_markdown_loses_them() {
        let table = parse_otsl("<fcel>项目<lcel><fcel>数值<nl><fcel>A<fcel>B<fcel>42<nl>").unwrap();
        let doc = RecognitionDocument::single_page(vec![localocr_core::DocumentBlock {
            id: "t1".into(),
            role: localocr_core::BlockRole::Table,
            bbox: None,
            content: BlockContent::Table(table),
            engine_id: "test".into(),
            warnings: vec![],
        }]);
        let stored = table_payload_from_document(&doc).unwrap();
        let markdown = table_to_markdown(
            &parse_otsl("<fcel>项目<lcel><fcel>数值<nl><fcel>A<fcel>B<fcel>42<nl>").unwrap(),
        )
        .text;
        let payload = table_payload_for_copy(&markdown, Some(&stored.html_fragment)).unwrap();
        assert!(payload.html_fragment.contains("colspan=\"2\""));
        assert!(payload.tsv.contains("A\tB\t42"));
    }

    #[test]
    fn formula_clean_latex_strips_wrappers_and_converts_typst() {
        assert_eq!(
            to_clean_latex("$$\n\\frac{1}{2} + \\sqrt{x}\n$$"),
            r"\frac{1}{2} + \sqrt{x}"
        );
        assert_eq!(to_clean_latex(r"\[ E = mc^2 \]"), "E = mc^2");
        assert_eq!(
            to_clean_latex("```latex\n$$\\alpha+\\beta$$"),
            r"\alpha+\beta"
        );

        let typst = to_typst_math(r"$$\frac{1}{2} + \sqrt{x}$$");
        assert!(typst.starts_with("$ "));
        assert!(typst.ends_with(" $"));
        assert!(typst.contains("frac("));
        assert!(typst.contains("sqrt("));
        assert!(!typst.contains(r"\frac"));
    }

    #[test]
    fn converted_typst_math_compiles_in_real_typst_engine() {
        for latex in [
            r"\frac{1}{2} + \sqrt{x} = \sum_{i=1}^{n} a_i",
            r"E = mc^2",
            r"\int_{0}^{1} x^2 dx = \frac{1}{3}",
            r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}",
        ] {
            let typst = to_typst_math(&format!("$$\n{latex}\n$$"));
            let preview = crate::document_preview::render_preview(
                localocr_core::RecognitionMode::Formula,
                &typst,
                crate::document_preview::PreviewSyntax::Typst,
            )
            .unwrap_or_else(|| panic!("no preview for {typst}"));
            assert!(
                !preview.note.contains("失败"),
                "Typst compile failed for input {latex} -> {typst}: {}",
                preview.note
            );
        }
    }
}
