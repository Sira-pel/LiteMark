//! Intermediate block/inline document model for PDF export.
//!
//! Built from Markdown (via `pulldown-cmark` + LiteMark's `==highlight==`,
//! `<u>` underline, and `![alt|WxH]` image-sizing rules), plain text, or code.

use crate::markdown::engine::parse_text_export_events;
use crate::markdown::exporter::{written_size, MAX_EMBED_BYTES, MAX_EMBED_TOTAL};
use crate::markdown::image::{resolve_image_target, size_suffix, ImageTarget};
use crate::model::FileType;
use crate::services::fs_service::read_regular;
use crate::services::link_policy::openable_link;
use krilla::image::Image as KrillaImage;
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Tag, TagEnd};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Largest single image dimension (width or height) allowed for PDF embedding.
pub(crate) const MAX_EMBED_IMAGE_DIM: u32 = 8_192;
/// Largest total pixel count allowed for PDF embedding (~32 MP).
pub(crate) const MAX_EMBED_IMAGE_PIXELS: u64 = 32_000_000;
/// Maximum allocation the fallback image decoder may make while decoding one image.
const MAX_DECODE_ALLOC_BYTES: u64 = 160 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinkTarget {
    Uri(Arc<str>),
    InternalHeading(Arc<str>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InlineStyle {
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) underline: bool,
    pub(crate) strikethrough: bool,
    pub(crate) highlight: bool,
    pub(crate) code: bool,
    pub(crate) link: Option<LinkTarget>,
}

#[derive(Debug, Clone)]
pub(crate) struct InlineSpan {
    pub(crate) text: String,
    pub(crate) style: InlineStyle,
    /// When set, renders this embedded picture inline instead of `text`
    /// (`text` holds the alt text for heading outlines and accessibility).
    pub(crate) image: Option<Box<PdfImage>>,
}

impl InlineSpan {
    pub(crate) fn text(text: impl Into<String>, style: InlineStyle) -> Self {
        Self {
            text: text.into(),
            style,
            image: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TableAlign {
    Left,
    Center,
    Right,
}

impl From<Alignment> for TableAlign {
    fn from(value: Alignment) -> Self {
        match value {
            Alignment::Center => Self::Center,
            Alignment::Right => Self::Right,
            Alignment::None | Alignment::Left => Self::Left,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum PdfImageSource {
    Embedded {
        image: KrillaImage,
        pixel_width: u32,
        pixel_height: u32,
    },
    Placeholder {
        remote_uri: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct PdfImage {
    pub(crate) alt: String,
    pub(crate) requested_width: Option<u32>,
    pub(crate) requested_height: Option<u32>,
    pub(crate) source: PdfImageSource,
}

#[derive(Debug, Clone)]
pub(crate) struct ListItem {
    pub(crate) task: Option<bool>,
    pub(crate) blocks: Vec<PdfBlock>,
}

#[derive(Debug, Clone)]
pub(crate) struct FootnoteEntry {
    pub(crate) label: String,
    pub(crate) blocks: Vec<PdfBlock>,
}

#[derive(Debug, Clone)]
pub(crate) enum PdfBlock {
    Heading {
        level: u8,
        spans: Vec<InlineSpan>,
        plain_text: String,
        slug: String,
    },
    Paragraph(Vec<InlineSpan>),
    CodeBlock {
        lang: Option<String>,
        code: String,
    },
    /// Monospace full-width code document (for `FileType::Code` tabs).
    PlainCodeLines(Vec<String>),
    BlockQuote(Vec<PdfBlock>),
    List {
        ordered_start: Option<u64>,
        items: Vec<ListItem>,
    },
    Table {
        alignments: Vec<TableAlign>,
        header: Vec<Vec<InlineSpan>>,
        rows: Vec<Vec<Vec<InlineSpan>>>,
    },
    Image(PdfImage),
    HorizontalRule,
    FootnoteSection(Vec<FootnoteEntry>),
}

#[derive(Debug, Clone)]
pub(crate) struct PdfDocumentModel {
    pub(crate) blocks: Vec<PdfBlock>,
}

/// Convert `content` into a [`PdfDocumentModel`] according to `file_type`.
pub(crate) fn build_document_model(
    content: &str,
    file_type: FileType,
    base_dir: Option<&Path>,
    scope: Option<&Path>,
) -> PdfDocumentModel {
    match file_type {
        FileType::Code => build_code_model(content),
        FileType::PlainText | FileType::Pdf => build_plaintext_model(content),
        FileType::Markdown => build_markdown_model(content, base_dir, scope),
    }
}

#[inline]
fn expand_tabs_owned(line: &str) -> String {
    if memchr::memchr(b'\t', line.as_bytes()).is_some() {
        line.replace('\t', "    ")
    } else {
        line.to_owned()
    }
}

fn build_code_model(content: &str) -> PdfDocumentModel {
    let lines: Vec<String> = content
        .split('\n')
        .map(|line| expand_tabs_owned(line.strip_suffix('\r').unwrap_or(line)))
        .collect();
    PdfDocumentModel {
        blocks: vec![PdfBlock::PlainCodeLines(lines)],
    }
}

fn build_plaintext_model(content: &str) -> PdfDocumentModel {
    let bytes = content.as_bytes();
    let mut blocks = Vec::new();
    let mut current: Vec<InlineSpan> = Vec::new();
    let mut pos = 0usize;

    loop {
        let (line, next) = match memchr::memchr2(b'\n', b'\r', &bytes[pos..]) {
            Some(rel) => {
                let end = pos + rel;
                let next = if bytes[end] == b'\r' && bytes.get(end + 1) == Some(&b'\n') {
                    end + 2
                } else {
                    end + 1
                };
                (&content[pos..end], Some(next))
            }
            None => (&content[pos..], None),
        };
        if line.trim().is_empty() {
            if !current.is_empty() {
                blocks.push(PdfBlock::Paragraph(std::mem::take(&mut current)));
            }
        } else {
            if !current.is_empty() {
                current.push(InlineSpan::text("\n", InlineStyle::default()));
            }
            current.push(InlineSpan::text(
                expand_tabs_owned(line),
                InlineStyle::default(),
            ));
        }
        match next {
            Some(n) => pos = n,
            None => break,
        }
    }
    if !current.is_empty() {
        blocks.push(PdfBlock::Paragraph(current));
    }
    PdfDocumentModel { blocks }
}

/// GitHub-style heading slug for internal `#heading` anchor links.
pub(crate) fn heading_slug(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.trim().chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '-' {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        } else if ch.is_whitespace() {
            out.push('-');
        }
    }
    out
}

fn classify_link(dest_url: &str) -> Option<LinkTarget> {
    let trimmed = dest_url.trim();
    if let Some(fragment) = trimmed.strip_prefix('#') {
        let slug = heading_slug(fragment);
        return (!slug.is_empty()).then(|| LinkTarget::InternalHeading(Arc::from(slug)));
    }
    openable_link(trimmed).map(|u| LinkTarget::Uri(Arc::from(u)))
}

enum Container {
    Root(Vec<PdfBlock>),
    BlockQuote(Vec<PdfBlock>),
    List {
        ordered_start: Option<u64>,
        items: Vec<ListItem>,
    },
    ListItem {
        task: Option<bool>,
        blocks: Vec<PdfBlock>,
    },
    Footnote {
        label: String,
        blocks: Vec<PdfBlock>,
    },
}

impl Container {
    fn push_block(&mut self, block: PdfBlock) {
        match self {
            Container::Root(b)
            | Container::BlockQuote(b)
            | Container::ListItem { blocks: b, .. }
            | Container::Footnote { blocks: b, .. } => b.push(block),
            Container::List { items, .. } => {
                if let Some(last) = items.last_mut() {
                    last.blocks.push(block);
                }
            }
        }
    }
}

/// Deepest quote and list nesting kept in the PDF. The layout and the drop of
/// the block tree recurse once per level, so without a limit a line of a few
/// thousand `>` overflows the stack. Deeper text is kept, at this level.
const MAX_CONTAINER_DEPTH: usize = 64;

struct ActiveImage {
    dest_url: String,
    size: Option<(u32, Option<u32>)>,
    alt: String,
}

struct ActiveTable {
    alignments: Vec<TableAlign>,
    in_head: bool,
    header: Vec<Vec<InlineSpan>>,
    rows: Vec<Vec<Vec<InlineSpan>>>,
    current_row: Vec<Vec<InlineSpan>>,
    in_cell: bool,
}

#[derive(Default)]
struct StyleState {
    bold: u16,
    italic: u16,
    underline: u16,
    strikethrough: u16,
    highlight: u16,
    link_stack: Vec<Option<LinkTarget>>,
}

impl StyleState {
    fn link(&self) -> Option<LinkTarget> {
        self.link_stack.last().cloned().flatten()
    }

    fn current(&self) -> InlineStyle {
        InlineStyle {
            bold: self.bold > 0,
            italic: self.italic > 0,
            underline: self.underline > 0,
            strikethrough: self.strikethrough > 0,
            highlight: self.highlight > 0,
            code: false,
            link: self.link(),
        }
    }

    /// Clear HTML-toggled inline styles (`<u>`, `<mark>`) at block boundaries
    /// so an unclosed tag never leaks across the rest of the document.
    fn reset_html(&mut self) {
        self.underline = 0;
        self.highlight = 0;
    }
}

fn build_markdown_model(
    markdown: &str,
    base_dir: Option<&Path>,
    scope: Option<&Path>,
) -> PdfDocumentModel {
    let (markdown, events) = parse_text_export_events(markdown, true, true);

    let mut containers: Vec<Container> = vec![Container::Root(Vec::new())];
    // Open containers below the depth limit, which have no entry above, and
    // where the depth is counted from: the root, or the open footnote, which
    // is laid out on its own. The stack holds both from outside each footnote.
    let mut skipped = 0usize;
    let mut depth_from = 0usize;
    let mut outside_note: Vec<(usize, usize)> = Vec::new();
    let mut footnotes: Vec<FootnoteEntry> = Vec::new();
    // Keyed by heading text, so std's randomly seeded hasher (not FxHash).
    let mut slug_counts: HashMap<String, usize> = HashMap::new();

    let mut style = StyleState::default();
    let mut inline_buf: Vec<InlineSpan> = Vec::new();
    let mut in_paragraph = false;
    let mut active_heading: Option<u8> = None;
    let mut active_code: Option<(Option<String>, String)> = None;
    let mut active_table: Option<ActiveTable> = None;
    let mut image_stack: Vec<ActiveImage> = Vec::new();
    let mut standalone_images_in_para: Vec<(PdfImage, InlineStyle)> = Vec::new();
    let mut para_has_non_image_content = false;
    let mut images = LoadedImages::new(MAX_EMBED_TOTAL);

    let push_inline_image = |buf: &mut Vec<InlineSpan>,
                             built: PdfImage,
                             base_style: &InlineStyle| match &built
        .source
    {
        PdfImageSource::Embedded { .. } => {
            buf.push(InlineSpan {
                text: built.alt.clone(),
                style: base_style.clone(),
                image: Some(Box::new(built)),
            });
        }
        PdfImageSource::Placeholder { remote_uri } => {
            let label = if built.alt.is_empty() {
                "[Image]".to_string()
            } else {
                format!("[Image: {}]", built.alt)
            };
            let mut img_style = base_style.clone();
            img_style.italic = true;
            if img_style.link.is_none() {
                if let Some(uri) = remote_uri {
                    img_style.link = Some(LinkTarget::Uri(Arc::from(uri.as_str())));
                }
            }
            push_inline(buf, &label, &img_style);
        }
    };

    let demote_standalone_images = |standalone: &mut Vec<(PdfImage, InlineStyle)>,
                                    buf: &mut Vec<InlineSpan>| {
        for (img, img_style) in standalone.drain(..) {
            push_inline_image(buf, img, &img_style);
        }
    };

    let flush_loose_inline = |containers: &mut [Container], buf: &mut Vec<InlineSpan>| {
        if !buf.is_empty() {
            let spans = std::mem::take(buf);
            if let Some(top) = containers.last_mut() {
                top.push_block(PdfBlock::Paragraph(spans));
            }
        }
    };

    for (event, range) in events {
        // Inside an image tag: gather alt text only.
        if !image_stack.is_empty() {
            match event {
                Event::Start(Tag::Image { dest_url, .. }) => {
                    image_stack.push(ActiveImage {
                        dest_url: dest_url.into_string(),
                        size: written_size(markdown, &range),
                        alt: String::new(),
                    });
                }
                Event::End(TagEnd::Image) => {
                    if let Some(img) = image_stack.pop() {
                        let suffix = img
                            .size
                            .map_or(String::new(), |(w, h)| size_suffix(Some(w), h));
                        let clean_alt = img
                            .alt
                            .strip_suffix(suffix.as_str())
                            .unwrap_or(&img.alt)
                            .to_string();
                        if let Some(outer) = image_stack.last_mut() {
                            outer.alt.push_str(&clean_alt);
                        } else {
                            let built = resolve_pdf_image(
                                &img.dest_url,
                                clean_alt,
                                img.size,
                                base_dir,
                                scope,
                                &mut images,
                            );
                            if in_paragraph
                                && !para_has_non_image_content
                                && inline_buf.is_empty()
                                && style.link().is_none()
                            {
                                standalone_images_in_para.push((built, style.current()));
                            } else {
                                demote_standalone_images(
                                    &mut standalone_images_in_para,
                                    &mut inline_buf,
                                );
                                push_inline_image(&mut inline_buf, built, &style.current());
                                para_has_non_image_content = true;
                            }
                        }
                    }
                }
                Event::Text(t) | Event::Code(t) => {
                    if let Some(cur) = image_stack.last_mut() {
                        cur.alt.push_str(&t);
                    }
                }
                Event::SoftBreak | Event::HardBreak => {
                    if let Some(cur) = image_stack.last_mut() {
                        cur.alt.push(' ');
                    }
                }
                _ => {}
            }
            continue;
        }

        // Inside a fenced/indented code block: gather raw text.
        if let Some((_, ref mut code)) = active_code {
            match event {
                Event::Text(t) => code.push_str(&t),
                Event::End(TagEnd::CodeBlock) => {
                    if let Some((lang, mut code)) = active_code.take() {
                        if code.ends_with('\n') {
                            code.pop();
                        }
                        if let Some(top) = containers.last_mut() {
                            top.push_block(PdfBlock::CodeBlock { lang, code });
                        }
                    }
                }
                _ => {}
            }
            continue;
        }

        match event {
            Event::Start(Tag::Paragraph) => {
                flush_loose_inline(&mut containers, &mut inline_buf);
                style.reset_html();
                in_paragraph = true;
                para_has_non_image_content = false;
                standalone_images_in_para.clear();
            }
            Event::End(TagEnd::Paragraph) => {
                in_paragraph = false;
                style.reset_html();
                if !para_has_non_image_content && !standalone_images_in_para.is_empty() {
                    for (img, _) in standalone_images_in_para.drain(..) {
                        if let Some(top) = containers.last_mut() {
                            top.push_block(PdfBlock::Image(img));
                        }
                    }
                } else {
                    demote_standalone_images(&mut standalone_images_in_para, &mut inline_buf);
                    if !inline_buf.is_empty() {
                        let spans = std::mem::take(&mut inline_buf);
                        if let Some(top) = containers.last_mut() {
                            top.push_block(PdfBlock::Paragraph(spans));
                        }
                    }
                }
                para_has_non_image_content = false;
            }

            Event::Start(Tag::Heading { level, .. }) => {
                flush_loose_inline(&mut containers, &mut inline_buf);
                style.reset_html();
                active_heading = Some(level as u8);
            }
            Event::End(TagEnd::Heading(_)) => {
                style.reset_html();
                if let Some(level) = active_heading.take() {
                    let spans = std::mem::take(&mut inline_buf);
                    let plain_text: String = spans.iter().map(|s| s.text.as_str()).collect();
                    let base_slug = heading_slug(&plain_text);
                    let slug = unique_slug(base_slug, &mut slug_counts);
                    if let Some(top) = containers.last_mut() {
                        top.push_block(PdfBlock::Heading {
                            level,
                            spans,
                            plain_text,
                            slug,
                        });
                    }
                }
            }

            Event::Start(Tag::CodeBlock(kind)) => {
                flush_loose_inline(&mut containers, &mut inline_buf);
                style.reset_html();
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => {
                        let first = info.split_whitespace().next().unwrap_or("").trim();
                        (!first.is_empty()).then(|| first.to_string())
                    }
                    CodeBlockKind::Indented => None,
                };
                active_code = Some((lang, String::new()));
            }

            Event::Start(Tag::BlockQuote(_)) => {
                flush_loose_inline(&mut containers, &mut inline_buf);
                style.reset_html();
                if skipped > 0 || containers.len() - depth_from >= MAX_CONTAINER_DEPTH {
                    skipped += 1;
                    continue;
                }
                containers.push(Container::BlockQuote(Vec::new()));
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                flush_loose_inline(&mut containers, &mut inline_buf);
                style.reset_html();
                if skipped > 0 {
                    skipped -= 1;
                    continue;
                }
                if let Some(Container::BlockQuote(blocks)) = containers.pop() {
                    if let Some(top) = containers.last_mut() {
                        top.push_block(PdfBlock::BlockQuote(blocks));
                    }
                }
            }

            Event::Start(Tag::List(start)) => {
                flush_loose_inline(&mut containers, &mut inline_buf);
                style.reset_html();
                // A list is no use without room for its items.
                if skipped > 0 || containers.len() - depth_from + 1 >= MAX_CONTAINER_DEPTH {
                    skipped += 1;
                    continue;
                }
                containers.push(Container::List {
                    ordered_start: start,
                    items: Vec::new(),
                });
            }
            Event::End(TagEnd::List(_)) => {
                flush_loose_inline(&mut containers, &mut inline_buf);
                style.reset_html();
                if skipped > 0 {
                    skipped -= 1;
                    continue;
                }
                if let Some(Container::List {
                    ordered_start,
                    items,
                }) = containers.pop()
                {
                    if let Some(top) = containers.last_mut() {
                        top.push_block(PdfBlock::List {
                            ordered_start,
                            items,
                        });
                    }
                }
            }

            Event::Start(Tag::Item) => {
                flush_loose_inline(&mut containers, &mut inline_buf);
                style.reset_html();
                if skipped > 0 {
                    skipped += 1;
                    continue;
                }
                containers.push(Container::ListItem {
                    task: None,
                    blocks: Vec::new(),
                });
            }
            Event::End(TagEnd::Item) => {
                flush_loose_inline(&mut containers, &mut inline_buf);
                style.reset_html();
                if skipped > 0 {
                    skipped -= 1;
                    continue;
                }
                if let Some(Container::ListItem { task, blocks }) = containers.pop() {
                    if let Some(Container::List { items, .. }) = containers.last_mut() {
                        items.push(ListItem { task, blocks });
                    }
                }
            }

            // The box of a skipped item must not land on the item around it.
            Event::TaskListMarker(_) if skipped > 0 => {}
            Event::TaskListMarker(checked) => {
                if let Some(Container::ListItem { task, .. }) = containers.last_mut() {
                    *task = Some(checked);
                }
            }

            Event::Start(Tag::Table(aligns)) => {
                flush_loose_inline(&mut containers, &mut inline_buf);
                active_table = Some(ActiveTable {
                    alignments: aligns.into_iter().map(TableAlign::from).collect(),
                    in_head: false,
                    header: Vec::new(),
                    rows: Vec::new(),
                    current_row: Vec::new(),
                    in_cell: false,
                });
            }
            Event::Start(Tag::TableHead) => {
                if let Some(t) = active_table.as_mut() {
                    t.in_head = true;
                    t.current_row.clear();
                }
            }
            Event::End(TagEnd::TableHead) => {
                if let Some(t) = active_table.as_mut() {
                    t.header = std::mem::take(&mut t.current_row);
                    t.in_head = false;
                }
            }
            Event::Start(Tag::TableRow) => {
                if let Some(t) = active_table.as_mut() {
                    t.current_row.clear();
                }
            }
            Event::End(TagEnd::TableRow) => {
                if let Some(t) = active_table.as_mut() {
                    let row = std::mem::take(&mut t.current_row);
                    if !row.is_empty() {
                        t.rows.push(row);
                    }
                }
            }
            Event::Start(Tag::TableCell) => {
                inline_buf.clear();
                style.reset_html();
                if let Some(t) = active_table.as_mut() {
                    t.in_cell = true;
                }
            }
            Event::End(TagEnd::TableCell) => {
                let cell = std::mem::take(&mut inline_buf);
                style.reset_html();
                if let Some(t) = active_table.as_mut() {
                    t.current_row.push(cell);
                    t.in_cell = false;
                }
            }
            Event::End(TagEnd::Table) => {
                style.reset_html();
                if let Some(t) = active_table.take() {
                    if let Some(top) = containers.last_mut() {
                        top.push_block(PdfBlock::Table {
                            alignments: t.alignments,
                            header: t.header,
                            rows: t.rows,
                        });
                    }
                }
            }

            Event::Start(Tag::FootnoteDefinition(label)) => {
                flush_loose_inline(&mut containers, &mut inline_buf);
                style.reset_html();
                containers.push(Container::Footnote {
                    label: label.into_string(),
                    blocks: Vec::new(),
                });
                outside_note.push((skipped, depth_from));
                (skipped, depth_from) = (0, containers.len() - 1);
            }
            Event::End(TagEnd::FootnoteDefinition) => {
                flush_loose_inline(&mut containers, &mut inline_buf);
                style.reset_html();
                (skipped, depth_from) = outside_note.pop().unwrap_or_default();
                if let Some(Container::Footnote { label, blocks }) = containers.pop() {
                    footnotes.push(FootnoteEntry { label, blocks });
                }
            }

            Event::FootnoteReference(label) => {
                if !standalone_images_in_para.is_empty() {
                    demote_standalone_images(&mut standalone_images_in_para, &mut inline_buf);
                }
                let mut ref_style = style.current();
                ref_style.bold = true;
                push_inline(&mut inline_buf, &format!("[{label}]"), &ref_style);
                para_has_non_image_content = true;
            }

            Event::Start(Tag::Image { dest_url, .. }) => {
                image_stack.push(ActiveImage {
                    dest_url: dest_url.into_string(),
                    size: written_size(markdown, &range),
                    alt: String::new(),
                });
            }

            Event::Rule => {
                flush_loose_inline(&mut containers, &mut inline_buf);
                style.reset_html();
                if let Some(top) = containers.last_mut() {
                    top.push_block(PdfBlock::HorizontalRule);
                }
            }

            // Inline style tags (tracked as nesting counts so e.g. `*a _b_ c*`
            // keeps the outer style active after the inner closing delimiter).
            Event::Start(Tag::Strong) => style.bold = style.bold.saturating_add(1),
            Event::End(TagEnd::Strong) => style.bold = style.bold.saturating_sub(1),
            Event::Start(Tag::Emphasis) => style.italic = style.italic.saturating_add(1),
            Event::End(TagEnd::Emphasis) => style.italic = style.italic.saturating_sub(1),
            Event::Start(Tag::Strikethrough) => {
                style.strikethrough = style.strikethrough.saturating_add(1);
            }
            Event::End(TagEnd::Strikethrough) => {
                style.strikethrough = style.strikethrough.saturating_sub(1);
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                style.link_stack.push(classify_link(&dest_url));
            }
            Event::End(TagEnd::Link) => {
                style.link_stack.pop();
            }

            // Inline HTML emitted by LiteMark (`<u>`, `<mark>`, `<br>`).
            Event::Html(tag) | Event::InlineHtml(tag) => {
                let trimmed = tag.trim();
                if trimmed.eq_ignore_ascii_case("<mark>") {
                    style.highlight = style.highlight.saturating_add(1);
                } else if trimmed.eq_ignore_ascii_case("</mark>") {
                    style.highlight = style.highlight.saturating_sub(1);
                } else if trimmed.eq_ignore_ascii_case("<u>") {
                    style.underline = style.underline.saturating_add(1);
                } else if trimmed.eq_ignore_ascii_case("</u>") {
                    style.underline = style.underline.saturating_sub(1);
                } else if trimmed.eq_ignore_ascii_case("<br>")
                    || trimmed.eq_ignore_ascii_case("<br/>")
                    || trimmed.eq_ignore_ascii_case("<br />")
                {
                    if !standalone_images_in_para.is_empty() {
                        demote_standalone_images(&mut standalone_images_in_para, &mut inline_buf);
                    }
                    push_inline(&mut inline_buf, "\n", &style.current());
                    para_has_non_image_content = true;
                }
            }

            Event::Text(text) => {
                if !text.is_empty() {
                    // Pending standalone images go first so spaces stay in
                    // source order (`![a](x) ![b](y)` keeps the gap between).
                    if !standalone_images_in_para.is_empty() {
                        demote_standalone_images(&mut standalone_images_in_para, &mut inline_buf);
                    }
                    if !text.trim().is_empty() {
                        para_has_non_image_content = true;
                    }
                    push_inline(&mut inline_buf, &text, &style.current());
                }
            }
            Event::Code(code) => {
                if !standalone_images_in_para.is_empty() {
                    demote_standalone_images(&mut standalone_images_in_para, &mut inline_buf);
                }
                let mut code_style = style.current();
                code_style.code = true;
                push_inline(&mut inline_buf, &code, &code_style);
                para_has_non_image_content = true;
            }
            Event::SoftBreak => {
                if !standalone_images_in_para.is_empty() {
                    demote_standalone_images(&mut standalone_images_in_para, &mut inline_buf);
                }
                push_inline(&mut inline_buf, " ", &style.current());
            }
            Event::HardBreak => {
                if !standalone_images_in_para.is_empty() {
                    demote_standalone_images(&mut standalone_images_in_para, &mut inline_buf);
                }
                push_inline(&mut inline_buf, "\n", &style.current());
                para_has_non_image_content = true;
            }
            _ => {}
        }
    }

    flush_loose_inline(&mut containers, &mut inline_buf);

    let mut blocks = match containers.into_iter().next() {
        Some(Container::Root(b)) => b,
        _ => Vec::new(),
    };
    if !footnotes.is_empty() {
        blocks.push(PdfBlock::FootnoteSection(footnotes));
    }
    PdfDocumentModel { blocks }
}

fn push_inline(buf: &mut Vec<InlineSpan>, text: &str, style: &InlineStyle) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = buf.last_mut() {
        if last.image.is_none() && last.style == *style {
            last.text.push_str(text);
            return;
        }
    }
    buf.push(InlineSpan::text(text, style.clone()));
}

fn unique_slug(base: String, counts: &mut HashMap<String, usize>) -> String {
    if base.is_empty() {
        return base;
    }
    let entry = counts.entry(base.clone()).or_insert(0);
    let idx = *entry;
    *entry += 1;
    if idx == 0 {
        base
    } else {
        format!("{base}-{idx}")
    }
}

fn resolve_pdf_image(
    dest_url: &str,
    alt: String,
    size: Option<(u32, Option<u32>)>,
    base_dir: Option<&Path>,
    scope: Option<&Path>,
    images: &mut LoadedImages,
) -> PdfImage {
    let (requested_width, requested_height) = match size {
        Some((w, h)) => (Some(w), h),
        None => (None, None),
    };

    let target = resolve_image_target(dest_url, base_dir);
    let source = match target {
        ImageTarget::Local(path) => {
            if let Some(base) = base_dir {
                let effective_scope = scope.unwrap_or(base);
                images
                    .load(&path, effective_scope)
                    .map(
                        |(image, pixel_width, pixel_height)| PdfImageSource::Embedded {
                            image,
                            pixel_width,
                            pixel_height,
                        },
                    )
                    .unwrap_or(PdfImageSource::Placeholder { remote_uri: None })
            } else {
                PdfImageSource::Placeholder { remote_uri: None }
            }
        }
        ImageTarget::Remote(url) => PdfImageSource::Placeholder {
            remote_uri: openable_link(&url).map(str::to_string),
        },
        ImageTarget::Unavailable => PdfImageSource::Placeholder { remote_uri: None },
    };

    PdfImage {
        alt,
        requested_width,
        requested_height,
        source,
    }
}

/// The local pictures of one export. A picture used again is shared, so it is
/// read, decoded, and counted against the size allowance once.
struct LoadedImages {
    /// What is left of the export's size allowance.
    budget: u64,
    /// By real path; `None` for one that can't be shown.
    loaded: HashMap<PathBuf, Option<(KrillaImage, u32, u32)>>,
}

impl LoadedImages {
    fn new(budget: u64) -> Self {
        Self {
            budget,
            loaded: HashMap::new(),
        }
    }

    fn load(&mut self, path: &Path, scope: &Path) -> Option<(KrillaImage, u32, u32)> {
        let (ext, path) = embeddable_image_path(path, scope)?;
        if let Some(image) = self.loaded.get(&path) {
            return image.clone();
        }
        let image = read_krilla_image(&ext, &path, &mut self.budget);
        self.loaded.insert(path, image.clone());
        image
    }
}

/// The lower-case extension and real path of a picture PDF export can embed:
/// a supported format, inside `scope`.
fn embeddable_image_path(path: &Path, scope: &Path) -> Option<(String, PathBuf)> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"
    ) {
        return None;
    }
    let canon_path = path.canonicalize().ok()?;
    let canon_scope = scope.canonicalize().ok()?;
    if !canon_path.starts_with(&canon_scope) {
        return None;
    }
    Some((ext, canon_path))
}

fn read_krilla_image(ext: &str, path: &Path, budget: &mut u64) -> Option<(KrillaImage, u32, u32)> {
    let bytes = read_regular(path, MAX_EMBED_BYTES.min(*budget)).ok()?;
    let len = bytes.len() as u64;

    let (krilla_img, w, h) = decode_to_krilla_image(ext, bytes)?;
    *budget = budget.saturating_sub(len);
    Some((krilla_img, w, h))
}

/// Read only the image header to verify width, height, and total pixel count
/// before allocating any decoded pixel buffer (guards against decompression bombs).
fn image_dimensions_within_limits(bytes: &[u8]) -> Option<(u32, u32)> {
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let (w, h) = reader.into_dimensions().ok()?;
    if w == 0
        || h == 0
        || w > MAX_EMBED_IMAGE_DIM
        || h > MAX_EMBED_IMAGE_DIM
        || u64::from(w) * u64::from(h) > MAX_EMBED_IMAGE_PIXELS
    {
        return None;
    }
    Some((w, h))
}

fn decode_to_krilla_image(ext: &str, bytes: Vec<u8>) -> Option<(KrillaImage, u32, u32)> {
    // Reject oversized dimensions from headers before any decoder allocates pixels.
    let (header_w, header_h) = image_dimensions_within_limits(&bytes)?;

    let direct = match ext {
        "png" => KrillaImage::from_png(bytes.clone().into(), true).ok(),
        "jpg" | "jpeg" => KrillaImage::from_jpeg(bytes.clone().into(), true).ok(),
        "gif" => KrillaImage::from_gif(bytes.clone().into(), true).ok(),
        "webp" => KrillaImage::from_webp(bytes.clone().into(), true).ok(),
        _ => None,
    };
    if let Some(img) = direct {
        let (w, h) = img.size();
        if w > 0
            && h > 0
            && w <= MAX_EMBED_IMAGE_DIM
            && h <= MAX_EMBED_IMAGE_DIM
            && u64::from(w) * u64::from(h) <= MAX_EMBED_IMAGE_PIXELS
        {
            return Some((img, w, h));
        }
    }

    // Fallback (covers BMP and any exotic PNG/JPEG/WebP subformat): decode with
    // explicit dimension & allocation caps and re-encode as PNG for krilla.
    let mut reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_EMBED_IMAGE_DIM);
    limits.max_image_height = Some(MAX_EMBED_IMAGE_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    let (w, h) = (decoded.width(), decoded.height());
    if w == 0 || h == 0 || w != header_w || h != header_h {
        return None;
    }
    let mut png_bytes = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut png_bytes);
    decoded
        .write_to(&mut cursor, image::ImageFormat::Png)
        .ok()?;
    let img = KrillaImage::from_png(png_bytes.into(), true).ok()?;
    Some((img, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paragraph_text(md: &str) -> String {
        let doc = build_markdown_model(md, None, None);
        match doc.blocks.as_slice() {
            [PdfBlock::Paragraph(spans)] => spans.iter().map(|s| s.text.as_str()).collect(),
            other => panic!("expected one paragraph, got {} blocks", other.len()),
        }
    }

    /// Each use of a picture was read and decoded again, and counted against
    /// the export's size allowance.
    #[test]
    fn a_picture_used_twice_is_loaded_once() {
        let dir = std::env::temp_dir().join(format!("litemark-pdf-same-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (one, two) = (dir.join("one.png"), dir.join("two.png"));
        image::RgbaImage::from_pixel(4, 2, image::Rgba([255, 0, 0, 255]))
            .save(&one)
            .unwrap();
        std::fs::copy(&one, &two).unwrap();
        let size = std::fs::metadata(&one).unwrap().len();

        // Room for one picture, not for two.
        let mut images = LoadedImages::new(size + size / 2);
        let (first, w, h) = images.load(&one, &dir).expect("fits");
        assert_eq!((w, h), (4, 2));
        // Overwritten since: a second read would fail.
        std::fs::write(&one, "not a picture").unwrap();
        let again = dir.join(".").join("one.png");
        assert!(images.load(&again, &dir).expect("shared").0 == first);
        assert!(images.load(&two, &dir).is_none(), "the allowance is used");
        // Sharing is no way around the folder check.
        assert!(images.load(&one, &dir.join("elsewhere")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn formulas_keep_literal_operators_and_delimiters() {
        for text in ["See $a*b*c$", "$$a*b*c$$", "$x==y==z$", r"$a\*b$"] {
            assert_eq!(paragraph_text(text), text);
        }
    }

    #[test]
    fn spaces_between_images_stay_in_order() {
        assert_eq!(
            paragraph_text("![a](x.png) ![b](y.png)"),
            "[Image: a] [Image: b]"
        );
        assert_eq!(
            paragraph_text("![a](x.png)\n![b](y.png)"),
            "[Image: a] [Image: b]"
        );
        assert_eq!(paragraph_text("![a](x.png) `code`"), "[Image: a] code");
    }

    #[test]
    fn a_lone_image_is_still_a_block() {
        let doc = build_markdown_model("![a](x.png)", None, None);
        assert!(matches!(doc.blocks.as_slice(), [PdfBlock::Image(_)]));
    }

    #[test]
    fn image_before_br_or_footnote_stays_in_source_order() {
        assert_eq!(
            paragraph_text("![a](x.png)<br>caption"),
            "[Image: a]\ncaption"
        );
        let doc = build_markdown_model("![a](x.png)[^1]\n\n[^1]: note", None, None);
        let PdfBlock::Paragraph(spans) = &doc.blocks[0] else {
            panic!("expected leading paragraph");
        };
        let text: String = spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(text, "[Image: a][1]");
    }

    #[test]
    fn nested_inline_styles_keep_outer_style_after_inner_closes() {
        let doc = build_markdown_model("*outer _inner_ tail*", None, None);
        let [PdfBlock::Paragraph(spans)] = doc.blocks.as_slice() else {
            panic!("expected paragraph");
        };
        assert!(
            spans.iter().all(|s| s.style.italic),
            "all spans should remain italic: {spans:?}"
        );

        let doc = build_markdown_model("**outer __inner__ tail**", None, None);
        let [PdfBlock::Paragraph(spans)] = doc.blocks.as_slice() else {
            panic!("expected paragraph");
        };
        assert!(
            spans.iter().all(|s| s.style.bold),
            "all spans should remain bold: {spans:?}"
        );

        let doc = build_markdown_model("<u>a <u>b</u> c</u>", None, None);
        let [PdfBlock::Paragraph(spans)] = doc.blocks.as_slice() else {
            panic!("expected paragraph");
        };
        assert!(
            spans.iter().all(|s| s.style.underline),
            "all spans should remain underlined: {spans:?}"
        );
    }

    #[test]
    fn unclosed_html_inline_tags_do_not_leak_to_next_block() {
        let doc = build_markdown_model("<u>unclosed\n\nSecond paragraph", None, None);
        let [PdfBlock::Paragraph(first), PdfBlock::Paragraph(second)] = doc.blocks.as_slice()
        else {
            panic!("expected two paragraphs");
        };
        assert!(first.iter().all(|s| s.style.underline));
        assert!(
            second.iter().all(|s| !s.style.underline),
            "underline leaked into next paragraph: {second:?}"
        );

        let doc = build_markdown_model("<mark>unclosed\n\n# Next Heading", None, None);
        let [PdfBlock::Paragraph(first), PdfBlock::Heading { spans, .. }] = doc.blocks.as_slice()
        else {
            panic!("expected paragraph and heading");
        };
        assert!(first.iter().all(|s| s.style.highlight));
        assert!(
            spans.iter().all(|s| !s.style.highlight),
            "highlight leaked into next heading: {spans:?}"
        );
    }

    fn block_depth(blocks: &[PdfBlock]) -> usize {
        blocks
            .iter()
            .map(|block| match block {
                PdfBlock::BlockQuote(inner) => 1 + block_depth(inner),
                PdfBlock::List { items, .. } => {
                    2 + items
                        .iter()
                        .map(|item| block_depth(&item.blocks))
                        .max()
                        .unwrap_or(0)
                }
                PdfBlock::FootnoteSection(notes) => notes
                    .iter()
                    .map(|note| block_depth(&note.blocks))
                    .max()
                    .unwrap_or(0),
                _ => 0,
            })
            .max()
            .unwrap_or(0)
    }

    fn all_text(blocks: &[PdfBlock], out: &mut Vec<String>) {
        for block in blocks {
            match block {
                PdfBlock::Paragraph(spans) => {
                    out.push(spans.iter().map(|s| s.text.as_str()).collect());
                }
                PdfBlock::BlockQuote(inner) => all_text(inner, out),
                PdfBlock::List { items, .. } => {
                    for item in items {
                        assert_eq!(item.task, None);
                        all_text(&item.blocks, out);
                    }
                }
                PdfBlock::FootnoteSection(notes) => {
                    for note in notes {
                        all_text(&note.blocks, out);
                    }
                }
                _ => {}
            }
        }
    }

    /// A footnote is laid out on its own at the end of the PDF, but the quotes
    /// around its definition used up its nesting, so a list in it was lost.
    #[test]
    fn a_footnote_defined_in_deep_nesting_keeps_its_own_lists() {
        for depth in [1, 62, 63, 80] {
            let quote = "> ".repeat(depth);
            let md = format!("see[^1]\n\n{quote}[^1]: note\n{quote}\n{quote}    - item\n");
            let doc = build_markdown_model(&md, None, None);
            let Some(PdfBlock::FootnoteSection(notes)) = doc.blocks.last() else {
                panic!("no footnotes at depth {depth}");
            };
            assert!(
                matches!(notes[0].blocks.last(), Some(PdfBlock::List { .. })),
                "depth {depth}: {:?}",
                notes[0].blocks
            );
        }
        // The note's own nesting is still bounded.
        let quote = "> ".repeat(80);
        let md = format!("see[^1]\n\n{quote}[^1]: {quote}deep\n");
        let doc = build_markdown_model(&md, None, None);
        assert!(block_depth(&doc.blocks) <= MAX_CONTAINER_DEPTH);
    }

    /// Each level was a level of recursion, so a few thousand overflowed the
    /// stack, which ends the app.
    #[test]
    fn very_deep_nesting_keeps_its_text_at_a_bounded_depth() {
        let deep = 3_000;
        let cases = [
            (
                format!("{}in\n\nafter", "> ".repeat(deep)),
                vec!["in", "after"],
            ),
            (
                format!("{}in\n\nafter", "- ".repeat(deep)),
                vec!["in", "after"],
            ),
            (
                format!("{}in\n\nafter", "> - ".repeat(deep)),
                vec!["in", "after"],
            ),
            // Around the limit, where a list could fit without its items.
            (
                format!("{}- in\n\nafter", "> ".repeat(61)),
                vec!["in", "after"],
            ),
            (
                format!("{}- in\n\nafter", "> ".repeat(62)),
                vec!["in", "after"],
            ),
            (
                format!("{}- in\n\nafter", "> ".repeat(63)),
                vec!["in", "after"],
            ),
        ];
        std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(move || {
                for (md, expected) in cases {
                    let head: String = md.chars().take(8).collect();
                    let doc = build_markdown_model(&md, None, None);
                    assert!(block_depth(&doc.blocks) < MAX_CONTAINER_DEPTH, "{head:?}");
                    let mut text = Vec::new();
                    all_text(&doc.blocks, &mut text);
                    assert_eq!(text, expected, "{head:?}");
                    let out = crate::markdown::export_to_pdf(
                        "deep",
                        &md,
                        crate::model::FileType::Markdown,
                        crate::model::PdfExportSettings::default(),
                        None,
                        None,
                    );
                    assert!(out.is_ok(), "{head:?}");
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn a_task_or_footnote_below_the_depth_limit_does_not_change_the_text_around_it() {
        let q = "> ".repeat(80);
        let md = format!("{q}- [x] done\n\n{q}[^n]: note\n{q}\n{q}ref[^n]\n\nafter\n");
        let doc = build_markdown_model(&md, None, None);
        let mut text = Vec::new();
        all_text(&doc.blocks, &mut text);
        assert_eq!(text, ["done", "ref[n]", "after", "note"]);
    }
}
