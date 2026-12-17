use std::path::PathBuf;
use std::sync::{LazyLock, OnceLock};

use localocr_core::RecognitionMode;
use slint::Image;
use tylax::{L2TOptions, latex_to_typst_with_options};
use typst::diag::{FileError, FileResult};
use typst::foundations::{Bytes, Datetime, Duration};
use typst::layout::Abs;
use typst::syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::utils::LazyHash;
use typst::{Library, LibraryExt, World, compile};
use typst_layout::PagedDocument;
use typst_svg::{SvgOptions, svg_merged};

pub struct DocumentPreview {
    pub image: Image,
    pub aspect_ratio: f32,
    pub note: String,
    pub can_convert_typst: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewSyntax {
    Latex,
    Typst,
}

impl PreviewSyntax {
    pub fn from_index(index: i32) -> Self {
        if index == 1 { Self::Typst } else { Self::Latex }
    }
}

const TYPST_PREAMBLE: &str = "#set page(paper: \"a4\", margin: (x: 15mm, y: 14mm), fill: white)\n\
#set text(font: (\"Libertinus Serif\", \"Microsoft YaHei\", \"SimSun\", \"SimHei\"), size: 10.5pt, lang: \"zh\")\n\
#set par(justify: false, leading: 0.65em)\n\
#set math.equation(numbering: none)\n";

const ERROR_PAGE_WIDTH: f64 = 760.0;
const ERROR_PAGE_HEIGHT: f64 = 1075.0;

static MAIN_FILE: LazyLock<FileId> = LazyLock::new(|| {
    let path = VirtualPath::new("main.typ").expect("valid virtual path");
    RootedPath::new(VirtualRoot::Project, path).intern()
});

static TYPST_LIBRARY: OnceLock<LazyHash<Library>> = OnceLock::new();
static FONT_ASSETS: OnceLock<FontAssets> = OnceLock::new();

struct FontAssets {
    fonts: Vec<Font>,
    book: LazyHash<FontBook>,
}

struct TypstWorld {
    main: FileId,
    source: Source,
    bytes: Bytes,
}

impl TypstWorld {
    fn new(text: String) -> Self {
        let main = *MAIN_FILE;
        let bytes = Bytes::from_string(text.clone());
        Self {
            main,
            source: Source::new(main, text),
            bytes,
        }
    }
}

impl World for TypstWorld {
    fn library(&self) -> &LazyHash<Library> {
        TYPST_LIBRARY.get_or_init(|| LazyHash::new(Library::default()))
    }

    fn book(&self) -> &LazyHash<FontBook> {
        &font_assets().book
    }

    fn main(&self) -> FileId {
        self.main
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.main {
            Ok(self.source.clone())
        } else {
            Err(FileError::NotFound(PathBuf::from("main.typ")))
        }
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        if id == self.main {
            Ok(self.bytes.clone())
        } else {
            Err(FileError::NotFound(PathBuf::from("main.typ")))
        }
    }

    fn font(&self, index: usize) -> Option<Font> {
        font_assets().fonts.get(index).cloned()
    }

    fn today(&self, _offset: Option<Duration>) -> Option<Datetime> {
        None
    }
}

fn font_assets() -> &'static FontAssets {
    FONT_ASSETS.get_or_init(|| {
        let mut fonts = Vec::new();
        let mut book = FontBook::new();
        let mut add_fonts = |data: Bytes| {
            for font in Font::iter(data) {
                book.push(font.info().clone());
                fonts.push(font);
            }
        };

        for data in typst_assets::fonts() {
            add_fonts(Bytes::new(data));
        }

        if cfg!(windows) {
            let mut loaded_yahei = false;
            for path in [r"C:\Windows\Fonts\msyh.ttc", r"C:\Windows\Fonts\msyhbd.ttc"] {
                if let Ok(data) = std::fs::read(path) {
                    add_fonts(Bytes::new(data));
                    loaded_yahei = true;
                }
            }
            if !loaded_yahei {
                for path in [
                    r"C:\Windows\Fonts\simsun.ttc",
                    r"C:\Windows\Fonts\simhei.ttf",
                ] {
                    if let Ok(data) = std::fs::read(path) {
                        add_fonts(Bytes::new(data));
                        break;
                    }
                }
            }
        }

        FontAssets {
            fonts,
            book: LazyHash::new(book),
        }
    })
}

pub fn render_preview(
    mode: RecognitionMode,
    text: &str,
    syntax: PreviewSyntax,
) -> Option<DocumentPreview> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }

    let convert_source = match syntax {
        PreviewSyntax::Latex => true,
        PreviewSyntax::Typst => source_needs_typst_conversion(mode, text),
    };
    let source = if convert_source {
        convert_result_to_typst(mode, text)
    } else {
        text.to_string()
    };
    let can_convert_typst = syntax == PreviewSyntax::Typst && convert_source;

    match compile_typst(&source) {
        Ok((image, aspect_ratio, page_count)) => Some(DocumentPreview {
            image,
            aspect_ratio,
            note: preview_note(syntax, page_count, convert_source),
            can_convert_typst,
        }),
        Err(error) => Some(error_preview(syntax, &error, can_convert_typst)),
    }
}

pub fn convert_result_to_typst(mode: RecognitionMode, text: &str) -> String {
    let source = strip_code_fence(text)
        .unwrap_or(text)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let trimmed = source.trim();

    if mode == RecognitionMode::Formula
        && !trimmed.contains("$$")
        && !trimmed.contains(r"\[")
        && !trimmed.contains('$')
    {
        let latex = strip_math_delimiters(trimmed);
        if !latex.is_empty() {
            return format!(
                "// 由 LocalOCR 从 LaTeX 转换生成\n{TYPST_PREAMBLE}\n{}\n",
                typst_display_math(&latex_to_typst_math(&latex))
            );
        }
    }

    let lines = source.lines().collect::<Vec<_>>();
    let mut body = String::new();
    let mut index = 0usize;
    while index < lines.len() {
        let line = lines[index];
        let trimmed_line = line.trim();

        if trimmed_line == "$$" || trimmed_line == r"\[" {
            let closing = if trimmed_line == "$$" { "$$" } else { r"\]" };
            let mut block = Vec::new();
            index += 1;
            while index < lines.len() && lines[index].trim() != closing {
                block.push(lines[index]);
                index += 1;
            }
            if index < lines.len() {
                index += 1;
            }
            let latex = strip_math_delimiters(&block.join("\n"));
            push_typst_math_block(&mut body, &latex_to_typst_math(&latex));
            continue;
        }

        if let Some((consumed, table)) = convert_markdown_table(&lines[index..]) {
            if !body.is_empty() && !body.ends_with("\n\n") {
                body.push('\n');
            }
            body.push_str(&table);
            index += consumed;
            continue;
        }

        if trimmed_line.is_empty() {
            if !body.ends_with("\n\n") {
                body.push('\n');
            }
        } else if let Some((level, content)) = parse_markdown_heading(trimmed_line) {
            body.push_str(&"=".repeat(level));
            body.push(' ');
            body.push_str(&convert_inline_markup(content));
            body.push_str("\n\n");
        } else if trimmed_line == "---" || trimmed_line == "***" {
            body.push_str("#line(length: 100%)\n\n");
        } else if let Some(content) = trimmed_line
            .strip_prefix("- ")
            .or_else(|| trimmed_line.strip_prefix("* "))
            .or_else(|| trimmed_line.strip_prefix("+ "))
        {
            body.push_str("- ");
            body.push_str(&convert_inline_markup(content));
            body.push('\n');
        } else if let Some(content) = parse_ordered_list_item(trimmed_line) {
            body.push_str("+ ");
            body.push_str(&convert_inline_markup(content));
            body.push('\n');
        } else if let Some(content) = trimmed_line.strip_prefix("> ") {
            body.push_str("#quote(block: true)[");
            body.push_str(&convert_inline_markup(content));
            body.push_str("]\n");
        } else {
            body.push_str(&convert_inline_markup(trimmed_line));
            body.push('\n');
        }
        index += 1;
    }

    format!(
        "// 由 LocalOCR 从 LaTeX / Markdown 转换生成\n{TYPST_PREAMBLE}\n{}\n",
        body.trim()
    )
}

pub fn source_needs_typst_conversion(mode: RecognitionMode, text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with("// 由 LocalOCR") || looks_like_typst_source(trimmed) {
        return false;
    }
    const LATEX_MARKERS: [&str; 11] = [
        "$$", r"\[", r"\(", r"\frac", r"\sqrt", r"\begin{", r"\sum", r"\int", r"\alpha", r"\beta",
        r"\lim",
    ];
    if LATEX_MARKERS.iter().any(|marker| trimmed.contains(marker)) {
        return true;
    }
    if has_markdown_table(trimmed) {
        return true;
    }
    if has_markdown_heading(trimmed)
        || has_markdown_list(trimmed)
        || trimmed.contains("**")
        || trimmed.starts_with("```")
    {
        return true;
    }
    if mode == RecognitionMode::Formula {
        return !looks_like_typst_math(trimmed);
    }
    false
}

fn looks_like_typst_source(text: &str) -> bool {
    const TYPST_MARKERS: [&str; 15] = [
        "#set ",
        "#show ",
        "#let ",
        "#import ",
        "#include ",
        "#table(",
        "#grid(",
        "#figure(",
        "#heading(",
        "#text(",
        "#align(",
        "#box(",
        "#rect(",
        "#line(",
        "#page(",
    ];
    TYPST_MARKERS.iter().any(|marker| text.contains(marker))
        || text.lines().any(|line| {
            let line = line.trim_start();
            line.starts_with("= ") || line.starts_with("== ")
        })
}

fn looks_like_typst_math(text: &str) -> bool {
    let wrapped = text.starts_with('$') && text.ends_with('$') && text.len() > 2;
    if !wrapped {
        return false;
    }
    [
        "frac(",
        "sqrt(",
        "root(",
        "sum_",
        "integral_",
        "mat(",
        "cases(",
        "frac.",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

fn has_markdown_heading(text: &str) -> bool {
    text.lines().any(|line| {
        let trimmed = line.trim_start();
        let hashes = trimmed.chars().take_while(|ch| *ch == '#').count();
        (1..=6).contains(&hashes) && trimmed.chars().nth(hashes) == Some(' ')
    })
}

fn has_markdown_list(text: &str) -> bool {
    text.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("- ")
            || trimmed.starts_with("* ")
            || trimmed.starts_with("+ ")
            || trimmed.starts_with("> ")
            || parse_ordered_list_item(trimmed).is_some()
    })
}

fn compile_typst(source: &str) -> Result<(Image, f32, usize), String> {
    let trace = std::env::var_os("LOCALOCR_PREVIEW_TIMING").is_some();
    let started = std::time::Instant::now();
    let source = ensure_typst_preamble(source);
    let world = TypstWorld::new(source);
    let compiled = compile::<PagedDocument>(&world);
    let document = compiled.output.map_err(|errors| {
        errors
            .iter()
            .map(|diagnostic| diagnostic.message.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    let page_count = document.pages().len();
    if page_count == 0 {
        return Err("Typst 未生成任何页面".to_string());
    }
    let compiled_at = started.elapsed();
    let svg = svg_merged(&document, &SvgOptions::default(), Abs::pt(18.0));
    let svg_at = started.elapsed();
    let (width, height) =
        svg_dimensions(&svg).ok_or_else(|| "无法读取 Typst SVG 尺寸".to_string())?;
    let image = Image::load_from_svg_data(svg.as_bytes())
        .map_err(|_| "无法解析 Typst 生成的 SVG".to_string())?;
    if trace {
        eprintln!(
            "preview_timing pages={page_count} svg={}x{} compile_ms={:.1} svg_ms={:.1} raster_ms={:.1} total_ms={:.1}",
            width,
            height,
            compiled_at.as_secs_f64() * 1000.0,
            (svg_at - compiled_at).as_secs_f64() * 1000.0,
            (started.elapsed() - svg_at).as_secs_f64() * 1000.0,
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
    Ok((image, (height / width) as f32, page_count))
}

fn ensure_typst_preamble(source: &str) -> String {
    let mut missing = String::new();
    if !source.contains("#set page(") && !source.contains("#set page (") {
        missing.push_str("#set page(paper: \"a4\", margin: (x: 15mm, y: 14mm), fill: white)\n");
    }
    if !source.contains("#set text(") && !source.contains("#set text (") {
        missing.push_str(
            "#set text(font: (\"Libertinus Serif\", \"Microsoft YaHei\", \"SimSun\", \"SimHei\"), size: 10.5pt, lang: \"zh\")\n",
        );
    }
    if !source.contains("#set par(") && !source.contains("#set par (") {
        missing.push_str("#set par(justify: false, leading: 0.65em)\n");
    }
    if !source.contains("#set math.equation(") && !source.contains("#set math.equation (") {
        missing.push_str("#set math.equation(numbering: none)\n");
    }
    if missing.is_empty() {
        source.to_string()
    } else {
        format!("{missing}\n{source}")
    }
}

fn preview_note(syntax: PreviewSyntax, page_count: usize, converted: bool) -> String {
    match (syntax, converted) {
        (PreviewSyntax::Latex, _) => format!("LaTeX / Markdown · {page_count} 页"),
        (PreviewSyntax::Typst, true) => format!("临时转换 · {page_count} 页"),
        (PreviewSyntax::Typst, false) => format!("Typst 源码 · {page_count} 页"),
    }
}

fn error_preview(syntax: PreviewSyntax, error: &str, can_convert_typst: bool) -> DocumentPreview {
    let title = match syntax {
        PreviewSyntax::Latex => "页面预览失败",
        PreviewSyntax::Typst => "Typst 编译失败",
    };
    let svg = build_error_svg(title, error);
    let image = Image::load_from_svg_data(svg.as_bytes()).unwrap_or_default();
    DocumentPreview {
        image,
        aspect_ratio: (ERROR_PAGE_HEIGHT / ERROR_PAGE_WIDTH) as f32,
        note: format!(
            "{title}：{}",
            truncate(error.lines().next().unwrap_or(error), 72)
        ),
        can_convert_typst,
    }
}

fn build_error_svg(title: &str, detail: &str) -> String {
    let mut lines = Vec::new();
    for raw_line in detail.lines().take(10) {
        for chunk in wrap_plain_text(raw_line, 54) {
            lines.push(chunk);
        }
    }
    let mut body = format!(
        r##"<text x="48" y="84" font-family="Microsoft YaHei UI" font-size="24" font-weight="700" fill="#B45309">{}</text>"##,
        escape_xml(title)
    );
    for (index, line) in lines.iter().take(14).enumerate() {
        body.push_str(&format!(
            r##"<text x="48" y="{}" font-family="Consolas, Microsoft YaHei UI" font-size="14" fill="#475569">{}</text>"##,
            130 + index * 28,
            escape_xml(line)
        ));
    }
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{ERROR_PAGE_WIDTH:.0}" height="{ERROR_PAGE_HEIGHT:.0}" viewBox="0 0 {ERROR_PAGE_WIDTH:.0} {ERROR_PAGE_HEIGHT:.0}"><rect width="100%" height="100%" fill="#FFFFFF"/>{body}</svg>"##
    )
}

fn wrap_plain_text(text: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        current.push(ch);
        if current.chars().count() >= max_chars {
            lines.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn push_typst_math_block(body: &mut String, math: &str) {
    if math.is_empty() {
        return;
    }
    if !body.is_empty() && !body.ends_with("\n\n") {
        body.push('\n');
    }
    body.push_str(&typst_display_math(math));
    body.push_str("\n\n");
}

fn typst_display_math(math: &str) -> String {
    format!("$ {} $", math.trim())
}

fn latex_to_typst_math(latex: &str) -> String {
    let latex = strip_math_delimiters(latex.trim());
    if latex.is_empty() {
        return String::new();
    }
    let mut options = L2TOptions::default();
    options.frac_to_slash = false;
    let converted = latex_to_typst_with_options(&latex, &options);
    converted.trim().to_string()
}

fn convert_inline_markup(line: &str) -> String {
    let mut output = String::new();
    let mut cursor = 0usize;

    while cursor < line.len() {
        let rest = &line[cursor..];
        let candidates = [
            rest.find("$$").map(|pos| (pos, 2usize, "$$", true)),
            find_unescaped_pair(rest, r"\[").map(|pos| (pos, 2usize, r"\]", true)),
            find_unescaped_pair(rest, r"\(").map(|pos| (pos, 2usize, r"\)", false)),
            find_single_dollar_open(rest).map(|pos| (pos, 1usize, "$", false)),
        ];
        let Some((relative_start, open_len, closing, display)) = candidates
            .into_iter()
            .flatten()
            .min_by_key(|(pos, _, _, _)| *pos)
        else {
            output.push_str(&escape_typst_text(rest));
            break;
        };

        if relative_start > 0 {
            output.push_str(&escape_typst_text(&rest[..relative_start]));
        }
        let body_start = relative_start + open_len;
        let Some(relative_close) = find_closing_math(&rest[body_start..], closing) else {
            output.push_str(&escape_typst_text(&rest[relative_start..body_start]));
            cursor += body_start;
            continue;
        };
        let body_end = body_start + relative_close;
        let math = latex_to_typst_math(&rest[body_start..body_end]);
        if math.is_empty() {
            output.push_str(&escape_typst_text(
                &rest[relative_start..body_end + closing.len()],
            ));
        } else if display {
            output.push_str(&typst_display_math(&math));
        } else {
            output.push('$');
            output.push_str(&math);
            output.push('$');
        }
        cursor += body_end + closing.len();
    }

    output
}

fn find_unescaped_pair(text: &str, marker: &str) -> Option<usize> {
    text.match_indices(marker)
        .find_map(|(index, _)| (index == 0 || text.as_bytes()[index - 1] != b'\\').then_some(index))
}

fn find_single_dollar_open(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    text.match_indices('$').find_map(|(index, _)| {
        let previous = index.checked_sub(1).and_then(|pos| bytes.get(pos));
        let next = bytes.get(index + 1);
        (previous != Some(&b'$')
            && previous != Some(&b'\\')
            && next != Some(&b'$')
            && next.is_none_or(|value| !value.is_ascii_digit()))
        .then_some(index)
    })
}

fn find_closing_math(text: &str, closing: &str) -> Option<usize> {
    if closing != "$" {
        return text.find(closing);
    }
    let bytes = text.as_bytes();
    text.match_indices('$').find_map(|(index, _)| {
        let previous = index.checked_sub(1).and_then(|pos| bytes.get(pos));
        let next = bytes.get(index + 1);
        (previous != Some(&b'\\')
            && next != Some(&b'$')
            && next.is_none_or(|value| !value.is_ascii_digit()))
        .then_some(index)
    })
}

fn has_markdown_table(text: &str) -> bool {
    let lines = text.lines().collect::<Vec<_>>();
    lines
        .windows(2)
        .any(|pair| is_markdown_table_start(pair[0], pair[1]))
}

fn is_markdown_table_start(header: &str, separator: &str) -> bool {
    if !header.contains('|') || !separator.contains('|') {
        return false;
    }
    let separator_cells = split_markdown_row(separator);
    !separator_cells.is_empty()
        && separator_cells.iter().all(|cell| {
            let trimmed = cell.trim();
            !trimmed.is_empty()
                && trimmed.contains('-')
                && trimmed.chars().all(|ch| matches!(ch, '-' | ':' | ' '))
        })
}

fn convert_markdown_table(lines: &[&str]) -> Option<(usize, String)> {
    if lines.len() < 2 || !is_markdown_table_start(lines[0], lines[1]) {
        return None;
    }
    let header = split_markdown_row(lines[0]);
    if header.is_empty() {
        return None;
    }
    let mut rows = Vec::new();
    let mut index = 2usize;
    while index < lines.len() {
        let line = lines[index];
        if line.trim().is_empty() || !line.contains('|') {
            break;
        }
        rows.push(split_markdown_row(line));
        index += 1;
    }

    let column_count = std::iter::once(header.len())
        .chain(rows.iter().map(Vec::len))
        .max()
        .unwrap_or(1)
        .max(1);
    let mut output = format!(
        "#table(\n  columns: {column_count},\n  align: left,\n  stroke: 0.5pt + luma(170),\n  inset: 6pt,\n"
    );
    for row in std::iter::once(header).chain(rows) {
        output.push_str("  ");
        for column in 0..column_count {
            let cell = row.get(column).map(String::as_str).unwrap_or("");
            output.push('[');
            output.push_str(&convert_inline_markup(cell));
            output.push_str("], ");
        }
        output.push('\n');
    }
    output.push_str(")\n");
    Some((index, output))
}

fn split_markdown_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    let mut in_math = false;
    let mut chars = trimmed.chars().peekable();
    if chars.peek() == Some(&'|') {
        chars.next();
    }
    let mut ended_with_pipe = false;
    for ch in chars {
        if escaped {
            if ch == '|' {
                current.pop();
            }
            escaped = false;
            ended_with_pipe = false;
            current.push(ch);
            continue;
        }
        if ch == '\\' {
            escaped = true;
            ended_with_pipe = false;
            current.push(ch);
            continue;
        }
        if ch == '$' {
            in_math = !in_math;
            ended_with_pipe = false;
            current.push(ch);
            continue;
        }
        if ch == '|' && !in_math {
            cells.push(current.trim().to_string());
            current.clear();
            ended_with_pipe = true;
            continue;
        }
        ended_with_pipe = false;
        current.push(ch);
    }
    if !current.trim().is_empty() || !ended_with_pipe {
        cells.push(current.trim().to_string());
    }
    cells
}

fn parse_markdown_heading(line: &str) -> Option<(usize, &str)> {
    let hashes = line.chars().take_while(|ch| *ch == '#').count();
    if !(1..=6).contains(&hashes) || line.chars().nth(hashes) != Some(' ') {
        return None;
    }
    Some((hashes, line[hashes + 1..].trim_start()))
}

fn parse_ordered_list_item(line: &str) -> Option<&str> {
    let digits = line.chars().take_while(|ch| ch.is_ascii_digit()).count();
    if digits == 0 || digits > 3 {
        return None;
    }
    let rest = &line[digits..];
    let rest = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')'))?;
    rest.strip_prefix(' ').map(str::trim_start)
}

fn escape_typst_text(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(&next) = chars.peek() {
                if matches!(
                    next,
                    '\\' | '`'
                        | '*'
                        | '_'
                        | '{'
                        | '}'
                        | '['
                        | ']'
                        | '('
                        | ')'
                        | '#'
                        | '+'
                        | '-'
                        | '.'
                        | '!'
                        | '|'
                        | '>'
                        | '$'
                        | '~'
                        | '@'
                        | '<'
                        | '='
                ) {
                    chars.next();
                    output.push('\\');
                    output.push(next);
                    continue;
                }
            }
            output.push_str("\\\\");
            continue;
        }
        if matches!(
            ch,
            '\\' | '#'
                | '$'
                | '*'
                | '_'
                | '@'
                | '<'
                | '>'
                | '`'
                | '['
                | ']'
                | '~'
                | '='
                | '+'
                | '-'
        ) {
            output.push('\\');
        }
        output.push(ch);
    }
    output
}

fn strip_code_fence(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let first_line_end = trimmed.find('\n')?;
    if !trimmed[..first_line_end].trim().starts_with("```") {
        return None;
    }
    let body = &trimmed[first_line_end + 1..];
    body.trim_end().strip_suffix("```").map(str::trim)
}

fn strip_math_delimiters(input: &str) -> String {
    let mut text = input.trim();
    if let Some(unfenced) = strip_code_fence(text) {
        text = unfenced.trim();
    }
    for (opening, closing) in [("$$", "$$"), (r"\[", r"\]"), (r"\(", r"\)"), ("$", "$")] {
        if let Some(inner) = text
            .strip_prefix(opening)
            .and_then(|value| value.strip_suffix(closing))
        {
            return inner.trim().to_string();
        }
    }
    text.to_string()
}

fn svg_dimensions(svg: &str) -> Option<(f64, f64)> {
    let start = svg.find("<svg")?;
    let open_end = start + svg[start..].find('>')?;
    let open_tag = &svg[start..=open_end];
    parse_view_box(open_tag).or_else(|| {
        Some((
            parse_attribute_number(open_tag, "width")?,
            parse_attribute_number(open_tag, "height")?,
        ))
    })
}

fn parse_view_box(tag: &str) -> Option<(f64, f64)> {
    let marker = "viewBox=\"";
    let start = tag.find(marker)? + marker.len();
    let end = start + tag[start..].find('"')?;
    let values = tag[start..end]
        .split_whitespace()
        .filter_map(|value| value.parse::<f64>().ok())
        .collect::<Vec<_>>();
    (values.len() == 4 && values[2] > 0.0 && values[3] > 0.0).then_some((values[2], values[3]))
}

fn parse_attribute_number(tag: &str, name: &str) -> Option<f64> {
    let marker = format!("{name}=\"");
    let start = tag.find(&marker)? + marker.len();
    let end = start + tag[start..].find('"')?;
    tag[start..end]
        .trim()
        .trim_end_matches("pt")
        .trim_end_matches("px")
        .parse()
        .ok()
}

fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut output = text.chars().take(max_chars).collect::<String>();
    if text.chars().count() > max_chars {
        output.push('…');
    }
    output
}

#[cfg(test)]
mod tests {
    use super::{
        PreviewSyntax, convert_result_to_typst, render_preview, source_needs_typst_conversion,
        split_markdown_row,
    };
    use localocr_core::RecognitionMode;

    #[test]
    fn converts_formula_mode_latex_to_typst() {
        let converted =
            convert_result_to_typst(RecognitionMode::Formula, r"\[\frac{\sqrt[3]{6V_0}}{\pi}\]");
        assert!(converted.contains("frac("));
        assert!(converted.contains("root(3"));
        assert!(converted.contains("$ "));
    }

    #[test]
    fn keeps_pipes_inside_table_math_and_unescapes_pipes() {
        assert_eq!(
            split_markdown_row(r"| $|x|$ | a \| b |"),
            vec!["$|x|$".to_string(), "a | b".to_string()]
        );
    }

    #[test]
    fn escapes_typst_markup_in_plain_ocr_text() {
        let text = "计算 a = b + c - d * e / f，并保留 # @ [x] <tag> ~ 等字面字符";
        let preview = render_preview(RecognitionMode::Text, text, PreviewSyntax::Latex)
            .expect("plain text with markup characters should still render");
        assert!(preview.note.contains("页"));
        assert!(!preview.note.contains("失败"));
    }

    #[test]
    fn unescapes_markdown_punctuation_before_typst_escaping() {
        let converted =
            convert_result_to_typst(RecognitionMode::Text, r"优惠 \$5，且 a \| b，保留 \alpha。");
        assert!(converted.contains(r"\$5"));
        assert!(!converted.contains(r"\\\$5"));
        assert!(converted.contains(r"\|"));
        assert!(!converted.contains(r"\\\|"));
        assert!(converted.contains(r"\\alpha"));
    }

    #[test]
    fn converts_markdown_page_and_renders_all_content() {
        let text = "1. 分子的两种模型（分子体积为V0，分子直径为d）\n\n$$\nV_{0},\n$$\n\n\
            (1)球体模型直径 d=\n\n$$\nd=\\sqrt[3]{\\frac{6V_{0}}{\\pi}},\n$$\n\n\
            | 模型 | 体积 |\n|---|---|\n| 球体 | $V_0$ |\n| 立方体 | $d^3$ |";
        let converted = convert_result_to_typst(RecognitionMode::Auto, text);
        assert!(converted.contains("分子的两种模型"));
        assert!(converted.contains("#table("));
        assert!(converted.contains("直径"));
        assert!(converted.contains("root(3"));
        let preview = render_preview(RecognitionMode::Auto, text, PreviewSyntax::Latex)
            .expect("page preview should render");
        assert!(preview.note.contains("页"));
        assert!(preview.aspect_ratio > 0.5);
        assert!(preview.image.size().width > 0);
    }

    #[test]
    fn renders_native_typst_page() {
        let text = "= 物理笔记\n\n这是正文，包含行内公式 $x^2 + y^2 = z^2$。\n\n$ sum_(i=1)^n i = (n(n+1))/2 $";
        assert!(!source_needs_typst_conversion(RecognitionMode::Text, text));
        let preview = render_preview(RecognitionMode::Text, text, PreviewSyntax::Typst)
            .expect("typst preview should render");
        assert!(preview.note.contains("页"));
        assert!(!preview.can_convert_typst);
        assert!(preview.note.contains("Typst"));
    }

    #[test]
    fn renders_typst_conversion_for_ocr_text() {
        let text = "$$\n\\begin{aligned} a &= b + c \\\\ d &= \\sqrt{x} \\end{aligned}\n$$";
        let preview = render_preview(RecognitionMode::Auto, text, PreviewSyntax::Typst)
            .expect("converted typst preview should render");
        assert!(preview.can_convert_typst);
        assert!(preview.image.size().width > 0);
    }

    #[test]
    fn reports_typst_syntax_errors_in_preview() {
        let preview = render_preview(
            RecognitionMode::Text,
            "#set text(font: \"Microsoft YaHei\")\n\n$ x^2 $ #invalid(",
            PreviewSyntax::Typst,
        )
        .expect("error page should render");
        assert!(preview.note.contains("编译失败"));
    }

    #[test]
    fn renders_full_page_markdown_with_formula_and_table() {
        let text = "# 物理笔记\n\n\
            1. 分子的两种模型（分子体积为 V0，分子直径为 d）\n\n\
            球体模型体积与直径关系：\n\n\
            $$\nV_{0}=\\frac{4}{3}\\pi\\left(\\frac{d}{2}\\right)^{3}\n$$\n\n\
            由此可得：\n\n\
            $$\nd=\\sqrt[3]{\\frac{6V_{0}}{\\pi}}\n$$\n\n\
            | 模型 | 体积 | 直径 |\n|---|---|---|\n\
            | 球体 | $V_0$ | $d$ |\n| 立方体 | $a^3$ | $a$ |\n\n\
            > 提示：公式与表格应同时出现在整页预览中。";
        let preview = render_preview(RecognitionMode::Auto, text, PreviewSyntax::Latex)
            .expect("full page preview should render");
        assert!(preview.note.contains("页"));
        assert!(preview.aspect_ratio > 1.2);
        let buffer = preview.image.to_rgba8().expect("preview should rasterize");
        let size = buffer.size();
        assert!(size.width >= 600);
        assert!(size.height > size.width);
    }

    #[test]
    fn converted_source_is_not_converted_twice() {
        let converted =
            convert_result_to_typst(RecognitionMode::Formula, r"\[\frac{\sqrt[3]{6V_0}}{\pi}\]");
        assert!(!source_needs_typst_conversion(
            RecognitionMode::Formula,
            &converted
        ));
        let preview = render_preview(RecognitionMode::Formula, &converted, PreviewSyntax::Typst)
            .expect("converted source should render natively");
        assert!(!preview.can_convert_typst);
        assert!(preview.note.contains("Typst 源码"));
    }

    #[test]
    fn merges_multiple_pages_into_one_scrollable_preview() {
        let text = (1..=70)
            .map(|index| {
                format!(
                    "第 {index} 段：整页预览需要按 A4 页面自动分页，并在一个可滚动视图中连续显示全部页面内容。"
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        let preview = render_preview(RecognitionMode::Text, &text, PreviewSyntax::Latex)
            .expect("long document should render");
        assert!(preview.note.contains("页"));
        assert!(!preview.note.contains("1 页"));
        assert!(preview.aspect_ratio > 1.8);
        assert!(preview.image.size().width >= 600);
    }
}
