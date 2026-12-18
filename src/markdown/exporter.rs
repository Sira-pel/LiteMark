use crate::markdown::engine::{parse_export_events, parse_text_export_events};
use crate::markdown::image::{parse_image_line, size_suffix};
use pulldown_cmark::{html, CodeBlockKind, CowStr, Event, Tag, TagEnd};
use std::ops::Range;
use std::path::Path;

/// Largest local image embedded in an export.
pub(crate) const MAX_EMBED_BYTES: u64 = 8 * 1024 * 1024;
/// Most image data embedded in one export.
pub(crate) const MAX_EMBED_TOTAL: u64 = 25 * 1024 * 1024;

#[cfg(test)]
pub fn markdown_to_html_body(markdown: &str) -> String {
    markdown_to_html_body_in(markdown, None, None)
}

// SVG is left out: a data: SVG can run script if opened on its own.
fn image_mime(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        _ => None,
    }
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `data:` URI for a local image of the note, so an exported page keeps its
/// pictures wherever it is opened. None leaves the link as written.
///
/// Only files inside `scope` (the workspace folder, or the note's own folder
/// outside a workspace) are embedded (a link to
/// `/home/me/.ssh/key.png` is not copied into a page that gets shared), and
/// `budget` is what is left of the export's size allowance.
fn embedded_image(target: &str, base: &Path, scope: &Path, budget: &mut u64) -> Option<String> {
    use crate::markdown::image::{resolve_image_target, ImageTarget};
    let ImageTarget::Local(path) = resolve_image_target(target, Some(base)) else {
        return None;
    };
    let mime = image_mime(&path)?;
    let path = path.canonicalize().ok()?;
    if !path.starts_with(scope.canonicalize().ok()?) {
        return None;
    }
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_EMBED_BYTES || meta.len() > *budget {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    // The file may have grown since its size was read.
    if bytes.len() as u64 > *budget {
        return None;
    }
    *budget -= bytes.len() as u64;
    Some(format!("data:{mime};base64,{}", base64(&bytes)))
}

/// HTML for `markdown`; with `base_dir` (the note's folder), local images are
/// embedded in the page.
pub fn markdown_to_html_body_in(
    markdown: &str,
    base_dir: Option<&Path>,
    scope: Option<&Path>,
) -> String {
    let (body, events) = parse_export_events(markdown, true, true, true);
    let mut budget = MAX_EMBED_TOTAL;
    let events = fold_math_fences(body, events)
        .into_iter()
        .map(|(event, range)| match (event, base_dir) {
            (Event::InlineMath(tex), _) => (
                Event::InlineHtml(CowStr::from(formula_html(&tex, false))),
                range,
            ),
            (Event::DisplayMath(tex), _) => (
                Event::InlineHtml(CowStr::from(formula_html(&tex, true))),
                range,
            ),
            (
                Event::Start(Tag::Link {
                    link_type,
                    dest_url,
                    title,
                    id,
                }),
                _,
            ) if is_script_url(&dest_url) => (
                Event::Start(Tag::Link {
                    link_type,
                    dest_url: CowStr::Borrowed("#"),
                    title,
                    id,
                }),
                range,
            ),
            (
                Event::Start(Tag::Image {
                    link_type,
                    dest_url,
                    title,
                    id,
                }),
                Some(base),
            ) => {
                let scope = scope.unwrap_or(base);
                let dest_url = embedded_image(&dest_url, base, scope, &mut budget)
                    .map_or(dest_url, CowStr::from);
                (
                    Event::Start(Tag::Image {
                        link_type,
                        dest_url,
                        title,
                        id,
                    }),
                    range,
                )
            }
            (event, _) => (event, range),
        });
    let mut html_output = String::new();
    html::push_html(
        &mut html_output,
        with_code_colors(with_image_widths(body, events)).into_iter(),
    );
    html_output
}

/// Only explicitly closed math fences become display formulas. The parser
/// emits a CodeBlock end at EOF or the end of a container too.
fn fold_math_fences<'a>(
    body: &str,
    events: Vec<(Event<'a>, Range<usize>)>,
) -> Vec<(Event<'a>, Range<usize>)> {
    use crate::markdown::math::is_math_fence;
    let mut out: Vec<(Event<'a>, Range<usize>)> = Vec::with_capacity(events.len());
    let mut math_start = None;
    for (event, range) in events {
        match &event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) if is_math_fence(info) => {
                math_start = Some(out.len());
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some(start) = math_start.take() {
                    // A real closer is outside the code text. This also excludes
                    // short, mismatched or over-indented fences parsed as text.
                    let tail = match out.last() {
                        Some((Event::Text(_), last)) => &body[last.end..range.end],
                        _ => body[range.clone()]
                            .split_once('\n')
                            .map_or("", |(_, rest)| rest),
                    }
                    .trim_end();
                    // An empty block stays an empty code block, as in the
                    // editor, which draws no formula for it.
                    let blank = out[start..].iter().all(|(part, _)| match part {
                        Event::Text(text) => text.trim().is_empty(),
                        _ => true,
                    });
                    if !blank && (tail.ends_with("```") || tail.ends_with("~~~")) {
                        let mut tex = String::new();
                        for (part, _) in out.drain(start..) {
                            if let Event::Text(text) = part {
                                tex.push_str(&text);
                            }
                        }
                        let html = format!("{}\n", formula_html(&tex, true));
                        out.push((Event::Html(CowStr::from(html)), range));
                        continue;
                    }
                }
            }
            _ => {}
        }
        out.push((event, range));
    }
    out
}

/// Turns each fenced code block in a language LiteMark colours into the
/// same `<pre><code>` the parser writes, with a `<span class="hl-…">` around
/// each token. Other code blocks pass through as is.
fn with_code_colors(events: Vec<Event<'_>>) -> Vec<Event<'_>> {
    use crate::markdown::highlight::{colored_part, highlight_line, Lang, LineState};
    use pulldown_cmark::CodeBlockKind;
    let mut out = Vec::with_capacity(events.len());
    let mut events = events.into_iter();
    while let Some(event) = events.next() {
        let Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) = &event else {
            out.push(event);
            continue;
        };
        // The language word as `Lang::from_fence_info` reads it: `rust`
        // from `rust,ignore`, `rust\tx` or `{.rust}`.
        let word = info
            .trim()
            .trim_start_matches('{')
            .trim_start_matches('.')
            .split(|c: char| c.is_whitespace() || matches!(c, ',' | '{' | '}'))
            .next()
            .unwrap_or("");
        let Some(lang) = Lang::from_fence_info(info) else {
            out.push(event);
            continue;
        };
        let mut code = String::new();
        for inner in events.by_ref() {
            match inner {
                Event::Text(t) => code.push_str(&t),
                Event::End(TagEnd::CodeBlock) => break,
                _ => {}
            }
        }
        let mut html = String::with_capacity(code.len().saturating_mul(2) + 64);
        html.push_str("<pre><code class=\"language-");
        push_html_escaped(&mut html, word);
        html.push_str("\">");
        let mut state = LineState::START;
        let mut spans = Vec::new();
        for line in code.split_inclusive('\n') {
            let body = line.strip_suffix('\n').unwrap_or(line);
            spans.clear();
            // As in the editor: a long line's tail stays plain.
            state = highlight_line(lang, state, colored_part(body), &mut spans);
            let mut at = 0;
            for s in &spans {
                let (start, end) = (s.start as usize, s.end as usize);
                push_html_escaped(&mut html, &body[at..start]);
                html.push_str("<span class=\"");
                html.push_str(s.kind.css_class());
                html.push_str("\">");
                push_html_escaped(&mut html, &body[start..end]);
                html.push_str("</span>");
                at = end;
            }
            push_html_escaped(&mut html, &line[at..]);
        }
        html.push_str("</code></pre>\n");
        out.push(Event::Html(CowStr::from(html)));
    }
    out
}

/// A formula as an SVG picture sized in `em`, so it scales with the page's
/// text and needs no script or font. One that can't be drawn keeps its
/// source, in code style.
fn formula_html(tex: &str, display: bool) -> String {
    use crate::markdown::math::{renderer, MathMode};
    let (mode, class, delim) = if display {
        (MathMode::Display, "math math-display", "$$")
    } else {
        (MathMode::Inline, "math math-inline", "$")
    };
    let label = escape_html_text(tex.trim());
    let drawn = renderer().svg(tex, mode).ok().and_then(|svg| {
        // Same size as in the editor: a little larger than the text.
        const EM: f64 = 1.1;
        let open_end = svg.svg.find('>')?;
        let size_at = svg.svg[..open_end].find(" width=")?;
        Some(format!(
            "<span class=\"{class}\">{} width=\"{:.3}em\" height=\"{:.3}em\" style=\"vertical-align: {:.3}em\" role=\"img\" aria-label=\"{label}\"{}</span>",
            &svg.svg[..size_at],
            svg.width_em * EM,
            (svg.height_em + svg.depth_em) * EM,
            -svg.depth_em * EM,
            &svg.svg[open_end..],
        ))
    });
    drawn.unwrap_or_else(|| format!("<code class=\"math-error\">{delim}{label}{delim}</code>"))
}

/// CSS for the token classes of [`with_code_colors`], in the dark code
/// colours that suit the page's dark code blocks.
fn code_color_css() -> String {
    use crate::markdown::highlight::TokenKind;
    TokenKind::ALL
        .iter()
        .map(|kind| {
            format!(
                "    pre .{} {{ color: #{:06x}; }}\n",
                kind.css_class(),
                crate::theme::SYNTAX_DARK[kind.index()]
            )
        })
        .collect()
}

/// The width and height of the image written at `range` of `markdown`: the
/// same rule the editor uses, so `a\|200` (an escaped bar) has none.
pub(crate) fn written_size(markdown: &str, range: &Range<usize>) -> Option<(u32, Option<u32>)> {
    let image = parse_image_line(markdown.get(range.clone())?)?;
    Some((image.width?, image.height))
}

/// Turns each `![alt|200](src)` into an `<img>` with `width="200"`. The alt
/// text reaches the parser's events as text between the image's start and
/// end, so it is gathered here; images without a width pass through as is.
fn with_image_widths<'a>(
    markdown: &str,
    events: impl Iterator<Item = (Event<'a>, Range<usize>)>,
) -> Vec<Event<'a>> {
    let mut out: Vec<Event<'a>> = Vec::new();
    type Size = Option<(u32, Option<u32>)>;
    // One entry per image being read; images can nest in another's alt text.
    let mut open: Vec<(usize, String, Size)> = Vec::new();
    for (event, range) in events {
        if matches!(event, Event::Start(Tag::Image { .. })) {
            open.push((out.len(), String::new(), written_size(markdown, &range)));
        } else if let Some((_, alt, _)) = open.last_mut() {
            match &event {
                Event::Text(t) | Event::Code(t) => alt.push_str(t),
                Event::SoftBreak | Event::HardBreak => alt.push(' '),
                _ => {}
            }
        }
        if matches!(event, Event::End(TagEnd::Image)) {
            if let Some((at, alt, size)) = open.pop() {
                let suffix = size.map_or(String::new(), |(w, h)| size_suffix(Some(w), h));
                let plain = alt
                    .strip_suffix(suffix.as_str())
                    .unwrap_or(&alt)
                    .to_string();
                // The enclosing image's alt text includes this one's.
                if let Some((_, outer, _)) = open.last_mut() {
                    outer.push_str(&plain);
                }
                if let (
                    Some((width, height)),
                    Event::Start(Tag::Image {
                        dest_url, title, ..
                    }),
                ) = (size, &out[at])
                {
                    let mut tag = format!(
                        "<img src=\"{}\" alt=\"{}\"",
                        escape_img_src(dest_url),
                        escape_html_text(&plain)
                    );
                    if !title.is_empty() {
                        tag.push_str(&format!(" title=\"{}\"", escape_html_text(title)));
                    }
                    match height {
                        // Both sizes stretch the picture; the ratio holds when the
                        // page is narrower than the width.
                        Some(height) => tag.push_str(&format!(
                            " width=\"{width}\" height=\"{height}\" style=\"height: auto; aspect-ratio: {width} / {height}\" />"
                        )),
                        None => tag.push_str(&format!(" width=\"{width}\" />")),
                    }
                    out.truncate(at);
                    out.push(Event::Html(CowStr::from(tag)));
                    continue;
                }
            }
        }
        out.push(event);
    }
    out
}

/// An image URL for an HTML attribute. `data:` URIs pass through; anything
/// else is percent-encoded the way the parser's own `<img>` output is, so a
/// path with spaces or quotes stays one valid URL.
fn escape_img_src(url: &str) -> String {
    if url.starts_with("data:") {
        return escape_html_text(url);
    }
    let mut out = String::with_capacity(url.len());
    for b in url.bytes() {
        match b {
            b'&' => out.push_str("&amp;"),
            b'\'' => out.push_str("&#x27;"),
            b'a'..=b'z'
            | b'A'..=b'Z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'~'
            | b':'
            | b'/'
            | b'?'
            | b'#'
            | b'@'
            | b'!'
            | b'$'
            | b'('
            | b')'
            | b'*'
            | b'+'
            | b','
            | b';'
            | b'='
            | b'%'
            | b'['
            | b']' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A link target that runs code or opens inline content when clicked in a
/// browser: `javascript:`, `vbscript:` or `data:`. Browsers drop leading
/// spaces and control characters and every tab and newline before reading
/// the scheme, so `" java\tscript:"` counts too.
fn is_script_url(url: &str) -> bool {
    let cleaned: String = url
        .trim_start_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .take(16)
        .collect();
    let Some((scheme, _)) = cleaned.split_once(':') else {
        return false;
    };
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "javascript" | "vbscript" | "data"
    )
}

/// Content-Security-Policy of an exported page. A note can hold raw HTML,
/// and an exported page is opened in a browser or published: scripts,
/// plugins, form posts and a moved `<base>` stay off whatever the note says.
/// Pictures, styles, fonts and embeds still load.
const EXPORT_CSP: &str =
    "script-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";

/// File stem with one extension removed. `a.txt` becomes `a`, not `a.txt`.
pub fn export_stem(title: &str) -> &str {
    match title.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && !ext.contains('/') => stem,
        _ => title,
    }
}

fn push_html_escaped(out: &mut String, text: &str) {
    let bytes = text.as_bytes();
    let mut start = 0;
    while start < bytes.len() {
        let rest = &bytes[start..];
        let next = match memchr::memchr3(b'&', b'<', b'>', rest) {
            Some(a) => Some(memchr::memchr(b'"', &rest[..a]).unwrap_or(a)),
            None => memchr::memchr(b'"', rest),
        };
        let Some(rel) = next else {
            out.push_str(&text[start..]);
            return;
        };
        if rel > 0 {
            out.push_str(&text[start..start + rel]);
        }
        let esc = match bytes[start + rel] {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            _ => "&quot;",
        };
        out.push_str(esc);
        start += rel + 1;
    }
}

pub fn escape_html_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    push_html_escaped(&mut out, text);
    out
}

#[cfg(test)]
pub fn export_to_html(title: &str, markdown: &str) -> String {
    export_to_html_in(title, markdown, None, None)
}

pub fn export_to_html_in(
    title: &str,
    markdown: &str,
    base_dir: Option<&Path>,
    scope: Option<&Path>,
) -> String {
    let body_html = markdown_to_html_body_in(markdown, base_dir, scope);
    let title = escape_html_text(title);
    let code_css = code_color_css();
    format!(
        r#"<!DOCTYPE html>
<html>
<head>
  <meta charset="utf-8">
  <meta http-equiv="Content-Security-Policy" content="{EXPORT_CSP}">
  <title>{title}</title>
  <style>
    body {{
      font-family: 'Ubuntu', -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
      line-height: 1.6;
      max-width: 800px;
      margin: 40px auto;
      padding: 0 20px;
      color: #222;
    }}
    h1, h2, h3 {{ color: #111; }}
    code {{ background: #f4f4f4; padding: 2px 5px; border-radius: 4px; font-family: 'Ubuntu Mono', monospace; }}
    mark {{ background: #fef08a; color: inherit; padding: 0 2px; border-radius: 2px; }}
    pre {{ background: #282c34; color: #abb2bf; padding: 16px; border-radius: 6px; overflow-x: auto; }}
    pre code {{ background: none; padding: 0; color: inherit; }}
{code_css}    blockquote {{ border-left: 4px solid #888; padding-left: 14px; color: #555; margin: 16px 0; }}
    table {{ border-collapse: collapse; width: 100%; margin: 16px 0; }}
    th, td {{ border: 1px solid #ddd; padding: 8px 12px; text-align: left; }}
    th {{ background: #f8f8f8; font-weight: 600; }}
    img {{ max-width: 100%; height: auto; }}
    .math-display {{ display: block; text-align: center; margin: 0.6em 0; overflow-x: auto; }}
    ul.contains-task-list {{ list-style-type: none; padding-left: 0; }}
    li.task-list-item {{ display: flex; align-items: center; gap: 8px; }}
  </style>
</head>
<body>
  {body_html}
</body>
</html>"#
    )
}

/// Build an export body. `title` is the document title and `markdown` is the source.
pub fn render_export(
    kind: &str,
    title: &str,
    markdown: &str,
    base_dir: Option<&Path>,
    scope: Option<&Path>,
) -> Result<String, String> {
    match kind {
        "html" => Ok(export_to_html_in(title, markdown, base_dir, scope)),
        "md" | "markdown" => Ok(markdown.to_string()),
        "txt" | "text" => Ok(export_to_plaintext(markdown)),
        other => Err(format!("Unsupported export format: {other}")),
    }
}

pub fn export_to_plaintext(markdown: &str) -> String {
    let (markdown, parser) = parse_text_export_events(markdown, false, false);
    let mut text_output = String::new();
    let mut list_stack: Vec<Option<u64>> = Vec::new();
    let mut first_cell_in_row = false;
    // One entry per image being read: its alt text so far and the `|200` to
    // cut from it once the image ends.
    let mut images: Vec<(String, Option<String>)> = Vec::new();

    for (event, range) in parser {
        match event {
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Image { .. }) => {
                let suffix = written_size(markdown, &range).map(|(w, h)| size_suffix(Some(w), h));
                images.push((String::new(), suffix));
            }
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::Image) => {
                if let Some((alt, suffix)) = images.pop() {
                    let text = suffix
                        .as_deref()
                        .and_then(|suffix| alt.strip_suffix(suffix))
                        .unwrap_or(&alt);
                    match images.last_mut() {
                        Some((outer, _)) => outer.push_str(text),
                        None => text_output.push_str(text),
                    }
                }
            }
            pulldown_cmark::Event::Text(t) | pulldown_cmark::Event::Code(t)
                if !images.is_empty() =>
            {
                if let Some((alt, _)) = images.last_mut() {
                    alt.push_str(&t);
                }
            }
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::List(start)) => {
                if !list_stack.is_empty() && !text_output.ends_with('\n') {
                    text_output.push('\n');
                }
                list_stack.push(start);
            }
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::List(_)) => {
                list_stack.pop();
                if list_stack.is_empty() && !text_output.ends_with("\n\n") {
                    text_output.push('\n');
                }
            }
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Item) => {
                let depth = list_stack.len().saturating_sub(1);
                for _ in 0..depth {
                    text_output.push_str("  ");
                }
                match list_stack.last_mut() {
                    Some(Some(next)) => {
                        text_output.push_str(&format!("{next}. "));
                        *next += 1;
                    }
                    _ => text_output.push_str("- "),
                }
            }
            pulldown_cmark::Event::TaskListMarker(checked) => {
                text_output.push_str(if checked { "[x] " } else { "[ ] " });
            }
            pulldown_cmark::Event::Start(
                pulldown_cmark::Tag::TableHead | pulldown_cmark::Tag::TableRow,
            ) => {
                first_cell_in_row = true;
            }
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::TableCell) => {
                if !first_cell_in_row {
                    text_output.push('\t');
                }
                first_cell_in_row = false;
            }
            pulldown_cmark::Event::End(
                pulldown_cmark::TagEnd::TableHead | pulldown_cmark::TagEnd::TableRow,
            ) => {
                text_output.push('\n');
            }
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::Table) => {
                text_output.push('\n');
            }
            pulldown_cmark::Event::Text(t) => text_output.push_str(&t),
            pulldown_cmark::Event::Code(c) => text_output.push_str(&c),
            pulldown_cmark::Event::SoftBreak | pulldown_cmark::Event::HardBreak => {
                text_output.push('\n')
            }
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::Paragraph) => {
                text_output.push_str("\n\n")
            }
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::Heading(_)) => {
                text_output.push_str("\n\n")
            }
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::Item) => {
                if !text_output.ends_with('\n') {
                    text_output.push('\n');
                }
            }
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::BlockQuote(_)) => {
                text_output.push('\n')
            }
            _ => {}
        }
    }

    text_output.trim().to_string()
}

#[cfg(test)]
pub fn format_markdown_table(headers: &[String], rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    out.push_str("| ");
    out.push_str(&headers.join(" | "));
    out.push_str(" |\n| ");
    let separators = vec![":---"; headers.len()];
    out.push_str(&separators.join(" | "));
    out.push_str(" |\n");
    for row in rows {
        out.push_str("| ");
        let cells: Vec<String> = (0..headers.len())
            .map(|i| row.get(i).cloned().unwrap_or_default())
            .collect();
        out.push_str(&cells.join(" | "));
        out.push_str(" |\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_export_to_html() {
        let md = "# LiteMark Test\n\nThis is **bold** and *italic*.";
        let html = export_to_html("Test Document", md);
        assert!(html.contains("<title>Test Document</title>"));
        assert!(html.contains("<h1>LiteMark Test</h1>"));
        assert!(html.contains("<strong>bold</strong>"));
        assert!(html.contains("<em>italic</em>"));
        assert!(html.contains("font-family: 'Ubuntu'"));
    }

    #[test]
    fn test_export_to_plaintext() {
        let md = "# Header 1\n\nParagraph text with **bold**.";
        let plain = export_to_plaintext(md);
        assert!(plain.contains("Header 1"));
        assert!(plain.contains("Paragraph text with bold."));
        assert!(!plain.contains("<h1>"));
        assert!(!plain.contains("**"));
    }

    #[test]
    fn plaintext_exports_visible_html_block_text() {
        let markdown = "before\n\n<div>Visible &amp; <em>nested</em><br>next line<!-- hidden -->\n<script>internal()</script><style>private</style></div>\n\nafter";
        assert_eq!(
            export_to_plaintext(markdown).trim_end(),
            "before\n\nVisible & nested\nnext line\n\nafter"
        );
    }

    #[test]
    fn export_html_names_only_the_language_word() {
        for info in ["rust,ignore", "rust\tx", "{.rust}"] {
            let html = export_to_html("t", &format!("```{info}\nfn a() {{}}\n```"));
            assert!(
                html.contains("<code class=\"language-rust\">"),
                "{info:?}: {html}"
            );
        }
    }

    #[test]
    fn export_html_colours_known_code_languages() {
        let html = export_to_html(
            "t",
            "```rust\nfn a() -> Vec<u8> { \"<b>\" }\n```\n\n```text\nfn b\n```",
        );
        assert!(html.contains("<pre><code class=\"language-rust\"><span class=\"hl-kw\">fn</span> <span class=\"hl-fn\">a</span>"), "{html}");
        assert!(
            html.contains("<span class=\"hl-str\">&quot;&lt;b&gt;&quot;</span>"),
            "{html}"
        );
        assert!(
            html.contains("<pre><code class=\"language-text\">fn b\n</code></pre>"),
            "{html}"
        );
        assert!(html.contains("pre .hl-kw { color: #c586c0; }"), "{html}");
    }

    #[test]
    fn export_html_uses_title_then_markdown() {
        let html = render_export("html", "Page Title", "# Body Heading", None, None).unwrap();
        assert!(html.contains("<title>Page Title</title>"));
        assert!(html.contains("<h1>Body Heading</h1>"));
        assert!(!html.contains("<title># Body Heading</title>"));
        assert!(!html.contains("<h1>Page Title</h1>"));

        let escaped = export_to_html(r#"a<b>&"quoted""#, "x");
        assert!(escaped.contains("<title>a&lt;b&gt;&amp;&quot;quoted&quot;</title>"));
        assert!(!escaped.contains("<title>a<b>"));
        assert_eq!(export_stem("a.txt"), "a");
        assert_eq!(export_stem("notes.md"), "notes");
        assert_eq!(export_stem("README"), "README");

        let markdown = render_export("md", "Page Title", "# Body Heading", None, None).unwrap();
        assert_eq!(markdown, "# Body Heading");
        let text = render_export("txt", "Page Title", "# Body Heading", None, None).unwrap();
        assert!(text.contains("Body Heading"));
        assert!(!text.contains('#'));
    }

    #[test]
    fn exported_page_blocks_scripts_from_raw_html() {
        let html = export_to_html(
            "t",
            "<script>alert(1)</script>\n\n<img src=x onerror=alert(2)>",
        );
        let head = &html[..html.find("<body>").expect("body")];
        assert!(head.contains(
            r#"<meta http-equiv="Content-Security-Policy" content="script-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'">"#
        ));
        // The policy comes before anything the note wrote.
        assert!(html.find("Content-Security-Policy") < html.find("<script>"));
    }

    #[test]
    fn script_link_targets_are_not_exported() {
        for target in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "<java\tscript:alert(1)>",
            "< javascript:alert(1)>",
            "javascript&#58;alert(1)",
            "vbscript:msgbox(1)",
            "data:text/html;base64,PHNjcmlwdD4=",
        ] {
            let html = markdown_to_html_body(&format!("[click]({target})"));
            assert!(
                !html.to_ascii_lowercase().contains("script:"),
                "{target}: {html}"
            );
            assert!(!html.contains("data:"), "{target}: {html}");
        }
        for (target, href) in [
            ("https://example.com/a", "https://example.com/a"),
            ("mailto:a@example.com", "mailto:a@example.com"),
            ("other.md#part", "other.md#part"),
            ("#heading", "#heading"),
            ("notes/javascript-tips.md", "notes/javascript-tips.md"),
        ] {
            let html = markdown_to_html_body(&format!("[x]({target})"));
            assert!(
                html.contains(&format!("href=\"{href}\"")),
                "{target}: {html}"
            );
        }
    }

    #[test]
    fn test_export_to_html_pre_code_inherits_dark_background() {
        let html = export_to_html("Code", "```rust\nlet x = 1;\n```");
        assert!(html.contains("pre code { background: none; padding: 0; color: inherit; }"));
        assert!(html.contains("<pre><code class=\"language-rust\">"));
    }

    #[test]
    fn test_export_to_plaintext_tables_lists_and_tasks() {
        let md = "\
| A | B |
| --- | --- |
| 1 | 2 |

- bullet one
- bullet two
  - nested bullet

3. third
4. fourth

- [ ] todo
- [x] done
";
        let plain = export_to_plaintext(md);
        assert_eq!(
            plain,
            "A\tB\n1\t2\n\n- bullet one\n- bullet two\n  - nested bullet\n\n3. third\n4. fourth\n\n- [ ] todo\n- [x] done"
        );
    }

    #[test]
    fn test_format_markdown_table() {
        let headers = vec!["A".to_string(), "B".to_string()];
        let rows = vec![vec!["1".to_string(), "2".to_string()]];
        let out = format_markdown_table(&headers, &rows);
        assert_eq!(out, "| A | B |\n| :--- | :--- |\n| 1 | 2 |\n");
    }

    #[test]
    fn html_export_writes_a_width_and_height_and_text_export_drops_them() {
        let md = "![cat|200x100](c.png)\n\nafter";
        let html = markdown_to_html_body_in(md, None, None);
        assert!(
            html.contains(
                r#"<img src="c.png" alt="cat" width="200" height="100" style="height: auto; aspect-ratio: 200 / 100" />"#
            ),
            "{html}"
        );
        let text = export_to_plaintext(md);
        assert!(
            text.contains("cat") && !text.contains('|') && !text.contains("200"),
            "{text}"
        );
    }

    #[test]
    fn html_export_writes_the_image_width() {
        let html = markdown_to_html_body_in(
            "![a \"cat\"|200](c.png \"T\")

![plain](p.png)

![a|b](q.png)

![e\\|200](r.png)",
            None,
            None,
        );
        assert!(
            html.contains(r#"<img src="r.png" alt="e|200" />"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<img src="c.png" alt="a &quot;cat&quot;" title="T" width="200" />"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<img src="p.png" alt="plain" />"#),
            "{html}"
        );
        assert!(html.contains(r#"<img src="q.png" alt="a|b" />"#), "{html}");
    }

    #[test]
    fn a_sized_image_is_still_embedded() {
        let dir = std::env::temp_dir().join(format!("litemark-export-w-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("assets/a b.png"), b"abcd").unwrap();
        let html = markdown_to_html_body_in("![x|50](<assets/a b.png>)", Some(&dir), None);
        assert!(
            html.contains("src=\"data:image/png;base64,YWJjZA==\""),
            "{html}"
        );
        assert!(html.contains("width=\"50\""), "{html}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn text_export_drops_the_width_from_the_alt() {
        assert_eq!(export_to_plaintext("![cat|200](c.png)"), "cat");
        assert_eq!(export_to_plaintext("![a|b](c.png)"), "a|b");
    }

    #[test]
    fn html_export_embeds_local_images() {
        let dir = std::env::temp_dir().join(format!("litemark-export-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("assets/a b.png"), b"abcd").unwrap();
        let md = "![x](<assets/a b.png>)\n\n![y](missing.png)\n\n![z](https://e.x/a.png)";
        let html = markdown_to_html_body_in(md, Some(&dir), None);
        assert!(
            html.contains("src=\"data:image/png;base64,YWJjZA==\""),
            "{html}"
        );
        assert!(html.contains("src=\"missing.png\""));
        assert!(html.contains("src=\"https://e.x/a.png\""));
        assert!(markdown_to_html_body("![x](a.png)").contains("src=\"a.png\""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn html_export_embeds_only_images_in_the_notes_folder() {
        let root =
            std::env::temp_dir().join(format!("litemark-export-scope-{}", std::process::id()));
        let note = root.join("note");
        std::fs::create_dir_all(note.join("assets")).unwrap();
        std::fs::write(root.join("secret.png"), b"s").unwrap();
        std::fs::write(note.join("assets/a.png"), b"a").unwrap();
        let outside = root.join("secret.png");
        let md = format!(
            "![a](assets/a.png)\n\n![b](../secret.png)\n\n![c](<{}>)",
            outside.display()
        );
        let html = markdown_to_html_body_in(&md, Some(&note), None);
        assert_eq!(html.matches("data:image/png").count(), 1, "{html}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn html_export_embeds_images_from_a_sibling_folder_inside_the_workspace() {
        let root = std::env::temp_dir().join(format!("litemark-export-ws-{}", std::process::id()));
        let note = root.join("note");
        std::fs::create_dir_all(&note).unwrap();
        std::fs::create_dir_all(root.join("shared")).unwrap();
        std::fs::write(root.join("shared/a.png"), b"a").unwrap();
        let md = "![a](../shared/a.png)";
        assert!(!markdown_to_html_body_in(md, Some(&note), None).contains("data:"));
        assert!(markdown_to_html_body_in(md, Some(&note), Some(&root)).contains("data:image/png"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sized_image_src_is_percent_encoded() {
        let html = markdown_to_html_body_in("![a|100](<my pic \"x\".png>)", None, None);
        assert!(html.contains(r#"src="my%20pic%20%22x%22.png""#), "{html}");
        assert!(html.contains(r#"width="100""#), "{html}");
    }

    #[test]
    fn nested_sized_image_alt_excludes_inner_width() {
        let html = markdown_to_html_body_in("![a ![b|50](in.png) c|200](out.png)", None, None);
        assert!(
            html.contains(r#"<img src="out.png" alt="a b c" width="200" />"#),
            "{html}"
        );
    }

    #[test]
    fn html_export_makes_images_responsive() {
        assert!(export_to_html("t", "x").contains("img { max-width: 100%; height: auto; }"));
    }

    #[test]
    fn plaintext_export_keeps_inline_code_in_a_caption_in_order() {
        let text = export_to_plaintext("before ![a `b` c](x.png) after");
        assert_eq!(text.trim(), "before a b c after");
    }

    #[test]
    fn plaintext_export_strips_the_width_once_from_split_alt_text() {
        assert_eq!(export_to_plaintext("![a *b*|200](c.png)").trim(), "a b");
        assert_eq!(export_to_plaintext("![x|y|200](c.png)").trim(), "x|y");
    }

    #[test]
    fn export_highlight_to_html_and_plaintext() {
        let md =
            "Normal ==marked==, ==**bold**==, **==inner==**, `==code==`, a == b == c, \\==esc==";
        let html = export_to_html("Highlight", md);
        assert!(html.contains("mark { background: #fef08a;"), "{html}");
        assert!(html.contains("<mark>marked</mark>"), "{html}");
        assert!(
            html.contains("<mark><strong>bold</strong></mark>"),
            "{html}"
        );
        assert!(
            html.contains("<strong><mark>inner</mark></strong>"),
            "{html}"
        );
        assert!(html.contains("<code>==code==</code>"), "{html}");
        assert!(html.contains("a == b == c"), "{html}");
        assert!(html.contains("==esc=="), "{html}");

        // `==` inside a word is code-like text, not a highlight.
        let code_like = "if x==1 and y==2 then, a==b";
        let html = markdown_to_html_body(code_like);
        assert!(!html.contains("<mark>"), "{html}");
        assert_eq!(export_to_plaintext(code_like), code_like);
        // ...while a highlight next to punctuation still works.
        assert!(markdown_to_html_body("see (==ok==).").contains("<mark>ok</mark>"));

        let fenced = "```\n==not marked==\n```";
        assert!(!markdown_to_html_body(fenced).contains("<mark>"));

        let plain = export_to_plaintext(md);
        assert_eq!(
            plain,
            "Normal marked, bold, inner, ==code==, a == b == c, ==esc=="
        );
    }

    #[test]
    fn html_export_draws_formulas_as_svg() {
        let html = markdown_to_html_body("Area $\\pi r^2$ here.\n\n$$\\frac{a}{b}$$\n");
        assert!(
            html.contains("<span class=\"math math-inline\"><svg "),
            "{html}"
        );
        assert!(
            html.contains("<span class=\"math math-display\"><svg "),
            "{html}"
        );
        assert!(html.contains("aria-label=\"\\pi r^2\""), "{html}");
        assert!(!html.contains("<text"), "glyphs are paths: {html}");
        assert!(html.contains("em\" height="), "{html}");
    }

    #[test]
    fn html_export_keeps_a_broken_formula_as_code() {
        let html = markdown_to_html_body("Bad $\\frac{a}$ and $x<y$\n");
        assert!(
            html.contains("<code class=\"math-error\">$\\frac{a}$</code>"),
            "{html}"
        );
        assert!(html.contains("aria-label=\"x&lt;y\""), "{html}");
        assert!(!html.contains("x<y"), "source is escaped: {html}");
    }

    #[test]
    fn html_export_keeps_a_formula_over_a_line_break_as_text_like_the_editor() {
        for md in [
            "Price $a +\nb$ total\n",
            "Bad $\\frac{a}\nb$ here\n",
            "> quote $a\n> b$ end\n",
        ] {
            let html = markdown_to_html_body(md);
            assert!(!html.contains("class=\"math"), "{md:?} became math: {html}");
            assert!(html.contains('$'), "{md:?} lost its dollars: {html}");
        }
        let html = markdown_to_html_body("> quote $a\n> b$ end\n");
        assert!(
            html.contains("$a\nb$"),
            "the quote marker stays out: {html}"
        );
    }

    #[test]
    fn html_export_follows_the_dollar_rules() {
        let html = markdown_to_html_body("It costs $5 and $10, or $x$5 each.\n");
        assert!(!html.contains("<svg"), "{html}");
        assert!(html.contains("$5 and $10, or $x$5 each."), "{html}");
    }

    #[test]
    fn html_export_draws_math_code_blocks() {
        let html = markdown_to_html_body("Before\n\n```math\n\\int_0^1 x\\,dx\n```\n\nAfter\n");
        assert!(
            html.contains("<span class=\"math math-display\"><svg"),
            "{html}"
        );
        assert!(!html.contains("<pre"), "{html}");
        assert!(html.contains("<p>After</p>"), "{html}");
        // Other code blocks stay code.
        let code = markdown_to_html_body("```rust\nlet x = 1;\n```\n");
        assert!(code.contains("<pre"), "{code}");
        // A broken one keeps its source.
        let bad = markdown_to_html_body("```math\n\\frac{a}\n```\n");
        assert!(bad.contains("math-error"), "{bad}");
    }

    #[test]
    fn html_code_colours_stop_at_the_editors_line_cap() {
        let long = format!("let s = 1; {} \"open", "x".repeat(17_000));
        let html = markdown_to_html_body(&format!("```rust\n{long}\nlet y = 1;\n```\n"));
        let tail = &html[html.rfind("let").unwrap() - 30..];
        assert!(
            tail.contains("<span class=\"hl-kw\">let</span>"),
            "the line after a long one is code, as in the editor: {tail}"
        );
    }

    #[test]
    fn html_keeps_an_empty_math_block_as_an_empty_code_block() {
        for md in [
            "```math\n```\n",
            "```math\n   \n\n```\n",
            "~~~math\n\t\n~~~\n",
        ] {
            let html = markdown_to_html_body(md);
            assert!(!html.contains("math-error"), "{md:?}: {html}");
            assert!(!html.contains("class=\"math"), "{md:?}: {html}");
            assert!(
                html.contains("<pre><code class=\"language-math\">"),
                "{md:?}: {html}"
            );
        }
    }

    #[test]
    fn html_requires_a_closing_math_fence() {
        for text in [
            "```math",
            "```math\nx^2",
            "```math\nx^2\n",
            "````math\nx^2\n```",
            "```math\nx^2\n    ```",
            "~~~math\nx^2\n```",
            "> ```math\n> x^2\n\nafter",
        ] {
            let html = markdown_to_html_body(text);
            assert!(
                html.contains("<pre><code class=\"language-math\">"),
                "{text:?}: {html}"
            );
            assert!(!html.contains("<svg"), "{html}");
        }
        for text in [
            "```math\nx^2\n```",
            "~~~math\r\nx^2\r\n~~~~  \r\n",
            "> ```math\n> x^2\n> ```",
        ] {
            let html = markdown_to_html_body(text);
            assert!(html.contains("<svg"), "{text:?}: {html}");
        }
    }

    #[test]
    fn text_exports_keep_formula_source() {
        let plain = export_to_plaintext("Area $\\pi r^2$ here.");
        assert!(plain.contains("$\\pi r^2$"), "{plain}");
        for text in ["See $a*b*c$", "$$x==y==z$$", r"$a\*b$", "$x_{i} + y_{i}$"] {
            assert_eq!(export_to_plaintext(text).trim(), text);
        }
        assert_eq!(export_to_plaintext("*See* $a*b*c$").trim(), "See $a*b*c$");
        // A formula over lines in a quote leaves its `> ` markers out.
        let plain = export_to_plaintext("> $$\n> x^2\n> $$\n");
        assert!(!plain.contains("\n>"), "{plain:?}");
        assert!(plain.contains("x^2"), "{plain:?}");
    }

    #[test]
    fn highlights_around_formulas_close() {
        for text in ["==$x$==", "==foo $x$==", "==$x$ foo=="] {
            let html = markdown_to_html_body(text);
            assert!(html.contains("<mark>"), "{text:?}: {html}");
            assert!(!html.contains("=="), "{text:?}: {html}");
        }
    }
}
