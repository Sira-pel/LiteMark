//! Shared Markdown dialect engine used by WYSIWYG parsing, HTML export,
//! plain-text export, and PDF export so all views agree on LiteMark's rules:
//! - YAML frontmatter (`---\n...\n---` at line 0)
//! - Double-tilde strikethrough (`~~strike~~`; single `~` stays plain text)
//! - Highlight spans (`==highlight==`)
//! - CommonMark code-span edge space stripping (`` ` foo ` ``)

use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd};
use std::ops::Range;

/// A validated YAML frontmatter block starting on line 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrontmatterSpan {
    /// 0-based line index of the closing `---` line.
    pub close_line: usize,
    /// Byte offset immediately after the closing `---` line's line ending.
    pub byte_end: usize,
}

/// True when the byte at `pos` is preceded by an odd number of backslashes.
#[inline]
pub(crate) fn is_escaped_at(bytes: &[u8], pos: usize) -> bool {
    let mut slashes = 0usize;
    let mut p = pos;
    while p > 0 && bytes[p - 1] == b'\\' {
        slashes += 1;
        p -= 1;
    }
    slashes % 2 == 1
}

/// True when `line` (without its line ending) is an exact `---` frontmatter
/// delimiter (column 0, optional trailing spaces/tabs only).
#[inline]
pub(crate) fn is_frontmatter_delimiter(line: &str) -> bool {
    line.strip_prefix("---")
        .is_some_and(|rest| rest.bytes().all(|b| b == b' ' || b == b'\t'))
}

/// True when `line` is an unindented YAML mapping key (`title: value` or `tags:`).
fn is_yaml_key_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    if bytes.is_empty() || !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
        return false;
    }
    let mut i = 1usize;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'-' | b'.'))
    {
        i += 1;
    }
    bytes.get(i) == Some(&b':') && bytes.get(i + 1).is_none_or(|&b| b == b' ' || b == b'\t')
}

/// True when `line` may legally appear inside a YAML frontmatter block.
fn is_yaml_frontmatter_body_line(line: &str, seen_key: bool) -> bool {
    if line.bytes().all(|b| matches!(b, b' ' | b'\t')) {
        return true;
    }
    let trimmed_start = line.trim_start_matches([' ', '\t']);
    if trimmed_start.starts_with('#') {
        return true;
    }
    if is_yaml_key_line(line) {
        return true;
    }
    if seen_key
        && (line.starts_with(' ')
            || line.starts_with('\t')
            || line.starts_with("- ")
            || line == "-")
    {
        return true;
    }
    false
}

/// Detect a valid YAML frontmatter block at byte 0 of `markdown`.
///
/// Requires line 0 to be `---`, a matching closing `---` line, at least one
/// top-level YAML `key:` line, and only YAML mapping/list/indented/comment/blank
/// lines in between so ordinary horizontal rules (`---\nParagraph\n---`) are
/// never mistaken for frontmatter.
pub fn detect_frontmatter(markdown: &str) -> Option<FrontmatterSpan> {
    scan_frontmatter(markdown).0
}

/// [`detect_frontmatter`], with the offset after the last line that decided it
/// (`usize::MAX` while the block is still open at the end of the text). An edit
/// wholly after that offset can't add, remove or resize the block.
pub(crate) fn scan_frontmatter(markdown: &str) -> (Option<FrontmatterSpan>, usize) {
    let bytes = markdown.as_bytes();
    let mut start = 0usize;
    let mut line_idx = 0usize;
    let mut seen_key = false;

    while start < bytes.len() {
        let (text_end, next_start) = match memchr::memchr2(b'\n', b'\r', &bytes[start..]) {
            None => (bytes.len(), bytes.len()),
            Some(skip) => {
                let at = start + skip;
                let crlf = bytes[at] == b'\r' && bytes.get(at + 1) == Some(&b'\n');
                (at, at + 1 + usize::from(crlf))
            }
        };
        let line = &markdown[start..text_end];
        if line_idx == 0 {
            if !is_frontmatter_delimiter(line) {
                return (None, next_start);
            }
        } else if is_frontmatter_delimiter(line) {
            let span = seen_key.then_some(FrontmatterSpan {
                close_line: line_idx,
                byte_end: next_start,
            });
            return (span, next_start);
        } else {
            if is_yaml_key_line(line) {
                seen_key = true;
            } else if !is_yaml_frontmatter_body_line(line, seen_key) {
                return (None, next_start);
            }
        }
        start = next_start;
        line_idx += 1;
    }
    (None, usize::MAX)
}

/// True when `rest`, the lines after some edited first lines, could be the end
/// of a frontmatter block: only YAML up to a closing `---`.
pub(crate) fn frontmatter_may_close_in(rest: &str) -> bool {
    for line in rest.split(['\n', '\r']) {
        if is_frontmatter_delimiter(line) {
            return true;
        }
        if !is_yaml_frontmatter_body_line(line, true) {
            return false;
        }
    }
    false
}

/// Return `markdown` with any leading YAML frontmatter block stripped.
pub fn strip_frontmatter(markdown: &str) -> &str {
    detect_frontmatter(markdown).map_or(markdown, |fm| &markdown[fm.byte_end..])
}

/// True when `range` in `source` is a `~~double tilde~~` strikethrough span
/// rather than a single-tilde `~...~` span.
#[inline]
pub(crate) fn is_double_tilde_strike(source: &str, range: &Range<usize>) -> bool {
    range.end >= range.start + 4
        && source
            .get(range.clone())
            .is_some_and(|s| s.starts_with("~~") && s.ends_with("~~"))
}

/// CommonMark §6.1: a code span whose content starts and ends with `' '`
/// (and is not all spaces) strips one leading and one trailing space.
#[inline]
pub(crate) fn code_span_has_padding(raw_inner: &str) -> bool {
    raw_inner.len() >= 2
        && raw_inner.starts_with(' ')
        && raw_inner.ends_with(' ')
        && raw_inner.bytes().any(|b| b != b' ')
}

/// Canonical `==highlight==` opener flanking rule: followed by non-whitespace
/// and not preceded by alphanumeric (`x==1` stays plain).
#[inline]
pub(crate) fn can_open_highlight(prev: Option<char>, next: Option<char>) -> bool {
    next.is_some_and(|c| !c.is_whitespace()) && !prev.is_some_and(char::is_alphanumeric)
}

/// Canonical `==highlight==` closer flanking rule: preceded by non-whitespace
/// and not followed by alphanumeric (`x==1` stays plain).
#[inline]
pub(crate) fn can_close_highlight(prev: Option<char>, next: Option<char>) -> bool {
    prev.is_some_and(|c| !c.is_whitespace()) && !next.is_some_and(char::is_alphanumeric)
}

/// Convert single-tilde `~text~` strikethrough events from `pulldown-cmark`
/// back into literal `~` text so only `~~text~~` renders as strikethrough.
pub(crate) fn normalize_strikethrough<'a>(
    source: &str,
    events: impl Iterator<Item = (Event<'a>, Range<usize>)>,
) -> Vec<(Event<'a>, Range<usize>)> {
    if memchr::memchr(b'~', source.as_bytes()).is_none() {
        return events.collect();
    }
    let mut out = Vec::new();
    let mut valid_stack: Vec<bool> = Vec::new();
    for (event, range) in events {
        match event {
            Event::Start(Tag::Strikethrough) => {
                let valid = is_double_tilde_strike(source, &range);
                valid_stack.push(valid);
                if valid {
                    out.push((Event::Start(Tag::Strikethrough), range));
                } else {
                    let tilde_end = (range.start + 1).min(range.end);
                    out.push((Event::Text(CowStr::Borrowed("~")), range.start..tilde_end));
                }
            }
            Event::End(TagEnd::Strikethrough) => {
                if valid_stack.pop().unwrap_or(true) {
                    out.push((Event::End(TagEnd::Strikethrough), range));
                } else {
                    let tilde_start = range.end.saturating_sub(1).max(range.start);
                    out.push((Event::Text(CowStr::Borrowed("~")), tilde_start..range.end));
                }
            }
            other => out.push((other, range)),
        }
    }
    out
}

fn is_inline_start(tag: &Tag<'_>) -> bool {
    matches!(
        tag,
        Tag::Emphasis | Tag::Strong | Tag::Strikethrough | Tag::Link { .. }
    )
}

fn is_inline_end(tag: &TagEnd) -> bool {
    matches!(
        tag,
        TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link
    )
}

/// Converts paired `==text==` spans in inline text into `<mark>text</mark>`
/// (when `emit_html` is true) or strips the `==` markers (for plain text).
/// Skips code blocks, inline code spans, raw HTML, and image alt text.
pub(crate) fn apply_highlights<'a>(
    markdown: &'a str,
    items: Vec<(Event<'a>, Range<usize>)>,
    emit_html: bool,
) -> Vec<(Event<'a>, Range<usize>)> {
    if !markdown.contains("==") {
        return items;
    }

    let md_bytes = markdown.as_bytes();
    let mut replacements: Vec<(usize, usize, bool)> = Vec::new(); // (ev_idx, rel_offset, is_open)
    let mut in_code_block = 0usize;
    let mut in_image = 0usize;
    let mut inline_depth = 0usize;
    // Open highlight markers at each inline nesting depth: (ev_idx, rel_offset, depth)
    let mut open_stack: Vec<(usize, usize, usize)> = Vec::new();

    for idx in 0..items.len() {
        match &items[idx].0 {
            Event::Start(Tag::CodeBlock(_)) => {
                in_code_block += 1;
                open_stack.clear();
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code_block = in_code_block.saturating_sub(1);
                open_stack.clear();
            }
            Event::Start(Tag::Image { .. }) => {
                in_image += 1;
            }
            Event::End(TagEnd::Image) => {
                in_image = in_image.saturating_sub(1);
            }
            Event::Start(tag) if is_inline_start(tag) => {
                inline_depth += 1;
            }
            Event::End(tag) if is_inline_end(tag) => {
                open_stack.retain(|&(_, _, d)| d < inline_depth);
                inline_depth = inline_depth.saturating_sub(1);
            }
            Event::Start(_) | Event::End(_) | Event::Rule => {
                open_stack.clear();
                inline_depth = 0;
            }
            Event::Text(text) if in_code_block == 0 && in_image == 0 => {
                let bytes = text.as_bytes();
                if !text.contains("==") {
                    continue;
                }
                let range = &items[idx].1;
                let exact_slice = markdown.get(range.clone()) == Some(text.as_ref());
                let mut i = 0usize;
                while i < bytes.len() {
                    if bytes[i] != b'=' {
                        i += 1;
                        continue;
                    }
                    let start = i;
                    while i < bytes.len() && bytes[i] == b'=' {
                        i += 1;
                    }
                    let len = i - start;
                    if len != 2 {
                        continue;
                    }
                    if exact_slice {
                        let abs_start = range.start + start;
                        let abs_end = range.start + i;
                        if is_escaped_at(md_bytes, abs_start)
                            || (abs_start > 0 && md_bytes[abs_start - 1] == b'=')
                            || md_bytes.get(abs_end) == Some(&b'=')
                        {
                            continue;
                        }
                    } else if start == 0
                        && range.start > 0
                        && matches!(md_bytes[range.start - 1], b'\\' | b'=')
                    {
                        continue;
                    }

                    let prev_char = if start > 0 {
                        text[..start].chars().next_back()
                    } else if idx > 0 {
                        match &items[idx - 1].0 {
                            Event::End(t) if is_inline_end(t) => Some(')'),
                            Event::Code(_)
                            | Event::InlineHtml(_)
                            | Event::InlineMath(_)
                            | Event::DisplayMath(_) => Some(')'),
                            Event::Text(prev) => prev.chars().next_back(),
                            _ => None,
                        }
                    } else {
                        None
                    };

                    let next_char = if i < bytes.len() {
                        text[i..].chars().next()
                    } else if idx + 1 < items.len() {
                        match &items[idx + 1].0 {
                            Event::Start(t) if is_inline_start(t) => Some('('),
                            Event::Code(_)
                            | Event::InlineHtml(_)
                            | Event::InlineMath(_)
                            | Event::DisplayMath(_) => Some('('),
                            Event::Text(next) => next.chars().next(),
                            _ => None,
                        }
                    } else {
                        None
                    };

                    let can_close = can_close_highlight(prev_char, next_char);
                    let can_open = can_open_highlight(prev_char, next_char);

                    if can_close
                        && open_stack.last().is_some_and(|&(o_ev, o_off, d)| {
                            d == inline_depth && (o_ev < idx || o_off + 2 < start)
                        })
                    {
                        let (o_ev, o_off, _) = open_stack.pop().unwrap();
                        replacements.push((o_ev, o_off, true));
                        replacements.push((idx, start, false));
                    } else if can_open && !open_stack.iter().any(|&(_, _, d)| d == inline_depth) {
                        open_stack.push((idx, start, inline_depth));
                    }
                }
            }
            _ => {}
        }
    }

    if replacements.is_empty() {
        return items;
    }

    replacements.sort_by_key(|&(ev_idx, rel, _)| (ev_idx, rel));
    let mut out = Vec::with_capacity(items.len() + replacements.len() * 2);
    let mut r_ix = 0usize;
    for (ev_idx, (event, range)) in items.into_iter().enumerate() {
        if r_ix >= replacements.len() || replacements[r_ix].0 != ev_idx {
            out.push((event, range));
            continue;
        }
        let Event::Text(text) = event else {
            out.push((event, range));
            continue;
        };
        let slice_cow = |cow: &CowStr<'a>, start: usize, end: usize| -> CowStr<'a> {
            match cow {
                CowStr::Borrowed(s) => CowStr::Borrowed(&s[start..end]),
                CowStr::Boxed(_) | CowStr::Inlined(_) => CowStr::from(cow[start..end].to_string()),
            }
        };
        let mut cursor = 0usize;
        while r_ix < replacements.len() && replacements[r_ix].0 == ev_idx {
            let (_, rel, is_open) = replacements[r_ix];
            r_ix += 1;
            if rel > cursor {
                out.push((Event::Text(slice_cow(&text, cursor, rel)), range.clone()));
            }
            if emit_html {
                let tag = if is_open { "<mark>" } else { "</mark>" };
                out.push((Event::Html(CowStr::Borrowed(tag)), range.clone()));
            }
            cursor = rel + 2;
        }
        if cursor < text.len() {
            out.push((Event::Text(slice_cow(&text, cursor, text.len())), range));
        }
    }
    out
}

/// Standard `pulldown-cmark` options for LiteMark's export pipelines.
pub(crate) fn export_pulldown_options(footnotes: bool) -> Options {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_MATH);
    if footnotes {
        options.insert(Options::ENABLE_FOOTNOTES);
    }
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options
}

/// Parse `markdown` through LiteMark's unified export dialect:
/// strips YAML frontmatter, parses CommonMark/GFM via `pulldown-cmark`,
/// enforces `~~` double-tilde strikethrough, and applies `==highlight==`.
///
/// Returns `(body_without_frontmatter, events)` where every event's byte range
/// indexes into `body_without_frontmatter`.
///
/// Parse formulas in every format to protect their contents from Markdown.
/// Only HTML renders the math events. Other formats keep the source text.
pub(crate) fn parse_export_events<'a>(
    markdown: &'a str,
    footnotes: bool,
    emit_highlight_html: bool,
    render_math: bool,
) -> (&'a str, Vec<(Event<'a>, Range<usize>)>) {
    let body = strip_frontmatter(markdown);
    let options = export_pulldown_options(footnotes);
    let raw = Parser::new_ext(body, options).into_offset_iter();
    let normalized = normalize_strikethrough(body, raw);
    let mut events = apply_highlights(body, normalized, emit_highlight_html);
    // Convert after processing markup so even `*` and `==` stay literal.
    for (event, range) in &mut events {
        let literal = match event {
            // As in the editor, a `$x$` formula that runs over a line break
            // stays text, and so does `$5 and $10`. (A `$$` block over
            // several lines is drawn by both.)
            Event::InlineMath(_) => {
                !render_math
                    || !crate::markdown::math::closes_inline_math(body.as_bytes().get(range.end))
                    || body[range.clone()].contains(['\n', '\r'])
            }
            Event::DisplayMath(_) => !render_math,
            _ => false,
        };
        if literal {
            let raw = &body[range.clone()];
            // A formula over several lines inside a blockquote or list has its
            // `> ` markers and indentation in the raw range, so rebuild it
            // from the formula text, which has them stripped.
            let text = if raw.contains(['\n', '\r']) {
                match event {
                    Event::InlineMath(tex) => CowStr::from(format!("${tex}$")),
                    Event::DisplayMath(tex) => CowStr::from(format!("$${tex}$$")),
                    _ => CowStr::Borrowed(raw),
                }
            } else {
                CowStr::Borrowed(raw)
            };
            *event = Event::Text(text);
        }
    }
    (body, events)
}

/// Plain text and PDF can't render raw HTML blocks. Convert their text nodes
/// into paragraph events while leaving normal inline Markdown events intact.
pub(crate) fn parse_text_export_events(
    markdown: &str,
    footnotes: bool,
    emit_highlight_html: bool,
) -> (&str, Vec<(Event<'_>, Range<usize>)>) {
    let (body, events) = parse_export_events(markdown, footnotes, emit_highlight_html, false);
    if !events
        .iter()
        .any(|(event, _)| matches!(event, Event::Start(Tag::HtmlBlock)))
    {
        return (body, events);
    }
    let mut out = Vec::with_capacity(events.len());
    let mut block = None;
    for (event, range) in events {
        match event {
            Event::Start(Tag::HtmlBlock) => block = Some(String::new()),
            Event::Html(html) if block.is_some() => {
                if let Some(block) = block.as_mut() {
                    block.push_str(&html);
                }
            }
            Event::End(TagEnd::HtmlBlock) => {
                if let Some(html) = block.take() {
                    let text = html_block_text(&html);
                    if !text.trim().is_empty() {
                        out.push((Event::Start(Tag::Paragraph), range.clone()));
                        for (i, line) in text.trim_end_matches('\n').split('\n').enumerate() {
                            if i != 0 {
                                out.push((Event::HardBreak, range.clone()));
                            }
                            out.push((Event::Text(CowStr::from(line.to_owned())), range.clone()));
                        }
                        out.push((Event::End(TagEnd::Paragraph), range));
                    }
                }
            }
            event => out.push((event, range)),
        }
    }
    (body, out)
}

fn html_block_text(html: &str) -> String {
    use html5gum::{DefaultEmitter, Token, Tokenizer};

    let mut emitter = DefaultEmitter::default();
    emitter.naively_switch_states(true);
    let mut text = String::new();
    let mut suppressed = Vec::new();
    let mut space = false;
    let mut preformatted = 0usize;
    let block_tag = |name: &[u8]| {
        matches!(
            name,
            b"address"
                | b"article"
                | b"aside"
                | b"blockquote"
                | b"br"
                | b"dd"
                | b"div"
                | b"dt"
                | b"figcaption"
                | b"footer"
                | b"h1"
                | b"h2"
                | b"h3"
                | b"h4"
                | b"h5"
                | b"h6"
                | b"header"
                | b"hr"
                | b"li"
                | b"main"
                | b"p"
                | b"pre"
                | b"section"
                | b"tr"
        )
    };
    let non_text_tag = |name: &[u8]| {
        matches!(
            name,
            b"script" | b"style" | b"head" | b"title" | b"template"
        )
    };
    for token in Tokenizer::new_with_emitter(html, emitter).flatten() {
        match token {
            Token::StartTag(tag) if non_text_tag(tag.name.as_ref()) => suppressed.push(tag.name),
            // Closing an outer element also ends the unclosed ones inside it.
            Token::EndTag(tag) if suppressed.contains(&tag.name) => {
                let open = suppressed.iter().rposition(|name| *name == tag.name);
                suppressed.truncate(open.unwrap_or(0));
            }
            _ if !suppressed.is_empty() => {}
            Token::StartTag(tag) if block_tag(tag.name.as_ref()) => {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                space = false;
                preformatted += usize::from(tag.name.as_ref() == b"pre");
            }
            Token::EndTag(tag) if block_tag(tag.name.as_ref()) => {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                space = false;
                if tag.name.as_ref() == b"pre" {
                    preformatted = preformatted.saturating_sub(1);
                }
            }
            Token::String(value) => {
                let value = String::from_utf8_lossy(value.value.as_ref());
                if preformatted > 0 {
                    text.push_str(&value);
                } else {
                    for ch in value.chars() {
                        if ch.is_ascii_whitespace() {
                            space = !text.is_empty() && !text.ends_with('\n');
                        } else {
                            if std::mem::take(&mut space) {
                                text.push(' ');
                            }
                            text.push(ch);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::{export_to_plaintext, markdown_to_html_body, parse_document, LineKind};

    #[test]
    fn html_text_after_unclosed_or_nested_hidden_elements_is_kept() {
        for (html, expected) in [
            ("<template><head>x</template><p>shown</p>", "shown"),
            ("<head><template></head><p>shown</p>", "shown"),
            ("<style>a</style><p>shown</p>", "shown"),
            (
                "<pre>a  b<pre>c  d</pre>e  f</pre>g  h",
                "a  b\nc  d\ne  f\ng h",
            ),
        ] {
            assert_eq!(html_block_text(html).trim(), expected, "{html}");
        }
    }

    #[test]
    fn double_tilde_strikethrough_parity_across_wysiwyg_and_exports() {
        let approx = "takes ~10 to ~20 minutes and ~single~ stays plain";
        let doc = parse_document(approx);
        let l0 = doc.resolve_line(0, approx);
        assert_eq!(l0.display_text(approx), approx);
        assert!(l0.styled_segments().is_empty());
        assert!(!markdown_to_html_body(approx).contains("<del>"));
        assert_eq!(export_to_plaintext(approx), approx);

        let real = "keep ~~gone~~ and ~approx~";
        let doc = parse_document(real);
        let l0 = doc.resolve_line(0, real);
        assert_eq!(l0.display_text(real), "keep gone and ~approx~");
        let strikes: Vec<&str> = l0
            .abs_styled_segments()
            .filter(|s| s.strike)
            .map(|s| &real[s.source])
            .collect();
        assert_eq!(strikes, vec!["gone"]);
        let html = markdown_to_html_body(real);
        assert!(html.contains("<del>gone</del>"), "{html}");
        assert!(html.contains("~approx~"), "{html}");
        assert_eq!(export_to_plaintext(real), "keep gone and ~approx~");
    }

    #[test]
    fn yaml_frontmatter_detection_rendering_incremental_and_export_stripping() {
        let md = "---\ntitle: LiteMark\ntags:\n  - rust\n  - editor\n---\n# Hello\n\nBody";
        let fm = detect_frontmatter(md).expect("valid frontmatter");
        assert_eq!(fm.close_line, 5);
        assert_eq!(strip_frontmatter(md), "# Hello\n\nBody");

        let parsed = parse_document(md);
        assert_eq!(
            parsed.lines[0].kind(),
            LineKind::Frontmatter { delimiter: true }
        );
        assert_eq!(
            parsed.lines[1].kind(),
            LineKind::Frontmatter { delimiter: false }
        );
        assert_eq!(
            parsed.lines[5].kind(),
            LineKind::Frontmatter { delimiter: true }
        );
        assert_eq!(parsed.lines[6].kind(), LineKind::Heading { level: 1 });

        // HTML and plain-text export strip frontmatter cleanly.
        let html = markdown_to_html_body(md);
        assert!(!html.contains("title: LiteMark"), "{html}");
        assert!(html.contains("<h1>Hello</h1>"), "{html}");
        let plain = export_to_plaintext(md);
        assert!(!plain.contains("title: LiteMark"), "{plain}");
        assert!(plain.starts_with("Hello"), "{plain}");

        // Non-frontmatter `---` pairs remain horizontal rules.
        for not_fm in [
            "---\n# Heading\n---",
            "---\nPlain paragraph\n---",
            "---\n\n---",
            "---\n- bullet\n---",
            "---\ntitle: Unclosed\nbody: still open",
        ] {
            assert_eq!(detect_frontmatter(not_fm), None, "{not_fm:?}");
            let p = parse_document(not_fm);
            assert_eq!(p.lines[0].kind(), LineKind::HorizontalRule, "{not_fm:?}");
        }

        // Incremental edits opening, editing, and breaking frontmatter match full parse.
        let mut inc = parse_document(md);
        let close_pos = md.rfind("---").unwrap();
        let mut edited = md.to_string();
        edited.replace_range(close_pos..close_pos + 3, "--");
        inc.apply_edit(&edited, close_pos..close_pos + 3, 2);
        assert_eq!(inc, parse_document(&edited));
        assert_eq!(inc.lines[0].kind(), LineKind::HorizontalRule);

        // Restoring the closing `---` turns it back into frontmatter incrementally.
        let mut restored = edited.clone();
        restored.replace_range(close_pos..close_pos + 2, "---");
        inc.apply_edit(&restored, close_pos..close_pos + 2, 3);
        assert_eq!(inc, parse_document(&restored));
        assert_eq!(
            inc.lines[0].kind(),
            LineKind::Frontmatter { delimiter: true }
        );
    }

    #[test]
    fn code_span_padding_spaces_match_commonmark() {
        let md = "`` `foo` `` and ` a ` and `   `";
        let doc = parse_document(md);
        let l0 = doc.resolve_line(0, md);
        assert_eq!(l0.display_text(md), "`foo` and a and    ");
        let codes: Vec<&str> = l0
            .abs_styled_segments()
            .filter(|s| s.code)
            .map(|s| &md[s.source])
            .collect();
        assert_eq!(codes, vec!["`foo`", "a", "   "]);
    }

    #[test]
    fn underscore_synthesis_respects_non_intraword_rule() {
        let plain = "keep foo_bar_baz and a__b__c literal";
        let doc = parse_document(plain);
        let l0 = doc.resolve_line(0, plain);
        assert_eq!(l0.display_text(plain), plain);
        assert!(l0.styled_segments().is_empty());

        let styled = "**bold**_italic_ and ==_hi_==";
        let doc = parse_document(styled);
        let l0 = doc.resolve_line(0, styled);
        assert_eq!(l0.display_text(styled), "bolditalic and hi");
        let segs: Vec<(&str, bool, bool, bool)> = l0
            .abs_styled_segments()
            .map(|s| (&styled[s.source], s.bold, s.italic, s.highlight))
            .collect();
        assert_eq!(
            segs,
            vec![
                ("bold", true, false, false),
                ("italic", false, true, false),
                (" and ", false, false, false),
                ("hi", false, true, true),
            ]
        );
    }
}
