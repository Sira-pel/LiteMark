//! Headless dump of the production markdown render tree.
//!
//! `parse_document` is what the editor lays out. `visual_rows` is what
//! `EditorElement` uses to wrap each line's display text. Both are called
//! directly. This module exists only for `cargo test`.

use std::env;
use std::fs;
use std::ops::Range;
use std::time::Instant;

use crate::model::text_ops::visual_rows;

use super::{
    parse_document, LineKind, ParsedDocument, ResolvedLine, StyledSegment, TableColumnAlign,
};

pub fn render_tree(markdown: &str, wrap_cols: usize) -> String {
    let doc = parse_document(markdown);
    let mut out = String::new();
    out.push_str(&format!("bytes={}\n", markdown.len()));
    out.push_str(&format!("lines={}\n", doc.lines.len()));
    out.push_str(&format!("wrap_cols={wrap_cols}\n"));

    for line_index in 0..doc.lines.len() {
        let line = doc.resolve_line(line_index, markdown);
        let disp = line.display_text(markdown);
        out.push_str(&format!(
            "line[{line_index}] {} source={} display={}\n",
            kind_token(&doc, markdown, &line),
            range_token(&line.source()),
            quote_token(disp),
        ));
        if matches!(line.kind(), LineKind::SetextUnderline) {
            continue;
        }

        if let Some(table_row) = doc.table_row_ref(&line) {
            for (cell_index, cell) in table_row.cells().enumerate() {
                let align = table_row
                    .alignments
                    .get(cell_index)
                    .copied()
                    .unwrap_or(TableColumnAlign::None);
                let text = slice_text(markdown, &cell);
                out.push_str(&format!(
                    "cell[{line_index}][{cell_index}] source={} align={} text={}\n",
                    range_token(&cell),
                    align_token(align),
                    quote_token(&text),
                ));
            }
        }

        // Plain paragraphs have no stored inline runs. Make that observable
        // so fixtures can distinguish plain text from unintended formatting.
        if matches!(line.kind(), LineKind::Paragraph) && line.styled_segments().is_empty() {
            out.push_str(&format!("plain[{line_index}] text={}\n", quote_token(disp)));
        }
        for (segment_index, segment) in line.styled_segments().iter().enumerate() {
            out.push_str(&format!(
                "segment[{line_index}][{segment_index}] {}\n",
                segment_token(markdown, &line, segment),
            ));
        }

        let rows = visual_rows(disp, wrap_cols);
        for (row_index, (start, end)) in rows.iter().enumerate() {
            let text = slice_text(disp, &(*start..*end));
            out.push_str(&format!(
                "row[{line_index}][{row_index}] display={start}..{end} text={}\n",
                quote_token(&text),
            ));
        }
    }

    out
}

fn kind_token(doc: &ParsedDocument, markdown: &str, line: &ResolvedLine) -> String {
    match line.kind() {
        LineKind::Empty => "kind=Empty".to_string(),
        LineKind::Paragraph => "kind=Paragraph".to_string(),
        LineKind::Heading { level } => format!("kind=Heading level={level}"),
        LineKind::Blockquote => "kind=Blockquote".to_string(),
        LineKind::ListItem {
            ordered,
            number,
            task,
            indent_cols,
            ..
        } => {
            let checkbox = line
                .checkbox_source()
                .map_or_else(|| "-".into(), |r| range_token(&r));
            format!(
                "kind=ListItem ordered={ordered} number={number} task={} indent_cols={indent_cols} checkbox={checkbox}",
                task_token(task),
            )
        }
        LineKind::CodeFence { opening, .. } => {
            let language_token = match line.fence_language(markdown) {
                Some(language) => quote_token(language),
                None => "-".to_string(),
            };
            format!("kind=CodeFence opening={opening} language={language_token}")
        }
        LineKind::CodeLine => "kind=CodeLine".to_string(),
        LineKind::HorizontalRule => "kind=HorizontalRule".to_string(),
        LineKind::Frontmatter { delimiter } => format!("kind=Frontmatter delimiter={delimiter}"),
        LineKind::TableDelimiter => "kind=TableDelimiter".to_string(),
        LineKind::SetextUnderline => "kind=SetextUnderline".to_string(),
        LineKind::TableRow { is_header, .. } => format!(
            "kind=TableRow header={is_header} cells={}",
            doc.table_row_ref(line).map_or(0, |r| r.col_count())
        ),
    }
}

fn segment_token(markdown: &str, line: &ResolvedLine, segment: &StyledSegment) -> String {
    let link = match line.segment_link_url(segment) {
        Some(url) => quote_token(url),
        None => "-".to_string(),
    };
    let source = segment.source(line.source_start());
    let text = slice_text(markdown, &source);
    format!(
        "source={} bold={} italic={} underline={} strike={} code={} link={} text={}",
        range_token(&source),
        segment.bold(),
        segment.italic(),
        segment.underline(),
        segment.strike(),
        segment.code(),
        link,
        quote_token(&text),
    )
}

fn task_token(task: Option<bool>) -> &'static str {
    match task {
        None => "none",
        Some(true) => "checked",
        Some(false) => "unchecked",
    }
}

fn align_token(align: TableColumnAlign) -> &'static str {
    match align {
        TableColumnAlign::None => "none",
        TableColumnAlign::Left => "left",
        TableColumnAlign::Center => "center",
        TableColumnAlign::Right => "right",
    }
}

fn range_token(range: &Range<usize>) -> String {
    format!("{}..{}", range.start, range.end)
}

fn quote_token(text: &str) -> String {
    format!("{text:?}")
}

fn slice_text(text: &str, range: &Range<usize>) -> String {
    if range.start > range.end
        || range.end > text.len()
        || !text.is_char_boundary(range.start)
        || !text.is_char_boundary(range.end)
    {
        return format!("<invalid {}..{}>", range.start, range.end);
    }
    text[range.start..range.end].to_string()
}

#[test]
fn render_tree_heading_line_is_exact() {
    let dump = render_tree("# Title\n", 40);
    let expected = "line[0] kind=Heading level=1 source=0..7 display=\"Title\"";
    assert!(
        dump.lines().any(|line| line == expected),
        "missing exact line {expected}\ndump:\n{dump}"
    );
}

/// Harness entry. Ignored so `cargo test` does not require fixture env vars.
///
/// ```text
/// LITEMARK_RENDER_IN=note.md LITEMARK_RENDER_OUT=/tmp/out.txt LITEMARK_WRAP_COLS=40 \
///   cargo test --bin litemark markdown::render_dump::dump_render_tree -- --ignored --exact --nocapture
/// ```
#[test]
#[ignore = "verify-litemark harness; set LITEMARK_RENDER_IN and LITEMARK_RENDER_OUT"]
fn dump_render_tree() {
    let input_path = env::var("LITEMARK_RENDER_IN").expect("LITEMARK_RENDER_IN");
    let output_path = env::var("LITEMARK_RENDER_OUT").expect("LITEMARK_RENDER_OUT");
    let wrap_cols = env::var("LITEMARK_WRAP_COLS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(40);
    let markdown =
        fs::read_to_string(&input_path).unwrap_or_else(|err| panic!("read {input_path}: {err}"));
    let started = Instant::now();
    let dump = render_tree(&markdown, wrap_cols);
    let elapsed_us = started.elapsed().as_micros();
    fs::write(&output_path, &dump).unwrap_or_else(|err| panic!("write {output_path}: {err}"));
    eprintln!("LITEMARK_ELAPSED_US={elapsed_us}");
    eprintln!("LITEMARK_RENDER_OUT={output_path}");
}
