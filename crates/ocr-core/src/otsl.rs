use crate::{Table, TableCell};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OtslError {
    #[error("no table cells were found in the model output")]
    NoCells,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownTable {
    pub text: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct RawCell {
    text: String,
    rowspan: usize,
    colspan: usize,
}

impl RawCell {
    fn new(text: &str) -> Self {
        Self {
            text: text.trim().to_string(),
            rowspan: 1,
            colspan: 1,
        }
    }
}

pub fn parse_otsl(input: &str) -> Result<Table, OtslError> {
    let rows = parse_raw_rows(input);
    if rows.is_empty() {
        return Err(OtslError::NoCells);
    }

    let row_count = rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            index
                + 1
                + row
                    .iter()
                    .map(|cell| cell.rowspan.max(1) - 1)
                    .max()
                    .unwrap_or(0)
        })
        .max()
        .unwrap_or(0);
    let column_capacity = rows
        .iter()
        .flat_map(|row| row.iter())
        .map(|cell| cell.colspan.max(1))
        .sum::<usize>();
    if row_count == 0 || column_capacity == 0 {
        return Err(OtslError::NoCells);
    }

    let mut occupied = vec![vec![false; column_capacity]; row_count];
    let mut column_count = 0usize;
    let mut cells = Vec::new();
    for (row_index, raw_row) in rows.iter().enumerate() {
        let mut column = 0usize;
        for raw_cell in raw_row {
            while column < column_capacity && occupied[row_index][column] {
                column += 1;
            }
            if column >= column_capacity {
                break;
            }
            let rowspan = raw_cell
                .rowspan
                .max(1)
                .min(row_count.saturating_sub(row_index));
            let mut colspan = raw_cell.colspan.max(1);
            while column + colspan > column_capacity {
                colspan -= 1;
            }
            if colspan == 0 {
                continue;
            }
            for row_offset in 0..rowspan {
                for column_offset in 0..colspan {
                    occupied[row_index + row_offset][column + column_offset] = true;
                }
            }
            cells.push(TableCell {
                row: row_index,
                col: column,
                rowspan,
                colspan,
                text: raw_cell.text.clone(),
                header: row_index == 0 && row_count > 1,
            });
            column += colspan;
            column_count = column_count.max(column);
        }
    }
    if cells.is_empty() {
        return Err(OtslError::NoCells);
    }
    Ok(Table {
        rows: row_count,
        cols: column_count,
        cells,
    })
}

pub fn parse_markdown_table(input: &str) -> Result<Table, OtslError> {
    let mut rows = Vec::<Vec<String>>::new();
    let mut separator_seen = false;

    for line in input.lines() {
        let Some(fields) = split_markdown_row(line) else {
            if rows.is_empty() {
                continue;
            }
            break;
        };
        if rows.len() == 1 && !separator_seen && is_markdown_separator(&fields) {
            separator_seen = true;
            continue;
        }
        rows.push(fields);
    }

    if rows.is_empty() {
        return Err(OtslError::NoCells);
    }
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return Err(OtslError::NoCells);
    }

    let mut cells = Vec::with_capacity(rows.len() * cols);
    for (row_index, row) in rows.iter().enumerate() {
        for col_index in 0..cols {
            cells.push(TableCell {
                row: row_index,
                col: col_index,
                rowspan: 1,
                colspan: 1,
                text: row
                    .get(col_index)
                    .map(|text| text.replace("<br>", "\n"))
                    .unwrap_or_default(),
                header: row_index == 0 && rows.len() > 1,
            });
        }
    }
    Ok(Table {
        rows: rows.len(),
        cols,
        cells,
    })
}

fn split_markdown_row(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    let content = trimmed.strip_prefix('|')?.strip_suffix('|')?;
    let mut fields = vec![String::new()];
    let mut chars = content.chars();
    while let Some(character) = chars.next() {
        match character {
            '\\' => {
                if let Some(escaped @ ('|' | '\\')) = chars.next() {
                    fields.last_mut().expect("one field exists").push(escaped);
                } else {
                    fields.last_mut().expect("one field exists").push('\\');
                }
            }
            '|' => fields.push(String::new()),
            other => fields.last_mut().expect("one field exists").push(other),
        }
    }
    Some(
        fields
            .into_iter()
            .map(|field| field.trim().to_string())
            .collect(),
    )
}

fn is_markdown_separator(fields: &[String]) -> bool {
    !fields.is_empty()
        && fields.iter().all(|field| {
            let marker = field.trim_matches(':');
            !marker.is_empty() && marker.chars().all(|character| character == '-')
        })
}

fn parse_raw_rows(input: &str) -> Vec<Vec<RawCell>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut current: Option<RawCell> = None;
    let mut cursor = 0usize;

    while cursor < input.len() {
        let Some(relative_start) = input[cursor..].find('<') else {
            append_text(&mut current, &input[cursor..]);
            break;
        };
        let start = cursor + relative_start;
        append_text(&mut current, &input[cursor..start]);
        let Some(relative_end) = input[start + 1..].find('>') else {
            append_text(&mut current, &input[start..]);
            break;
        };
        let end = start + 1 + relative_end;
        let token = input[start + 1..end].trim().to_ascii_lowercase();

        match token.as_str() {
            "fcel" => {
                cursor = end + 1;
                flush_cell(&mut row, &mut current);
                current = Some(RawCell::new(""));
            }
            "ecel" => {
                cursor = end + 1;
                flush_cell(&mut row, &mut current);
                row.push(RawCell::new(""));
            }
            "lcel" => {
                cursor = end + 1;
                extend_colspan(&mut row, &mut current);
            }
            "ulcel" | "ucel" => {
                cursor = end + 1;
                extend_rowspan(&mut row, &mut current);
            }
            "xcel" => {
                cursor = end + 1;
                extend_colspan(&mut row, &mut current);
                extend_rowspan(&mut row, &mut current);
            }
            "nl" | "/tr" => {
                cursor = end + 1;
                flush_cell(&mut row, &mut current);
                flush_row(&mut rows, &mut row);
            }
            "table" | "/table" | "tr" => {
                cursor = end + 1;
            }
            _ => {
                append_text(&mut current, "<");
                cursor = start + 1;
            }
        }
    }
    flush_cell(&mut row, &mut current);
    flush_row(&mut rows, &mut row);
    rows
}

fn append_text(current: &mut Option<RawCell>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(cell) = current {
        cell.text.push_str(text);
    }
}

fn flush_cell(row: &mut Vec<RawCell>, current: &mut Option<RawCell>) {
    if let Some(cell) = current.take() {
        row.push(cell);
    }
}

fn flush_row(rows: &mut Vec<Vec<RawCell>>, row: &mut Vec<RawCell>) {
    if !row.is_empty() {
        rows.push(std::mem::take(row));
    }
}

fn extend_colspan(row: &mut [RawCell], current: &mut Option<RawCell>) {
    if let Some(cell) = current {
        cell.colspan = cell.colspan.saturating_add(1);
    } else if let Some(cell) = row.last_mut() {
        cell.colspan = cell.colspan.saturating_add(1);
    }
}

fn extend_rowspan(row: &mut [RawCell], current: &mut Option<RawCell>) {
    if let Some(cell) = current {
        cell.rowspan = cell.rowspan.saturating_add(1);
    } else if let Some(cell) = row.last_mut() {
        cell.rowspan = cell.rowspan.saturating_add(1);
    }
}

pub fn table_to_html(table: &Table) -> String {
    let mut output = String::from("<table>\n");
    for row in 0..table.rows {
        output.push_str("  <tr>\n");
        let mut cells = table
            .cells
            .iter()
            .filter(|cell| cell.row == row)
            .collect::<Vec<_>>();
        cells.sort_by_key(|cell| cell.col);
        for cell in cells {
            let tag = if cell.header { "th" } else { "td" };
            output.push_str("    <");
            output.push_str(tag);
            if cell.rowspan > 1 {
                output.push_str(&format!(" rowspan=\"{}\"", cell.rowspan));
            }
            if cell.colspan > 1 {
                output.push_str(&format!(" colspan=\"{}\"", cell.colspan));
            }
            output.push('>');
            output.push_str(&escape_html(&cell.text).replace('\n', "<br>"));
            output.push_str("</");
            output.push_str(tag);
            output.push_str(">\n");
        }
        output.push_str("  </tr>\n");
    }
    output.push_str("</table>");
    output
}

pub fn table_to_markdown(table: &Table) -> MarkdownTable {
    let has_merged_cells = table
        .cells
        .iter()
        .any(|cell| cell.rowspan > 1 || cell.colspan > 1);
    let mut warnings = Vec::new();
    if has_merged_cells {
        warnings.push(
            "Markdown 无法表达合并单元格；导出时已用空单元格占位，建议改用 HTML 或 CSV。"
                .to_string(),
        );
    }
    if table.rows == 0 || table.cols == 0 {
        return MarkdownTable {
            text: String::new(),
            warnings,
        };
    }

    let mut lines = Vec::with_capacity(table.rows + 1);
    for row in 0..table.rows {
        let mut fields = Vec::with_capacity(table.cols);
        for col in 0..table.cols {
            let text = if table
                .cell_at_start(row, col)
                .is_some_and(|cell| cell.rowspan > 1 || cell.colspan > 1)
            {
                table.cell_at_start(row, col).map_or("", |cell| &cell.text)
            } else if table.cell_at_start(row, col).is_some() {
                table.cell_at_start(row, col).map_or("", |cell| &cell.text)
            } else {
                ""
            };
            fields.push(escape_markdown_cell(text));
        }
        lines.push(format!("| {} |", fields.join(" | ")));
        if row == 0 {
            lines.push(format!("| {} |", vec!["---"; table.cols].join(" | ")));
        }
    }
    MarkdownTable {
        text: lines.join("\n"),
        warnings,
    }
}

pub fn table_to_csv(table: &Table, delimiter: char) -> String {
    let mut output = String::new();
    for row in 0..table.rows {
        let fields = (0..table.cols)
            .map(|col| {
                let text = table
                    .cell_at_start(row, col)
                    .map(|cell| cell.text.as_str())
                    .unwrap_or("");
                escape_delimited(text, delimiter)
            })
            .collect::<Vec<_>>();
        output.push_str(&fields.join(&delimiter.to_string()));
        output.push_str("\r\n");
    }
    output
}

pub fn table_to_tsv(table: &Table) -> String {
    table_to_csv(table, '\t')
}

/// HTML fragment tailored for Windows CF_HTML clipboard payloads (Excel / Word).
/// Uses inline borders and header background so styling survives without external CSS.
pub fn table_to_clipboard_html(table: &Table) -> String {
    let mut output = String::from(
        "<table border=\"1\" cellspacing=\"0\" cellpadding=\"4\" style=\"border-collapse:collapse;border:1px solid #808080;font-family:Calibri,'Microsoft YaHei',sans-serif;font-size:11pt;\">",
    );
    for row in 0..table.rows {
        output.push_str("<tr>");
        let mut cells = table
            .cells
            .iter()
            .filter(|cell| cell.row == row)
            .collect::<Vec<_>>();
        cells.sort_by_key(|cell| cell.col);
        for cell in cells {
            let tag = if cell.header { "th" } else { "td" };
            output.push('<');
            output.push_str(tag);
            if cell.rowspan > 1 {
                output.push_str(&format!(" rowspan=\"{}\"", cell.rowspan));
            }
            if cell.colspan > 1 {
                output.push_str(&format!(" colspan=\"{}\"", cell.colspan));
            }
            let bg = if cell.header {
                "background-color:#F2F4F7;font-weight:bold;"
            } else {
                ""
            };
            output.push_str(&format!(
                " style=\"border:1px solid #808080;padding:4px 8px;mso-border-alt:solid #808080 .5pt;{bg}\""
            ));
            output.push('>');
            output.push_str(&escape_html(&cell.text).replace('\n', "<br>"));
            output.push_str("</");
            output.push_str(tag);
            output.push('>');
        }
        output.push_str("</tr>");
    }
    output.push_str("</table>");
    output
}

fn escape_html(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&#39;"),
            other => output.push(other),
        }
    }
    output
}

fn escape_markdown_cell(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace('\r', "")
        .replace('\n', "<br>")
}

fn escape_delimited(text: &str, delimiter: char) -> String {
    if text.contains(delimiter) || text.contains('"') || text.contains(['\r', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MarkdownTable, parse_markdown_table, parse_otsl, table_to_csv, table_to_html,
        table_to_markdown, table_to_tsv,
    };

    #[test]
    fn parses_spans_empty_cells_and_rows() {
        let source = "<table>\
            <fcel>项目<ulcel><fcel>数值<nl>\
            <fcel>合计<lcel><nl>\
            <fcel>A<ecel><fcel>10<fcel>20<nl>\
            </table>";
        let table = parse_otsl(source).unwrap();
        assert_eq!((table.rows, table.cols), (3, 4));
        assert_eq!(table.cell_at_start(0, 0).unwrap().text, "项目");
        assert_eq!(table.cell_at_start(0, 0).unwrap().rowspan, 2);
        assert_eq!(table.cell_at_start(1, 1).unwrap().text, "合计");
        assert_eq!(table.cell_at_start(1, 1).unwrap().colspan, 2);
        assert_eq!(table.cell_at_start(0, 1).unwrap().text, "数值");
        assert_eq!(table.cell_at_start(2, 1).unwrap().text, "");
        assert_eq!(table.cell_at_start(2, 2).unwrap().text, "10");
    }

    #[test]
    fn keeps_unknown_angle_brackets_as_cell_text() {
        let table = parse_otsl("<fcel>x < y<fcel>z<nl>").unwrap();
        assert_eq!(table.cell_at_start(0, 0).unwrap().text, "x < y");
        assert_eq!(table.cell_at_start(0, 1).unwrap().text, "z");
    }

    #[test]
    fn rejects_output_without_cells() {
        assert!(parse_otsl("<table></table>").is_err());
        assert!(parse_otsl("plain text").is_err());
    }

    #[test]
    fn html_export_escapes_content_and_preserves_spans() {
        let table =
            parse_otsl("<table><fcel><script><ucel><fcel>A&B<nl><fcel>C\"D<nl></table>").unwrap();
        let html = table_to_html(&table);
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains("A&amp;B"));
        assert!(html.contains("rowspan=\"2\""));
        assert!(html.contains("C&quot;D"));
        assert!(!html.contains("<script>"));
    }

    #[test]
    fn markdown_and_delimited_exports_warn_and_quote() {
        let table = parse_otsl("<fcel>A|B<fcel>C,D<nl><fcel>\"x\"<fcel>1\n2<nl>").unwrap();
        let markdown: MarkdownTable = table_to_markdown(&table);
        assert!(markdown.text.contains("A\\|B"));
        assert!(markdown.text.contains("C,D"));
        assert!(markdown.warnings.is_empty());
        assert!(table_to_csv(&table, ',').contains("A|B,\"C,D\"\r\n"));
        assert!(table_to_csv(&table, ',').contains("\"\"\"x\"\"\""));
        assert!(table_to_tsv(&table).contains("A|B\tC,D"));

        let merged = parse_otsl("<fcel>A<lcel><nl>").unwrap();
        assert_eq!(table_to_markdown(&merged).warnings.len(), 1);
    }

    #[test]
    fn parses_editable_markdown_tables_with_escaped_cells() {
        let markdown =
            "| 项目 | 数值 |\n| --- | --- |\n| A\\|B | 第一行<br>第二行 |\n| C\\\\D | 2 |";
        let table = parse_markdown_table(markdown).unwrap();
        assert_eq!((table.rows, table.cols), (3, 2));
        assert!(table.cell_at_start(0, 0).unwrap().header);
        assert_eq!(table.cell_at_start(1, 0).unwrap().text, "A|B");
        assert_eq!(table.cell_at_start(1, 1).unwrap().text, "第一行\n第二行");
        assert_eq!(table.cell_at_start(2, 0).unwrap().text, "C\\D");
        assert!(parse_markdown_table("普通文本").is_err());
    }
}
