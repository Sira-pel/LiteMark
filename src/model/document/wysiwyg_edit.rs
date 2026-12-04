//! Span- and link-safe WYSIWYG selection editing, balanced clipboard Markdown,
//! and link inspection/updating helpers.

use super::*;
use std::borrow::Cow;

pub(super) fn is_bracket_link(content: &str, pair: &InlinePair) -> bool {
    pair.kind == InlineTagKind::Link && content.as_bytes().get(pair.open_delim.start) == Some(&b'[')
}

/// Recover the inline source as the parser saw it, without block prefixes on
/// continuation lines. The link editor's fields and reference keys are single-line.
fn link_source<'a>(content: &'a str, parsed: &ParsedDocument, range: Range<usize>) -> Cow<'a, str> {
    let raw = &content[range.clone()];
    if !raw.contains(['\r', '\n']) {
        return Cow::Borrowed(raw);
    }
    let parts: Vec<_> = parsed
        .lines_overlapping(range.clone())
        .iter()
        .filter_map(|line| {
            let start = range.start.max(line.prefix_end());
            let end = range.end.min(line.source_end());
            (start <= end).then(|| &content[start..end])
        })
        .collect();
    Cow::Owned(parts.join(" "))
}

/// A shortened collapsed or shortcut link needs the old label as its explicit
/// reference key. Inline and full reference links already carry their destination.
fn link_suffix_after_label_change<'a>(
    content: &'a str,
    parsed: &ParsedDocument,
    link: &InlinePair,
) -> Cow<'a, str> {
    let suffix = link_source(content, parsed, link.close_delim.clone());
    if uses_label_as_reference_key(&suffix) {
        let key = link_source(content, parsed, link.open_delim.end..link.close_delim.start);
        Cow::Owned(format!("][{key}]"))
    } else {
        suffix
    }
}

fn uses_label_as_reference_key(suffix: &str) -> bool {
    matches!(suffix, "][]" | "]")
}

/// Flags of all non-link pairs on `line` that strictly enclose `span`.
fn enclosing_non_link_flags(line: &ResolvedLine, span: &Range<usize>) -> FormatFlags {
    let mut flags = FormatFlags::default();
    for p in line.inline_pairs() {
        if p.kind == InlineTagKind::Link {
            continue;
        }
        if p.open_delim.start <= span.start && p.close_delim.end >= span.end {
            apply_toggle(&mut flags, p.kind, true);
        }
    }
    flags
}

/// Escape characters in `text` that would prematurely close any active inline
/// format in `flags` (or a bracketed link label).
fn escape_for_flags(text: &str, flags: &FormatFlags, in_bracket_link: bool) -> String {
    if flags.code {
        return text.to_string();
    }
    let mut out = text.to_string();
    if flags.bold || flags.italic {
        out = out.replace('*', "\\*");
    }
    if flags.strike {
        out = out.replace('~', "\\~");
    }
    if flags.highlight {
        out = out.replace('=', "\\=");
    }
    if in_bracket_link && out.contains(['[', ']', '\\']) {
        out = escape_unescaped_brackets(&out);
    }
    out
}

fn subtract_flags(mut flags: FormatFlags, strip: FormatFlags) -> FormatFlags {
    if strip.bold {
        flags.bold = false;
    }
    if strip.italic {
        flags.italic = false;
    }
    if strip.underline {
        flags.underline = false;
    }
    if strip.strike {
        flags.strike = false;
    }
    if strip.highlight {
        flags.highlight = false;
    }
    if strip.code {
        flags.code = false;
    }
    flags
}

fn line_index_at_offset_or_ending(parsed: &ParsedDocument, offset: usize) -> Option<usize> {
    parsed
        .lines
        .partition_point(|l| l.source_start() <= offset)
        .checked_sub(1)
}

fn merge_touching_delimiters(left: &str, right: &str) -> Option<(usize, usize)> {
    for (close, open) in [("</u>", "<u>"), ("**", "**"), ("~~", "~~"), ("==", "==")] {
        if left.ends_with(close) && right.starts_with(open) {
            if close == "**" && (left.ends_with("***") || right.starts_with("***")) {
                continue;
            }
            return Some((close.len(), open.len()));
        }
    }
    if left.ends_with('*')
        && !left.ends_with("**")
        && right.starts_with('*')
        && !right.starts_with("**")
    {
        return Some((1, 1));
    }
    None
}

/// Collect the surviving `StyledSlice`s for `keep_range` inside `line`,
/// stripping delimiters of any overlapping non-link pairs so callers can
/// re-render `keep_range` with balanced Markdown delimiters.
fn styled_slices_for_subrange_minus(
    content: &str,
    parsed: &ParsedDocument,
    line: &ResolvedLine,
    keep_range: Range<usize>,
    strip_flags: FormatFlags,
) -> Vec<StyledSlice> {
    if keep_range.is_empty() {
        return Vec::new();
    }
    let mut group_pairs = Vec::new();
    let mut seen = HashSet::new();
    expand_line_group_pairs(
        line,
        parsed,
        keep_range.clone(),
        &mut group_pairs,
        &mut seen,
    );
    if group_pairs.is_empty() {
        return vec![StyledSlice {
            text: content[keep_range].to_string(),
            flags: FormatFlags::default(),
            is_selected: false,
        }];
    }
    let replace_start = group_pairs
        .iter()
        .map(|p| p.open_delim.start)
        .min()
        .unwrap_or(keep_range.start)
        .min(keep_range.start);
    let replace_end = group_pairs
        .iter()
        .map(|p| span_close_end(parsed, p))
        .max()
        .unwrap_or(keep_range.end)
        .max(keep_range.end);
    let skip: Vec<Range<usize>> = group_pairs
        .iter()
        .flat_map(|p| [p.open_delim.clone(), p.close_delim.clone()])
        .collect();
    let segs: Vec<AbsStyledSegment> = line.abs_styled_segments().collect();
    let local_pairs: Vec<InlinePair> = line.inline_pairs().collect();
    collect_rewrite_slices(
        content,
        &local_pairs,
        &segs,
        replace_start..replace_end,
        keep_range,
        &skip,
        None,
    )
    .into_iter()
    .filter(|s| s.is_selected)
    .map(|mut s| {
        s.is_selected = false;
        s.flags = subtract_flags(s.flags, strip_flags);
        s
    })
    .collect()
}

/// Rewrite `keep_range` inside `line` into balanced Markdown (without outer
/// link wrappers; use for link labels or plain-text regions), subtracting
/// `strip_flags` when the caller supplies an enclosing wrapper.
fn rewrite_styled_subrange_minus(
    content: &str,
    parsed: &ParsedDocument,
    line: &ResolvedLine,
    keep_range: Range<usize>,
    glued_left: bool,
    strip_flags: FormatFlags,
) -> String {
    if keep_range.is_empty() {
        return String::new();
    }
    let has_non_link = line.inline_pairs().any(|p| {
        p.kind != InlineTagKind::Link
            && p.open_delim.start < keep_range.end
            && p.close_delim.end > keep_range.start
    });
    if !has_non_link {
        return content[keep_range].to_string();
    }
    let slices = styled_slices_for_subrange_minus(content, parsed, line, keep_range, strip_flags);
    render_styled_slices_with_selection_glued(&slices, glued_left).0
}

/// Expand any non-link pairs on `line` strictly crossed by `boundary` (`keep_left`
/// = true means we keep `start..boundary`; false means we keep `boundary..end`).
/// Returns `(expanded_edge, surviving_slices)`.
fn boundary_styled_survivor(
    content: &str,
    parsed: &ParsedDocument,
    line: &ResolvedLine,
    boundary: usize,
    keep_left: bool,
) -> (usize, Vec<StyledSlice>) {
    let mut group_pairs = Vec::new();
    let mut seen = HashSet::new();
    // Only pairs strictly covering `boundary` (or whose delim is split by it).
    let probe = if keep_left {
        boundary.saturating_sub(1)..boundary
    } else {
        boundary..(boundary + 1).min(line.source_end())
    };
    let crossed = line.inline_pairs().any(|p| {
        p.kind != InlineTagKind::Link
            && p.open_delim.start < boundary
            && p.close_delim.end > boundary
    });
    if !crossed {
        return (boundary, Vec::new());
    }
    expand_line_group_pairs(line, parsed, probe, &mut group_pairs, &mut seen);
    if group_pairs.is_empty() {
        return (boundary, Vec::new());
    }
    let replace_start = group_pairs
        .iter()
        .map(|p| p.open_delim.start)
        .min()
        .unwrap_or(boundary)
        .min(boundary);
    let replace_end = group_pairs
        .iter()
        .map(|p| span_close_end(parsed, p))
        .max()
        .unwrap_or(boundary)
        .max(boundary);
    let keep = if keep_left {
        replace_start..boundary
    } else {
        boundary..replace_end
    };
    let skip: Vec<Range<usize>> = group_pairs
        .iter()
        .flat_map(|p| [p.open_delim.clone(), p.close_delim.clone()])
        .collect();
    let segs: Vec<AbsStyledSegment> = line.abs_styled_segments().collect();
    let local_pairs: Vec<InlinePair> = line.inline_pairs().collect();
    let slices: Vec<StyledSlice> = collect_rewrite_slices(
        content,
        &local_pairs,
        &segs,
        replace_start..replace_end,
        keep,
        &skip,
        None,
    )
    .into_iter()
    .filter(|s| s.is_selected)
    .map(|mut s| {
        s.is_selected = false;
        s
    })
    .collect();
    let edge = if keep_left {
        replace_start
    } else {
        replace_end
    };
    (edge, slices)
}

/// Render a single line's fragment `frag` into self-contained, balanced
/// Markdown for clipboard copy (re-wrapping split styled spans and links).
fn line_fragment_to_markdown(
    content: &str,
    parsed: &ParsedDocument,
    line: &ResolvedLine,
    frag: Range<usize>,
    multiline: &[InlinePair],
) -> String {
    if frag.is_empty() {
        return String::new();
    }
    let pairs = || {
        line.inline_pairs().chain(
            multiline
                .iter()
                .filter(|p| pair_overlaps(p, &frag))
                .cloned(),
        )
    };
    let needs_balance = pairs().any(|p| partially_covers_pair(&p, &frag));
    if !needs_balance {
        return content[frag].to_string();
    }

    let all_pairs: Vec<_> = if multiline.iter().any(|pair| pair_overlaps(pair, &frag)) {
        pairs().collect()
    } else {
        Vec::new()
    };
    let render = |part: Range<usize>, glued, outer_flags| {
        if all_pairs.is_empty() {
            return rewrite_styled_subrange_minus(content, parsed, line, part, glued, outer_flags);
        }
        let skip: Vec<_> = all_pairs
            .iter()
            .filter(|p| p.kind != InlineTagKind::Link && pair_overlaps(p, &part))
            .flat_map(|p| [p.open_delim.clone(), p.close_delim.clone()])
            .collect();
        if skip.is_empty() {
            return content[part].to_string();
        }
        let segments: Vec<_> = line.abs_styled_segments().collect();
        let mut slices = collect_rewrite_slices(
            content,
            &all_pairs,
            &segments,
            part.clone(),
            part,
            &skip,
            None,
        );
        for slice in &mut slices {
            slice.flags = subtract_flags(slice.flags, outer_flags);
        }
        render_styled_slices_with_selection_glued(&slices, glued).0
    };

    let mut links: Vec<InlinePair> = pairs()
        .filter(|p| {
            is_bracket_link(content, p)
                && p.open_delim.start < frag.end
                && p.close_delim.end > frag.start
        })
        .collect();
    links.sort_by_key(|p| p.open_delim.start);

    if links.is_empty() {
        return render(frag, false, FormatFlags::default());
    }

    let mut out = String::new();
    let mut cursor = frag.start;
    for link in &links {
        if link.open_delim.start > cursor {
            let before = cursor..link.open_delim.start.min(frag.end);
            out.push_str(&render(before, !out.is_empty(), FormatFlags::default()));
        }
        let inner_start = frag.start.max(link.inner.start);
        let inner_end = frag.end.min(link.inner.end);
        if inner_end > inner_start {
            let mut outer_flags =
                enclosing_non_link_flags(line, &(link.open_delim.start..link.close_delim.end));
            for p in multiline {
                if p.kind != InlineTagKind::Link
                    && p.open_delim.start <= link.open_delim.start
                    && p.close_delim.end >= link.close_delim.end
                {
                    apply_toggle(&mut outer_flags, p.kind, true);
                }
            }
            let inner_md = render(inner_start..inner_end, false, outer_flags);
            let (open, close) = wrap_delimiters(&outer_flags);
            out.push_str(&open);
            out.push('[');
            out.push_str(&inner_md);
            if frag.start <= link.open_delim.start && frag.end >= link.close_delim.end {
                out.push_str(&content[link.close_delim.clone()]);
            } else {
                out.push_str(&link_suffix_after_label_change(content, parsed, link));
            }
            out.push_str(&close);
        }
        cursor = cursor.max(link.close_delim.end.min(frag.end));
    }
    if cursor < frag.end {
        out.push_str(&render(
            cursor..frag.end,
            !out.is_empty(),
            FormatFlags::default(),
        ));
    }
    out
}

fn pair_overlaps(pair: &InlinePair, range: &Range<usize>) -> bool {
    pair.open_delim.start < range.end && pair.close_delim.end > range.start
}

fn partially_covers_pair(pair: &InlinePair, range: &Range<usize>) -> bool {
    pair_overlaps(pair, range)
        && (range.start > pair.open_delim.start || range.end < pair.close_delim.end)
}

fn multiline_pairs_on_line(
    content: &str,
    parsed: &ParsedDocument,
    index: usize,
    line: &ResolvedLine,
) -> Vec<InlinePair> {
    // The projection of a cross-line pair has visible style or hidden syntax
    // on this line. Skip reparsing the paragraph for an unstyled line.
    if line.inline.is_none() {
        return Vec::new();
    }
    parsed.multiline_inline_pairs_for_lines(content, index..index + 1)
}

/// The line-local and cross-line pairs available to a WYSIWYG text edit.
pub(super) fn pairs_for_wysiwyg_edit(
    content: &str,
    parsed: &ParsedDocument,
    offset: usize,
) -> impl Iterator<Item = InlinePair> {
    let resolved = parsed
        .line_index_at(offset)
        .map(|idx| (idx, parsed.resolve_line(idx, content)));
    let multiline = resolved.as_ref().map_or_else(Vec::new, |(idx, line)| {
        multiline_pairs_on_line(content, parsed, *idx, line)
    });
    let local: Vec<InlinePair> = resolved
        .as_ref()
        .map_or_else(Vec::new, |(_, line)| line.inline_pairs().collect());
    multiline.into_iter().chain(local)
}

fn paste_breaks_paragraph(text: &str) -> bool {
    let mut start = 0;
    while start < text.len() {
        let end = line_end(text, start);
        let ending = line_ending_len(text, end);
        if ending == 0 {
            break;
        }
        if start > 0 && text[start..end].trim().is_empty() {
            return true;
        }
        start = end + ending;
    }
    false
}

fn multiline_pairs_at_edges(
    content: &str,
    parsed: &ParsedDocument,
    first_idx: usize,
    first: &ResolvedLine,
    last_idx: usize,
    last: &ResolvedLine,
) -> Vec<InlinePair> {
    let mut pairs = multiline_pairs_on_line(content, parsed, first_idx, first);
    if first_idx != last_idx {
        pairs.extend(multiline_pairs_on_line(content, parsed, last_idx, last));
        pairs.sort_unstable_by_key(pair_id);
        pairs.dedup_by_key(|pair| pair_id(pair));
    }
    pairs
}

fn balanced_markdown_for_range(
    content: &str,
    parsed: &ParsedDocument,
    range: Range<usize>,
    multiline: &[InlinePair],
) -> String {
    if range.is_empty() {
        return String::new();
    }
    let Some(first_idx) = line_index_at_offset_or_ending(parsed, range.start) else {
        return content[range].to_string();
    };
    let Some(last_idx) = line_index_at_offset_or_ending(parsed, range.end - 1) else {
        return content[range].to_string();
    };
    let render =
        |line: &ResolvedLine, part| line_fragment_to_markdown(content, parsed, line, part, &[]);
    if !multiline
        .iter()
        .any(|pair| partially_covers_pair(pair, &range))
    {
        let first = parsed.resolve_line(first_idx, content);
        let first_end = range.end.min(first.source_end()).max(range.start);
        let mut markdown = render(&first, range.start..first_end);
        if first_idx == last_idx {
            markdown.push_str(&content[first_end..range.end]);
        } else {
            let last = parsed.resolve_line(last_idx, content);
            markdown.push_str(&content[first_end..last.source_start()]);
            let last_end = range.end.min(last.source_end());
            markdown.push_str(&render(&last, last.source_start()..last_end));
            markdown.push_str(&content[last_end..range.end]);
        }
        return markdown;
    }

    // Cross-line formats already have styled segments on each line. Balance
    // the included pieces while carrying the original block prefixes and EOLs.
    let mut markdown = String::new();
    let mut cursor = range.start;
    for idx in parsed.overlapping_line_span(range.clone(), 0) {
        let line = parsed.resolve_line(idx, content);
        let start = range.start.max(line.prefix_end());
        let end = range.end.min(line.source_end());
        if start < end {
            markdown.push_str(&content[cursor..start]);
            markdown.push_str(&line_fragment_to_markdown(
                content,
                parsed,
                &line,
                start..end,
                multiline,
            ));
            cursor = end;
        }
    }
    markdown.push_str(&content[cursor..range.end]);
    markdown
}

fn join_surviving_fragments(left: &str, right: &str, text: &str) -> (String, usize) {
    if text.is_empty() {
        if let Some((strip_l, strip_r)) = merge_touching_delimiters(left, right) {
            let left = &left[..left.len() - strip_l];
            return (format!("{left}{}", &right[strip_r..]), left.len());
        }
    }
    (format!("{left}{text}{right}"), left.len() + text.len())
}

/// Render `before + [optional replacement] + after` and return `(rendered, caret_offset_in_rendered)`.
fn render_seam_slices(
    before: Vec<StyledSlice>,
    insert: Option<StyledSlice>,
    after: Vec<StyledSlice>,
    glued_left: bool,
) -> (String, usize) {
    if let Some(ins) = insert {
        let mut out = Vec::with_capacity(before.len() + 1 + after.len());
        out.extend(before.into_iter().map(|mut s| {
            s.is_selected = false;
            s
        }));
        out.push(StyledSlice {
            is_selected: true,
            ..ins
        });
        out.extend(after.into_iter().map(|mut s| {
            s.is_selected = false;
            s
        }));
        let (rendered, sel) = render_styled_slices_with_selection_glued(&out, glued_left);
        return (rendered, sel.end);
    }

    // Pure deletion: mark the slice immediately adjacent to the seam so we get
    // the exact byte position of the caret without jumping to the end of the span.
    let has_before = !before.is_empty();
    let has_after = !after.is_empty();
    if !has_before && !has_after {
        return (String::new(), 0);
    }
    let mut out = Vec::with_capacity(before.len() + after.len());
    for mut s in before {
        s.is_selected = false;
        out.push(s);
    }
    if has_before {
        if let Some(last) = out.last_mut() {
            last.is_selected = true;
        }
        for mut s in after {
            s.is_selected = false;
            out.push(s);
        }
        let (rendered, sel) = render_styled_slices_with_selection_glued(&out, glued_left);
        (rendered, sel.end)
    } else {
        for (i, mut s) in after.into_iter().enumerate() {
            s.is_selected = i == 0;
            out.push(s);
        }
        let (rendered, sel) = render_styled_slices_with_selection_glued(&out, glued_left);
        (rendered, sel.start)
    }
}

/// Metadata for a bracketed Markdown link `[label](url)` at the caret, used by
/// the inline WYSIWYG Link editor popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditableLink {
    /// Full `[label](url)` byte range in `DocumentTab::content`.
    pub full_range: Range<usize>,
    /// Visible label byte range (between `[` and `]`).
    pub label_range: Range<usize>,
    /// Current raw label text.
    pub label: String,
    /// Current destination URL (stripped of optional surrounding `<...>`).
    pub url: String,
    /// Optional trailing title (e.g. ` "Title"`) preserved when editing only URL/label.
    pub title_tail: String,
}

impl DocumentTab {
    /// Protect the enclosing Markdown before writing a composition update.
    /// Otherwise a preedit can break the span before the commit can find it.
    /// `selection` is relative to the unescaped preedit in UTF-8 bytes.
    pub(crate) fn escape_ime_text<'a>(
        &mut self,
        range: &Range<usize>,
        text: &'a str,
        selection: &mut Option<Range<usize>>,
        mode: ViewMode,
    ) -> Cow<'a, str> {
        if mode != ViewMode::Wysiwyg
            || !self.file_type.supports_markdown_features()
            || !text.contains(['*', '_', '~', '=', '[', ']', '\\'])
            || text.contains(['\r', '\n'])
        {
            return Cow::Borrowed(text);
        }

        let parsed = self.parsed();
        let mut flags = FormatFlags::default();
        let mut in_link = false;
        for pair in pairs_for_wysiwyg_edit(&self.content, &parsed, range.start)
            .filter(|pair| range.start >= pair.inner.start && range.end <= pair.inner.end)
        {
            in_link |= is_bracket_link(&self.content, &pair);
            apply_toggle(&mut flags, pair.kind, true);
        }
        if flags.code {
            return Cow::Borrowed(text);
        }
        let emphasis = flags.bold || flags.italic;
        let needs_escape = |ch| match ch {
            '*' | '_' => emphasis,
            '~' => flags.strike,
            '=' => flags.highlight,
            '[' | ']' => in_link,
            '\\' => in_link || emphasis || flags.strike || flags.highlight,
            _ => false,
        };
        if !text.contains(needs_escape) {
            return Cow::Borrowed(text);
        }

        let original_selection = selection.clone();
        let mut escaped = String::with_capacity(text.len() + 1);
        for (offset, ch) in text.char_indices() {
            if needs_escape(ch) {
                escaped.push('\\');
                if let (Some(original), Some(mapped)) = (&original_selection, &mut *selection) {
                    mapped.start += usize::from(offset < original.start);
                    mapped.end += usize::from(offset < original.end);
                }
            }
            escaped.push(ch);
        }
        Cow::Owned(escaped)
    }

    /// Edit the visible text and carry an implicit reference's original key
    /// as a trailing patch in the same undo step. Returns any extra suffix bytes.
    pub(super) fn edit_text_in_mode(
        &mut self,
        range: Range<usize>,
        text: &str,
        mode: ViewMode,
    ) -> usize {
        let mut extra = 0;
        if mode == ViewMode::Wysiwyg
            && self.file_type.supports_markdown_features()
            && self.next_tail_patches.is_none()
            && !self.is_read_only()
            && self
                .content
                .get(range.clone())
                .is_some_and(|old| old != text)
        {
            let parsed = self.parsed();
            let reference = (!parsed.meta.ref_index.links.is_empty())
                .then(|| {
                    pairs_for_wysiwyg_edit(&self.content, &parsed, range.start).find(|pair| {
                        is_bracket_link(&self.content, pair)
                            && range.start >= pair.inner.start
                            && range.end <= pair.inner.end
                            && (!text.is_empty() || range != pair.inner)
                            && uses_label_as_reference_key(&self.content[pair.close_delim.clone()])
                    })
                })
                .flatten();
            if let Some(reference) = reference {
                let suffix =
                    link_suffix_after_label_change(&self.content, &parsed, &reference).into_owned();
                extra = suffix.len() - reference.close_delim.len();
                self.stage_tail_patches(vec![(reference.close_delim, suffix)]);
            }
        }
        self.edit(range, text);
        extra
    }

    /// Balanced Markdown for the current selection (for internal clipboard copy
    /// and cut). In Raw mode or non-Markdown files, returns exact raw bytes.
    pub fn selected_markdown_for_clipboard(&mut self) -> String {
        let range = self.selection_range();
        if range.is_empty() {
            return String::new();
        }
        if self.view_mode != ViewMode::Wysiwyg || !self.file_type.supports_markdown_features() {
            return self.selected_text();
        }
        let parsed = self.parsed();
        let Some(first_idx) = line_index_at_offset_or_ending(&parsed, range.start) else {
            return self.selected_text();
        };
        let Some(last_idx) = line_index_at_offset_or_ending(&parsed, range.end - 1) else {
            return self.selected_text();
        };
        let first = parsed.resolve_line(first_idx, &self.content);
        let last_owned;
        let last = if last_idx == first_idx {
            &first
        } else {
            last_owned = parsed.resolve_line(last_idx, &self.content);
            &last_owned
        };
        let multiline =
            multiline_pairs_at_edges(&self.content, &parsed, first_idx, &first, last_idx, last);
        balanced_markdown_for_range(&self.content, &parsed, range, &multiline)
    }

    /// Delete `range` safely in WYSIWYG mode: rewrites any partially overlapped
    /// inline formatting spans and links so no orphan markers survive, and
    /// renumbers ordered lists when items are removed.
    pub fn delete_wysiwyg_selection(&mut self, range: Range<usize>) {
        if range.is_empty() {
            return;
        }
        if self.view_mode == ViewMode::Wysiwyg
            && self.file_type.supports_markdown_features()
            && self.replace_wysiwyg_selection_impl(range.clone(), "", false, true)
        {
            return;
        }
        self.edit_removing(range);
    }

    /// Replace a WYSIWYG selection that overlaps inline markers or links by
    /// rewriting the surrounding spans so unselected text keeps its formats
    /// (`**He**Xld`, `[hel](url)rld`, etc.).
    pub(crate) fn replace_wysiwyg_selection(&mut self, range: Range<usize>, text: &str) -> bool {
        self.replace_wysiwyg_selection_impl(range, text, false, text.is_empty())
    }

    /// Replace a WYSIWYG selection with verbatim `text` (multi-line or Markdown
    /// paste) while cleanly closing/reopening any styled spans or links split by
    /// `range.start` or `range.end`.
    pub(super) fn replace_wysiwyg_selection_verbatim(
        &mut self,
        range: Range<usize>,
        text: &str,
    ) -> bool {
        self.replace_wysiwyg_selection_impl(range, text, true, false)
    }

    fn replace_wysiwyg_selection_impl(
        &mut self,
        mut range: Range<usize>,
        text: &str,
        verbatim_insert: bool,
        renumber_lists: bool,
    ) -> bool {
        let paste_breaks_span =
            verbatim_insert && text.contains(['\r', '\n']) && paste_breaks_paragraph(text);
        if range.end > self.content.len() || (range.is_empty() && !paste_breaks_span) {
            return false;
        }

        // Phase 1: Inspect overlapping links and styled spans on the endpoint lines.
        enum Plan {
            BalancedFragments {
                edit_range: Range<usize>,
                replacement: String,
                caret: usize,
                renumber_range: Range<usize>,
            },
            VerbatimBoundary {
                edit_range: Range<usize>,
                replacement: String,
                caret: usize,
            },
            SingleLineStyled {
                replace_start: usize,
                replace_end: usize,
                slices: Vec<StyledSlice>,
                in_bracket_link: bool,
            },
            MultiLineStyled {
                replace_start: usize,
                replace_end: usize,
                before: Vec<StyledSlice>,
                after: Vec<StyledSlice>,
                renumber_range: Range<usize>,
            },
        }

        let plan: Option<Plan> = 'plan: {
            let parsed = self.parsed();
            let first_idx = line_index_at_offset_or_ending(&parsed, range.start);
            let last_probe = range.end.saturating_sub(1).max(range.start);
            let last_idx = line_index_at_offset_or_ending(&parsed, last_probe);
            let (Some(first_idx), Some(last_idx)) = (first_idx, last_idx) else {
                return false;
            };
            let first_line_owned = parsed.resolve_line(first_idx, &self.content);
            let last_line_owned;
            let first_line = &first_line_owned;
            let last_line = if first_idx == last_idx {
                first_line
            } else {
                last_line_owned = parsed.resolve_line(last_idx, &self.content);
                &last_line_owned
            };
            let single_line = first_idx == last_idx;

            let multiline = multiline_pairs_at_edges(
                &self.content,
                &parsed,
                first_idx,
                first_line,
                last_idx,
                last_line,
            );
            if multiline.iter().any(|pair| {
                let clips_label = range.start < pair.inner.start || range.end > pair.inner.end;
                let touches_inner_edge =
                    range.start == pair.inner.start || range.end == pair.inner.end;
                partially_covers_pair(pair, &range)
                    && (paste_breaks_span
                        || clips_label
                        || (touches_inner_edge
                            && (pair.kind != InlineTagKind::Link || text.is_empty())))
            }) {
                let mut edit_range = range.clone();
                // Include any enclosing pairs at the edit boundaries so the
                // surviving fragments can carry their own balanced markup.
                loop {
                    let previous = edit_range.clone();
                    for pair in multiline
                        .iter()
                        .cloned()
                        .chain(first_line.inline_pairs())
                        .chain(last_line.inline_pairs())
                    {
                        if pair_overlaps(&pair, &edit_range) {
                            edit_range.start = edit_range.start.min(pair.open_delim.start);
                            edit_range.end = edit_range.end.max(pair.close_delim.end);
                        }
                    }
                    if previous == edit_range {
                        break;
                    }
                }
                let left = balanced_markdown_for_range(
                    &self.content,
                    &parsed,
                    edit_range.start..range.start,
                    &multiline,
                );
                let right = balanced_markdown_for_range(
                    &self.content,
                    &parsed,
                    range.end..edit_range.end,
                    &multiline,
                );
                let (replacement, caret_rel) = join_surviving_fragments(&left, &right, text);
                break 'plan Some(Plan::BalancedFragments {
                    caret: edit_range.start + caret_rel,
                    edit_range,
                    replacement,
                    renumber_range: range,
                });
            }

            // Find bracketed links touched by range.start or range.end.
            let start_link = first_line
                .inline_pairs()
                .chain(multiline.iter().cloned())
                .find(|p| {
                    p.kind == InlineTagKind::Link
                        && p.open_delim.start < range.end
                        && p.close_delim.end > range.start
                        && range.start >= p.open_delim.start
                        && range.start < p.close_delim.end
                });
            let end_link = last_line
                .inline_pairs()
                .chain(multiline.iter().cloned())
                .find(|p| {
                    p.kind == InlineTagKind::Link
                        && p.open_delim.start < range.end
                        && p.close_delim.end > range.start
                        && range.end > p.open_delim.start
                        && range.end <= p.close_delim.end
                });

            let same_link = match (&start_link, &end_link) {
                (Some(a), Some(b))
                    if a.open_delim.start == b.open_delim.start
                        && a.close_delim.end == b.close_delim.end =>
                {
                    Some(a.clone())
                }
                _ => None,
            };

            let mut link_range_expanded = false;
            let mut left_split_link: Option<InlinePair> = None;
            let mut right_split_link: Option<InlinePair> = None;
            let mut strictly_inside_bracket_link = false;
            let mut implicit_label = None;

            if range.is_empty()
                && !same_link.as_ref().is_some_and(|link| {
                    is_bracket_link(&self.content, link)
                        && range.start >= link.inner.start
                        && range.end <= link.inner.end
                })
            {
                return false;
            }

            if let Some(link) = same_link {
                if range.start >= link.inner.start && range.end <= link.inner.end {
                    if paste_breaks_span && is_bracket_link(&self.content, &link) {
                        // A block of pasted Markdown belongs between the
                        // surviving parts of the link label.
                        if range.start > link.inner.start {
                            left_split_link = Some(link.clone());
                        } else {
                            range.start = link.open_delim.start;
                            link_range_expanded = true;
                        }
                        if range.end < link.inner.end {
                            right_split_link = Some(link.clone());
                        } else {
                            range.end = link.close_delim.end;
                            link_range_expanded = true;
                        }
                    } else if text.is_empty()
                        && range.start <= link.inner.start
                        && range.end >= link.inner.end
                    {
                        // Deleting the entire visible label removes the whole link.
                        range = link.open_delim.start..link.close_delim.end;
                        link_range_expanded = true;
                    } else if text.is_empty()
                        && uses_label_as_reference_key(&self.content[link.close_delim.clone()])
                    {
                        let edit_range = link.open_delim.start..link.close_delim.end;
                        let outer_flags = enclosing_non_link_flags(first_line, &edit_range);
                        let left = rewrite_styled_subrange_minus(
                            &self.content,
                            &parsed,
                            first_line,
                            link.inner.start..range.start,
                            false,
                            outer_flags,
                        );
                        let right = rewrite_styled_subrange_minus(
                            &self.content,
                            &parsed,
                            first_line,
                            range.end..link.inner.end,
                            !left.is_empty(),
                            outer_flags,
                        );
                        let (label, caret_rel) = join_surviving_fragments(&left, &right, "");
                        let suffix = link_suffix_after_label_change(&self.content, &parsed, &link);
                        break 'plan Some(Plan::BalancedFragments {
                            caret: link.open_delim.end + caret_rel,
                            edit_range,
                            replacement: format!("[{label}{suffix}"),
                            renumber_range: range,
                        });
                    } else if is_bracket_link(&self.content, &link) {
                        strictly_inside_bracket_link = true;
                        if uses_label_as_reference_key(&self.content[link.close_delim.clone()]) {
                            implicit_label = Some(link);
                        }
                    }
                } else if range.start <= link.inner.start && range.end >= link.inner.end {
                    range =
                        range.start.min(link.open_delim.start)..range.end.max(link.close_delim.end);
                    link_range_expanded = true;
                } else {
                    if range.start > link.inner.start
                        && range.start < link.inner.end
                        && is_bracket_link(&self.content, &link)
                    {
                        left_split_link = Some(link.clone());
                        range.end = range.end.max(link.close_delim.end);
                    } else if range.end > link.inner.start
                        && range.end < link.inner.end
                        && is_bracket_link(&self.content, &link)
                    {
                        right_split_link = Some(link.clone());
                    }
                }
            } else {
                if let Some(link) = start_link {
                    if range.start > link.inner.start
                        && range.start < link.inner.end
                        && is_bracket_link(&self.content, &link)
                    {
                        left_split_link = Some(link);
                    } else if range.start <= link.inner.start {
                        range.start = range.start.min(link.open_delim.start);
                        link_range_expanded = true;
                    } else if range.start >= link.inner.end {
                        range.start = range.start.max(link.close_delim.end).min(range.end);
                        link_range_expanded = true;
                    }
                }
                if let Some(link) = end_link {
                    if range.end > link.inner.start
                        && range.end < link.inner.end
                        && is_bracket_link(&self.content, &link)
                    {
                        right_split_link = Some(link);
                    } else if range.end >= link.inner.end {
                        range.end = range.end.max(link.close_delim.end);
                        link_range_expanded = true;
                    } else if range.end <= link.inner.start {
                        range.end = range.end.min(link.open_delim.start).max(range.start);
                        link_range_expanded = true;
                    }
                }
            }

            // Also cover any link on first/last line whose inner is fully inside
            // range while its hidden `[` or `](url)` sticks out past an edge.
            if !strictly_inside_bracket_link {
                for line in [first_line, last_line] {
                    for p in line.inline_pairs() {
                        if p.kind == InlineTagKind::Link
                            && range.start <= p.inner.start
                            && range.end >= p.inner.end
                            && (range.start > p.open_delim.start || range.end < p.close_delim.end)
                        {
                            range.start = range.start.min(p.open_delim.start);
                            range.end = range.end.max(p.close_delim.end);
                            link_range_expanded = true;
                        }
                    }
                }
            }

            if left_split_link.is_some() || right_split_link.is_some() {
                let orig_range = range.clone();
                let (left_start, left_md) = if let Some(link) = left_split_link {
                    let outer_flags = enclosing_non_link_flags(
                        first_line,
                        &(link.open_delim.start..link.close_delim.end),
                    );
                    let mut start = link.open_delim.start;
                    for p in first_line.inline_pairs() {
                        if p.kind != InlineTagKind::Link
                            && p.open_delim.start <= link.open_delim.start
                            && p.close_delim.end >= link.close_delim.end
                        {
                            start = start.min(p.open_delim.start);
                        }
                    }
                    let glued = start > 0
                        && self.content[..start]
                            .chars()
                            .next_back()
                            .is_some_and(|c| !c.is_whitespace());
                    let prefix_inner = if start < link.open_delim.start {
                        rewrite_styled_subrange_minus(
                            &self.content,
                            &parsed,
                            first_line,
                            start..link.open_delim.start,
                            glued,
                            outer_flags,
                        )
                    } else {
                        String::new()
                    };
                    let inner_left = rewrite_styled_subrange_minus(
                        &self.content,
                        &parsed,
                        first_line,
                        link.inner.start..range.start,
                        false,
                        outer_flags,
                    );
                    let (open, close) = wrap_delimiters(&outer_flags);
                    let suffix = link_suffix_after_label_change(&self.content, &parsed, &link);
                    let md = format!("{open}{prefix_inner}[{inner_left}{suffix}{close}",);
                    (start, md)
                } else {
                    let (edge, slices) = boundary_styled_survivor(
                        &self.content,
                        &parsed,
                        first_line,
                        range.start,
                        true,
                    );
                    let glued = edge > 0
                        && self.content[..edge]
                            .chars()
                            .next_back()
                            .is_some_and(|c| !c.is_whitespace());
                    let md = if slices.is_empty() {
                        String::new()
                    } else {
                        render_styled_slices_with_selection_glued(&slices, glued).0
                    };
                    (edge, md)
                };

                let (right_end, right_md) = if let Some(link) = right_split_link {
                    let outer_flags = enclosing_non_link_flags(
                        last_line,
                        &(link.open_delim.start..link.close_delim.end),
                    );
                    let mut end = link.close_delim.end;
                    for p in last_line.inline_pairs() {
                        if p.kind != InlineTagKind::Link
                            && p.open_delim.start <= link.open_delim.start
                            && p.close_delim.end >= link.close_delim.end
                        {
                            end = end.max(p.close_delim.end);
                        }
                    }
                    let inner_right = rewrite_styled_subrange_minus(
                        &self.content,
                        &parsed,
                        last_line,
                        range.end..link.inner.end,
                        false,
                        outer_flags,
                    );
                    let suffix_inner = if end > link.close_delim.end {
                        rewrite_styled_subrange_minus(
                            &self.content,
                            &parsed,
                            last_line,
                            link.close_delim.end..end,
                            false,
                            outer_flags,
                        )
                    } else {
                        String::new()
                    };
                    let (open, close) = wrap_delimiters(&outer_flags);
                    let suffix = link_suffix_after_label_change(&self.content, &parsed, &link);
                    let md = format!("{open}[{inner_right}{suffix}{suffix_inner}{close}");
                    (end, md)
                } else {
                    let (edge, slices) = boundary_styled_survivor(
                        &self.content,
                        &parsed,
                        last_line,
                        range.end,
                        false,
                    );
                    let md = if slices.is_empty() {
                        String::new()
                    } else {
                        render_styled_slices_with_selection_glued(&slices, false).0
                    };
                    (edge, md)
                };

                let (replacement, caret_rel) = join_surviving_fragments(&left_md, &right_md, text);
                Some(Plan::BalancedFragments {
                    edit_range: left_start..right_end,
                    replacement,
                    caret: left_start + caret_rel,
                    renumber_range: orig_range,
                })
            } else if verbatim_insert {
                let escaped;
                let insertion = if strictly_inside_bracket_link && text.contains(['[', ']', '\\']) {
                    escaped = escape_unescaped_brackets(text);
                    escaped.as_str()
                } else {
                    text
                };
                if let Some(link) = implicit_label.as_ref().filter(|link| {
                    first_line.source_start() <= link.inner.start
                        && link.inner.end <= first_line.source_end()
                }) {
                    let outer_flags = enclosing_non_link_flags(
                        first_line,
                        &(link.open_delim.start..link.close_delim.end),
                    );
                    let left = rewrite_styled_subrange_minus(
                        &self.content,
                        &parsed,
                        first_line,
                        link.inner.start..range.start,
                        false,
                        outer_flags,
                    );
                    let right = rewrite_styled_subrange_minus(
                        &self.content,
                        &parsed,
                        first_line,
                        range.end..link.inner.end,
                        false,
                        outer_flags,
                    );
                    let (replacement, caret_rel) =
                        join_surviving_fragments(&left, &right, insertion);
                    break 'plan Some(Plan::VerbatimBoundary {
                        edit_range: link.inner.clone(),
                        replacement,
                        caret: link.inner.start + caret_rel,
                    });
                }
                let (left_edge, left_slices) =
                    boundary_styled_survivor(&self.content, &parsed, first_line, range.start, true);
                let (right_edge, right_slices) =
                    boundary_styled_survivor(&self.content, &parsed, last_line, range.end, false);
                if left_edge == range.start
                    && right_edge == range.end
                    && !link_range_expanded
                    && insertion == text
                {
                    None
                } else {
                    let glued = left_edge > 0
                        && self.content[..left_edge]
                            .chars()
                            .next_back()
                            .is_some_and(|c| !c.is_whitespace());
                    let left_md = if left_slices.is_empty() {
                        String::new()
                    } else {
                        render_styled_slices_with_selection_glued(&left_slices, glued).0
                    };
                    let right_md = if right_slices.is_empty() {
                        String::new()
                    } else {
                        render_styled_slices_with_selection_glued(&right_slices, false).0
                    };
                    let replacement = format!("{left_md}{insertion}{right_md}");
                    let caret = left_edge + left_md.len() + insertion.len();
                    Some(Plan::VerbatimBoundary {
                        edit_range: left_edge..right_edge,
                        replacement,
                        caret,
                    })
                }
            } else if single_line {
                let has_non_link = first_line.inline_pairs().any(|p| {
                    p.kind != InlineTagKind::Link
                        && p.open_delim.start < range.end
                        && p.close_delim.end > range.start
                });
                if !has_non_link && !link_range_expanded {
                    if strictly_inside_bracket_link && text.contains(['[', ']', '\\']) {
                        let escaped = escape_unescaped_brackets(text);
                        let caret = range.start + escaped.len();
                        Some(Plan::VerbatimBoundary {
                            edit_range: range,
                            replacement: escaped,
                            caret,
                        })
                    } else {
                        None
                    }
                } else if !has_non_link && link_range_expanded {
                    // Whole link was deleted/replaced with no surrounding styled spans.
                    let caret = range.start + text.len();
                    Some(Plan::BalancedFragments {
                        edit_range: range.clone(),
                        replacement: text.to_string(),
                        caret,
                        renumber_range: range,
                    })
                } else {
                    let group_pairs = collect_group_pairs(&parsed, &self.content, range.clone());
                    let mut replace_start = group_pairs
                        .iter()
                        .map(|p| p.open_delim.start)
                        .min()
                        .unwrap_or(range.start)
                        .min(range.start);
                    let mut replace_end = group_pairs
                        .iter()
                        .map(|p| span_close_end(&parsed, p))
                        .max()
                        .unwrap_or(range.end)
                        .max(range.end);
                    let skip: Vec<Range<usize>> = group_pairs
                        .iter()
                        .flat_map(|p| [p.open_delim.clone(), p.close_delim.clone()])
                        .collect();
                    let segs: Vec<AbsStyledSegment> = first_line.abs_styled_segments().collect();
                    let local_pairs: Vec<InlinePair> = first_line.inline_pairs().collect();
                    if let Some(link) = &implicit_label {
                        replace_start = replace_start.max(link.inner.start);
                        replace_end = replace_end.min(link.inner.end);
                    }
                    let mut slices = collect_rewrite_slices(
                        &self.content,
                        &local_pairs,
                        &segs,
                        replace_start..replace_end,
                        range.clone(),
                        &skip,
                        None,
                    );
                    if let Some(link) = &implicit_label {
                        let outer = enclosing_non_link_flags(
                            first_line,
                            &(link.open_delim.start..link.close_delim.end),
                        );
                        for slice in &mut slices {
                            slice.flags = subtract_flags(slice.flags, outer);
                        }
                    }
                    Some(Plan::SingleLineStyled {
                        replace_start,
                        replace_end,
                        slices,
                        in_bracket_link: strictly_inside_bracket_link,
                    })
                }
            } else {
                let (left_edge, before) =
                    boundary_styled_survivor(&self.content, &parsed, first_line, range.start, true);
                let (right_edge, after) =
                    boundary_styled_survivor(&self.content, &parsed, last_line, range.end, false);
                if left_edge == range.start && right_edge == range.end && !link_range_expanded {
                    None
                } else {
                    Some(Plan::MultiLineStyled {
                        replace_start: left_edge,
                        replace_end: right_edge,
                        before,
                        after,
                        renumber_range: range,
                    })
                }
            }
        };

        let Some(plan) = plan else {
            return false;
        };

        match plan {
            Plan::BalancedFragments {
                edit_range,
                replacement,
                caret,
                renumber_range,
            } => {
                if renumber_lists {
                    self.stage_renumber_for_removal(&renumber_range);
                }
                self.edit(edit_range, &replacement);
                self.caret.move_to(floor_boundary(&self.content, caret));
                self.pending_formats = ActiveFormats::default();
                self.refresh_cursor();
                true
            }
            Plan::VerbatimBoundary {
                edit_range,
                replacement,
                caret,
            } => {
                self.edit_text_in_mode(edit_range, &replacement, ViewMode::Wysiwyg);
                self.caret.move_to(floor_boundary(&self.content, caret));
                self.pending_formats = ActiveFormats::default();
                self.refresh_cursor();
                true
            }
            Plan::SingleLineStyled {
                replace_start,
                replace_end,
                slices,
                in_bracket_link,
            } => {
                let selected: Vec<&StyledSlice> = slices.iter().filter(|s| s.is_selected).collect();
                let typed_flags = if !selected.is_empty()
                    && selected.iter().all(|s| s.flags == selected[0].flags)
                {
                    selected[0].flags
                } else {
                    FormatFlags::default()
                };
                let mut before = Vec::new();
                let mut after = Vec::new();
                let mut saw_selected = false;
                for s in slices {
                    if s.is_selected {
                        saw_selected = true;
                    } else if !saw_selected {
                        before.push(s);
                    } else {
                        after.push(s);
                    }
                }
                if !saw_selected {
                    return false;
                }
                let insert = if text.is_empty() {
                    None
                } else {
                    let safe_text = escape_for_flags(text, &typed_flags, in_bracket_link);
                    Some(StyledSlice {
                        text: safe_text,
                        flags: typed_flags,
                        is_selected: true,
                    })
                };
                let glued_left = replace_start > 0
                    && self.content[..replace_start]
                        .chars()
                        .next_back()
                        .is_some_and(|c| !c.is_whitespace());
                let (rendered, caret_rel) = render_seam_slices(before, insert, after, glued_left);
                if renumber_lists {
                    self.stage_renumber_for_removal(&(replace_start..replace_end));
                }
                self.edit_text_in_mode(replace_start..replace_end, &rendered, ViewMode::Wysiwyg);
                self.caret
                    .move_to(floor_boundary(&self.content, replace_start + caret_rel));
                self.pending_formats = ActiveFormats::default();
                self.refresh_cursor();
                true
            }
            Plan::MultiLineStyled {
                replace_start,
                replace_end,
                before,
                after,
                renumber_range,
            } => {
                let insert = if text.is_empty() {
                    None
                } else {
                    Some(StyledSlice {
                        text: text.to_string(),
                        flags: FormatFlags::default(),
                        is_selected: true,
                    })
                };
                let glued_left = replace_start > 0
                    && self.content[..replace_start]
                        .chars()
                        .next_back()
                        .is_some_and(|c| !c.is_whitespace());
                let (rendered, caret_rel) = render_seam_slices(before, insert, after, glued_left);
                if renumber_lists {
                    self.stage_renumber_for_removal(&renumber_range);
                }
                self.edit(replace_start..replace_end, &rendered);
                self.caret
                    .move_to(floor_boundary(&self.content, replace_start + caret_rel));
                self.pending_formats = ActiveFormats::default();
                self.refresh_cursor();
                true
            }
        }
    }

    /// Inspect the bracketed inline or reference link containing `offset`.
    pub fn editable_link_at(&mut self, offset: usize) -> Option<EditableLink> {
        if !self.file_type.supports_markdown_features() {
            return None;
        }
        let parsed = self.parsed();
        let idx = parsed.line_index_at(offset)?;
        let line = parsed.resolve_line(idx, &self.content);
        let contains_offset = |p: &InlinePair| {
            is_bracket_link(&self.content, p)
                && offset >= p.open_delim.start
                && offset <= p.close_delim.end
        };
        let pair = line.inline_pairs().find(contains_offset).or_else(|| {
            multiline_pairs_on_line(&self.content, &parsed, idx, &line)
                .into_iter()
                .find(contains_offset)
        })?;
        let close_slice = link_source(&self.content, &parsed, pair.close_delim.clone());
        let (url, title_tail) = if let Some(inner) = close_slice
            .strip_prefix("](")
            .and_then(|suffix| suffix.strip_suffix(')'))
        {
            let trimmed = inner.trim_start();
            if let Some(after_lt) = trimmed.strip_prefix('<') {
                let gt = after_lt.find('>')?;
                (after_lt[..gt].to_string(), after_lt[gt + 1..].to_string())
            } else {
                let split_at = trimmed
                    .find(|c: char| c.is_ascii_whitespace())
                    .unwrap_or(trimmed.len());
                (
                    trimmed[..split_at].to_string(),
                    trimmed[split_at..].to_string(),
                )
            }
        } else {
            let url = parsed
                .overlapping_line_span(pair.inner.clone(), 0)
                .find_map(|idx| {
                    let line = parsed.resolve_line(idx, &self.content);
                    line.link_hits_arc()?.iter().find_map(|(range, url)| {
                        let range = range.to_abs(line.source_start());
                        (range.start >= pair.inner.start && range.end <= pair.inner.end)
                            .then(|| url.to_string())
                    })
                })?;
            (url, String::new())
        };
        let label_range = pair.open_delim.end..pair.close_delim.start;
        Some(EditableLink {
            full_range: pair.open_delim.start..pair.close_delim.end,
            label: link_source(&self.content, &parsed, label_range.clone()).into_owned(),
            label_range,
            url,
            title_tail,
        })
    }

    /// Update an existing link's label and destination URL in one undo step.
    /// If `new_url` is empty, unwraps the link back to plain `new_label`.
    pub fn update_link(
        &mut self,
        full_range: Range<usize>,
        new_label: &str,
        new_url: &str,
    ) -> bool {
        if self.is_read_only() || full_range.end > self.content.len() {
            return false;
        }
        let existing = self
            .editable_link_at(full_range.start)
            .filter(|link| link.full_range == full_range);
        let label = new_label.trim_matches(['\r', '\n']);
        let url = new_url.trim();
        let unchanged_label = existing.as_ref().filter(|link| link.label == label);
        if !url.is_empty() && unchanged_label.is_some_and(|link| link.url == url) {
            return false;
        }
        let (replacement, caret) = if url.is_empty() {
            let plain =
                unchanged_label.map_or(label, |link| &self.content[link.label_range.clone()]);
            (plain.to_string(), full_range.start + plain.len())
        } else {
            let safe_label = if let Some(link) = unchanged_label {
                self.content[link.label_range.clone()].to_string()
            } else if label.is_empty() {
                url.to_string()
            } else {
                escape_unescaped_brackets(label)
            };
            let formatted_url = if url
                .contains(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '<' | '>'))
            {
                format!("<{}>", url.replace(['<', '>'], ""))
            } else {
                url.to_string()
            };
            let suffix = existing
                .as_ref()
                .filter(|link| link.url == url)
                .and_then(|link| {
                    let suffix = &self.content[link.label_range.end..full_range.end];
                    if suffix == "]" || suffix.starts_with("][") {
                        Some(if uses_label_as_reference_key(suffix) {
                            format!("][{}]", link.label)
                        } else {
                            suffix.to_string()
                        })
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| {
                    let title_tail = existing
                        .as_ref()
                        .map_or("", |link| link.title_tail.as_str());
                    format!("]({formatted_url}{title_tail})")
                });
            let caret = full_range.start + 1 + safe_label.len();
            (format!("[{safe_label}{suffix}"), caret)
        };
        self.history.seal();
        self.edit(full_range, &replacement);
        self.caret.move_to(floor_boundary(&self.content, caret));
        self.pending_formats = ActiveFormats::default();
        self.refresh_cursor();
        true
    }
}

/// Escape any unescaped `[` or `]` so the link label stays balanced inside
/// `[...]`, while keeping inline code spans, linked images `![alt](url)`, and
/// trailing backslash escapes intact.
pub(super) fn escape_unescaped_brackets(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            if i + 1 < bytes.len() {
                let ch_len = s[i + 1..].chars().next().map_or(1, char::len_utf8);
                out.push_str(&s[i..i + 1 + ch_len]);
                i += 1 + ch_len;
            } else {
                // Trailing unescaped `\` would escape the link's closing `]`.
                out.push_str("\\\\");
                i += 1;
            }
            continue;
        }
        if b == b'`' {
            let tick_start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            let width = i - tick_start;
            let mut cur = i;
            let mut closed = None;
            while cur < bytes.len() {
                if bytes[cur] == b'`' {
                    let s_pos = cur;
                    while cur < bytes.len() && bytes[cur] == b'`' {
                        cur += 1;
                    }
                    if cur - s_pos == width {
                        closed = Some(cur);
                        break;
                    }
                } else {
                    cur += 1;
                }
            }
            let end = closed.unwrap_or(i);
            out.push_str(&s[tick_start..end]);
            i = end;
            continue;
        }
        if b == b'!' && bytes.get(i + 1) == Some(&b'[') {
            if let Some(close_alt) = find_unescaped_close_bracket(bytes, i + 1) {
                if bytes.get(close_alt + 1) == Some(&b'(') {
                    if let Some(close_paren) = find_unescaped_close_paren(bytes, close_alt + 1) {
                        out.push_str(&s[i..close_paren + 1]);
                        i = close_paren + 1;
                        continue;
                    }
                }
            }
        }
        if b == b'[' || b == b']' {
            out.push('\\');
            out.push(b as char);
            i += 1;
            continue;
        }
        let ch = s[i..].chars().next().expect("valid utf8");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn find_unescaped_close_bracket(bytes: &[u8], open: usize) -> Option<usize> {
    let mut i = open + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'[' => return None,
            b']' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

fn find_unescaped_close_paren(bytes: &[u8], open: usize) -> Option<usize> {
    let mut i = open + 1;
    let mut depth = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            b'\n' | b'\r' => return None,
            _ => i += 1,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wysiwyg_tab(md: &str) -> DocumentTab {
        let mut tab = DocumentTab::new("t".into(), "note.md".into(), md.to_string(), None, None);
        tab.set_view_mode(ViewMode::Wysiwyg);
        tab
    }

    fn display(tab: &mut DocumentTab) -> String {
        let parsed = tab.parsed();
        (0..parsed.lines.len())
            .map(|i| {
                parsed
                    .resolve_line(i, &tab.content)
                    .display_text(&tab.content)
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn type_text(tab: &mut DocumentTab, text: &str) {
        let range = tab.selection_range();
        tab.insert_text_in_mode(range, text, ViewMode::Wysiwyg);
    }

    #[test]
    fn delete_wysiwyg_selection_across_bold_and_plain_places_caret_at_seam() {
        let mut tab = wysiwyg_tab("**Hello** world");
        // Select "llo** wo" (bytes 4..12)
        tab.caret.range = 4..12;
        tab.smart_backspace_in_mode(ViewMode::Wysiwyg);
        assert_eq!(tab.content, "**He**rld");
        assert_eq!(display(&mut tab), "Herld");
        // Caret should land right at the seam between `He` and `rld` (not at end of `rld`).
        assert!(
            tab.cursor_offset() == 4 || tab.cursor_offset() == 6,
            "unexpected caret {}",
            tab.cursor_offset()
        );
        // Typing right after Backspace inserts between `He` and `rld`.
        type_text(&mut tab, "X");
        assert_eq!(display(&mut tab), "HeXrld");
    }

    #[test]
    fn delete_forward_across_bold_and_italic_preserves_both_styles() {
        let mut tab = wysiwyg_tab("**Hello** *world*");
        // Select "llo** *wo" (bytes 4..13)
        tab.caret.range = 4..13;
        tab.delete_forward_in_mode(ViewMode::Wysiwyg);
        assert_eq!(display(&mut tab), "Herld");
        assert!(!tab.content.contains("***"));
        let parsed = tab.parsed();
        let line0 = parsed.resolve_line(0, &tab.content);
        assert!(line0.inline_pairs().any(|p| p.kind == InlineTagKind::Bold));
        assert!(line0
            .inline_pairs()
            .any(|p| p.kind == InlineTagKind::Italic));
    }

    #[test]
    fn delete_across_multiline_styled_spans_leaves_zero_orphan_markers() {
        let mut tab = wysiwyg_tab("**Hello** world\nfoo *bar* baz");
        // Select from `llo` (offset 4) through `ba` inside `*bar*` (offset 23)
        let ba_end = tab.content.find("r*").unwrap();
        tab.caret.range = 4..ba_end;
        tab.delete_wysiwyg_selection(4..ba_end);
        assert_eq!(display(&mut tab), "Her baz");
        // Re-parsing must not leak any raw `*` into display text.
        assert!(!display(&mut tab).contains('*'));
    }

    #[test]
    fn delete_across_strike_and_highlight_preserves_remaining_spans() {
        let mut tab = wysiwyg_tab("~~strike~~ ==mark==");
        // Select "ike~~ ==ma"
        let start = tab.content.find("ike").unwrap();
        let end = tab.content.find("rk==").unwrap();
        tab.caret.range = start..end;
        tab.delete_wysiwyg_selection(start..end);
        assert_eq!(display(&mut tab), "strrk");
        assert!(!display(&mut tab).contains('~'));
        assert!(!display(&mut tab).contains('='));
    }

    #[test]
    fn word_and_line_deletes_stay_span_safe() {
        let mut tab = wysiwyg_tab("hello **world**");
        let mid = tab.content.find("ld**").unwrap();
        tab.place(mid, false);
        tab.delete_to_line_start();
        assert_eq!(tab.content, "**ld**");
        assert_eq!(display(&mut tab), "ld");

        let mut tab2 = wysiwyg_tab("**hello** world");
        tab2.place(4, false); // after "**he"
        tab2.delete_to_line_end();
        assert_eq!(tab2.content, "**he**");
        assert_eq!(display(&mut tab2), "he");

        let mut tab3 = wysiwyg_tab("**foo bar** baz");
        let bar_start = tab3.content.find("bar").unwrap();
        tab3.place(bar_start, false);
        tab3.delete_word_right();
        assert!(!display(&mut tab3).contains('*'));
    }

    #[test]
    fn link_partial_delete_left_right_full_and_two_links() {
        // Left split: delete "ee [do" from "see [docs](https://a.com) now"
        let mut tab = wysiwyg_tab("see [docs](https://a.com) now");
        let start = 1; // after "s"
        let end = tab.content.find("cs]").unwrap();
        tab.caret.range = start..end;
        tab.delete_wysiwyg_selection(start..end);
        assert_eq!(tab.content, "s[cs](https://a.com) now");
        assert_eq!(display(&mut tab), "scs now");

        // Right split: delete "cs](https://a.com) n"
        let mut tab2 = wysiwyg_tab("see [docs](https://a.com) now");
        let start2 = tab2.content.find("cs]").unwrap();
        let end2 = tab2.content.find("ow").unwrap();
        tab2.caret.range = start2..end2;
        tab2.delete_wysiwyg_selection(start2..end2);
        assert_eq!(tab2.content, "see [do](https://a.com)ow");
        assert_eq!(display(&mut tab2), "see doow");

        // Full label deletion removes the entire link (no empty `[](url)` zombie)
        let mut tab3 = wysiwyg_tab("see [docs](https://a.com) now");
        let l_start = tab3.content.find("docs").unwrap();
        let l_end = l_start + 4;
        tab3.caret.range = l_start..l_end;
        tab3.delete_wysiwyg_selection(l_start..l_end);
        assert_eq!(tab3.content, "see  now");
        assert!(!tab3.content.contains("https://a.com"));

        // Across two links: keep left tail of first and right tail of second
        let mut tab4 = wysiwyg_tab("[one](https://1.com) and [two](https://2.com)");
        let s4 = tab4.content.find("ne]").unwrap();
        let e4 = tab4.content.find("o](").unwrap();
        tab4.caret.range = s4..e4;
        tab4.delete_wysiwyg_selection(s4..e4);
        assert_eq!(tab4.content, "[o](https://1.com)[o](https://2.com)");
        assert_eq!(display(&mut tab4), "oo");
    }

    #[test]
    fn deleting_into_link_destination_consumes_the_entire_closing_delimiter() {
        let mut tab = wysiwyg_tab("[hello](url) next");
        tab.set_view_mode(ViewMode::Raw);
        tab.place(3, false);
        tab.place(8, true);
        tab.set_view_mode(ViewMode::Wysiwyg);

        tab.smart_backspace_in_mode(ViewMode::Wysiwyg);
        assert_eq!(tab.content, "[he](url) next");
        assert_eq!(display(&mut tab), "he next");

        tab.undo();
        assert_eq!(tab.content, "[hello](url) next");
    }

    #[test]
    fn bracket_paste_and_typing_preserve_the_link_destination() {
        for (range, expected) in [
            (2..5, "[la\\]bl](url)"),
            (1..6, "[a\\]b](url)"),
            (2..2, "[la\\]babel](url)"),
        ] {
            let mut tab = wysiwyg_tab("[label](url)");
            tab.paste_text_in_mode(range, "a]b", ViewMode::Wysiwyg);
            assert_eq!(tab.content, expected);
            assert_eq!(tab.editable_link_at(2).unwrap().url, "url");
        }

        let mut tab = wysiwyg_tab("[label](url)");
        tab.place(2, false);
        type_text(&mut tab, "[");
        assert_eq!(tab.content, "[l\\[abel](url)");
        assert_eq!(display(&mut tab), "l[abel");
    }

    #[test]
    fn link_edge_trailing_backslash_keeps_the_closing_bracket_active() {
        for paste in [false, true] {
            let mut tab = wysiwyg_tab("[label](url)");
            if paste {
                tab.paste_text_in_mode(6..6, "\\", ViewMode::Wysiwyg);
            } else {
                tab.insert_text_in_mode(6..6, "\\", ViewMode::Wysiwyg);
            }
            assert_eq!(tab.content, r"[label\\](url)");
            assert_eq!(tab.editable_link_at(2).unwrap().url, "url");
        }
        let mut tab = wysiwyg_tab("[label](url)");
        tab.paste_text_in_mode(1..6, "replacement\\", ViewMode::Wysiwyg);
        assert_eq!(tab.content, r"[replacement\\](url)");
    }

    #[test]
    fn link_edge_paragraph_paste_keeps_only_complete_links() {
        for (range, expected) in [
            (1..6, "first\n\nsecond"),
            (3..4, "[la](url)first\n\nsecond[el](url)"),
            (3..3, "[la](url)first\n\nsecond[bel](url)"),
        ] {
            let mut tab = wysiwyg_tab("[label](url)");
            tab.paste_text_in_mode(range, "first\n\nsecond", ViewMode::Wysiwyg);
            assert_eq!(tab.content, expected);
            assert!(tab.undo());
            assert_eq!(tab.content, "[label](url)");
        }
    }

    #[test]
    fn link_edge_text_edits_keep_implicit_reference_targets_and_carets() {
        for suffix in ["[]", ""] {
            let original = format!("[foo]{suffix}\n\n[foo]: https://example.test");
            for (expected_label, expected_caret, operation) in [
                ("fxoo", 3, "type"),
                ("bar", 4, "paste"),
                ("fo", 2, "backspace"),
                ("oo", 1, "delete"),
            ] {
                let mut tab = wysiwyg_tab(&original);
                match operation {
                    "type" => tab.insert_text_in_mode(2..2, "x", ViewMode::Wysiwyg),
                    "paste" => tab.paste_text_in_mode(1..4, "bar", ViewMode::Wysiwyg),
                    "backspace" => {
                        tab.place(3, false);
                        tab.smart_backspace_in_mode(ViewMode::Wysiwyg);
                    }
                    "delete" => {
                        tab.place(1, false);
                        tab.delete_forward_in_mode(ViewMode::Wysiwyg);
                    }
                    _ => unreachable!(),
                }
                assert_eq!(
                    tab.content,
                    format!("[{expected_label}][foo]\n\n[foo]: https://example.test"),
                    "{operation}"
                );
                assert_eq!(tab.cursor_offset(), expected_caret, "{operation}");
                assert_eq!(tab.editable_link_at(2).unwrap().url, "https://example.test");
                assert!(tab.undo());
                assert_eq!(tab.content, original);
            }

            let mut tab = wysiwyg_tab(&original);
            tab.insert_text_in_mode(2..2, "x", ViewMode::Raw);
            assert!(tab.content.starts_with(&format!("[fxoo]{suffix}\n")));
        }

        let mut tab = wysiwyg_tab("**[foo][]**\n\n[foo]: https://example.test");
        tab.paste_text_in_mode(3..6, "a]b", ViewMode::Wysiwyg);
        assert_eq!(
            tab.content,
            "**[a\\]b][foo]**\n\n[foo]: https://example.test"
        );
        assert_eq!(tab.editable_link_at(4).unwrap().url, "https://example.test");
    }

    #[test]
    fn link_edge_brackets_are_escaped_inside_multiline_links() {
        let original = "[first\nlabel](url)";
        let mut tab = wysiwyg_tab(original);
        tab.paste_text_in_mode(3..3, "]", ViewMode::Wysiwyg);
        assert_eq!(tab.content, "[fi\\]rst\nlabel](url)");
        assert_eq!(tab.editable_link_at(2).unwrap().url, "url");

        let mut tab = wysiwyg_tab(original);
        let at = original.find("bel").unwrap();
        tab.insert_text_in_mode(at..at, "[", ViewMode::Wysiwyg);
        assert_eq!(tab.content, "[first\nla\\[bel](url)");
        assert_eq!(tab.editable_link_at(at).unwrap().url, "url");

        let mut tab = wysiwyg_tab("[label](url)");
        tab.paste_text_in_mode(1..6, "first\nsecond", ViewMode::Wysiwyg);
        assert_eq!(tab.content, "[first\nsecond](url)");
        assert_eq!(tab.editable_link_at(2).unwrap().url, "url");
    }

    #[test]
    fn multiline_span_edge_paragraph_paste_keeps_balanced_bold() {
        for (ending, pasted_ending) in [("\n", "\n"), ("\r\n", "\r\n"), ("\r", "\n")] {
            let original = format!("**line 1{ending}line 2**");
            let mut tab = wysiwyg_tab(&original);
            tab.paste_text_in_mode(6..7, "\n\n", ViewMode::Wysiwyg);
            assert_eq!(
                tab.content,
                format!("**line**{pasted_ending}{pasted_ending}**1**{ending}**line 2**")
            );
            assert!(tab.undo());
            assert_eq!(tab.content, original);

            let mut tab = wysiwyg_tab(&original);
            tab.paste_text_in_mode(5..5, "\n\n", ViewMode::Wysiwyg);
            assert_eq!(
                tab.content,
                format!("**lin**{pasted_ending}{pasted_ending}**e 1**{ending}**line 2**")
            );
        }
    }

    #[test]
    fn typing_underscore_and_bracket_escapes_inside_matching_spans() {
        let mut tab = wysiwyg_tab("_hello_");
        tab.place(3, false); // "_he|llo_"
        type_text(&mut tab, "_");
        assert_eq!(tab.content, "_he\\_llo_");
        assert_eq!(display(&mut tab), "he_llo");
        let parsed = tab.parsed();
        assert!(parsed
            .resolve_line(0, &tab.content)
            .inline_pairs()
            .any(|p| p.kind == InlineTagKind::Italic));

        let mut tab2 = wysiwyg_tab("__hello__");
        tab2.place(4, false); // "__he|llo__"
        type_text(&mut tab2, "_");
        assert_eq!(tab2.content, "__he\\_llo__");
        assert_eq!(display(&mut tab2), "he_llo");
        let parsed2 = tab2.parsed();
        assert!(parsed2
            .resolve_line(0, &tab2.content)
            .inline_pairs()
            .any(|p| p.kind == InlineTagKind::Bold));

        let mut tab3 = wysiwyg_tab("[hello](https://a.com)");
        tab3.place(6, false); // "[hello|](https://a.com)"
        type_text(&mut tab3, "]");
        assert_eq!(tab3.content, "[hello\\]](https://a.com)");
        assert_eq!(display(&mut tab3), "hello]");
    }

    #[test]
    fn selected_markdown_for_clipboard_balances_partial_spans_and_links() {
        // Partial bold
        let mut tab = wysiwyg_tab("**Hello** world");
        tab.caret.range = 4..7; // "llo"
        assert_eq!(tab.selected_markdown_for_clipboard(), "**llo**");

        // Partial bold + plain
        tab.caret.range = 4..12; // "llo** wo"
        assert_eq!(tab.selected_markdown_for_clipboard(), "**llo** wo");

        // Raw mode keeps raw bytes untouched
        tab.set_view_mode(ViewMode::Raw);
        assert_eq!(tab.selected_markdown_for_clipboard(), "llo** wo");

        // Cross-span bold + italic
        let mut tab2 = wysiwyg_tab("**Hello** *world*");
        tab2.caret.range = 4..13; // "llo** *wo"
        assert_eq!(tab2.selected_markdown_for_clipboard(), "**llo** *wo*");

        // Partial link
        let mut tab3 = wysiwyg_tab("see [hello world](https://a.com)");
        let w_start = tab3.content.find("world").unwrap();
        tab3.caret.range = w_start..w_start + 5;
        assert_eq!(
            tab3.selected_markdown_for_clipboard(),
            "[world](https://a.com)"
        );

        // Multi-line partial spans
        let mut tab4 = wysiwyg_tab("**Hello**\n*world*");
        let end4 = tab4.content.find("rld").unwrap();
        tab4.caret.range = 4..end4;
        assert_eq!(tab4.selected_markdown_for_clipboard(), "**llo**\n*wo*");
    }

    #[test]
    fn clipping_a_multiline_span_keeps_balanced_markdown() {
        let original = "**line 1\nline 2** tail";
        let mut tab = wysiwyg_tab(original);
        tab.caret.range = 0..6;
        assert_eq!(tab.selected_markdown_for_clipboard(), "**line**");
        tab.caret.range = 2..14;
        assert_eq!(
            tab.selected_markdown_for_clipboard(),
            "**line 1**\n**line** "
        );

        tab.delete_wysiwyg_selection(6..original.find(" tail").unwrap());
        assert_eq!(tab.content, "**line** tail");
        assert!(tab.undo());
        tab.delete_wysiwyg_selection(0..original.find("2**").unwrap());
        assert_eq!(tab.content, "**2** tail");

        let original = "> **line 1\r\n> line 2** tail";
        let mut tab = wysiwyg_tab(original);
        tab.caret.range = 0..original.find(" 2**").unwrap();
        assert_eq!(
            tab.selected_markdown_for_clipboard(),
            "> **line 1**\r\n> **line**"
        );
    }

    #[test]
    fn reference_link_splits_keep_the_original_definition_key() {
        for suffix in ["[]", ""] {
            let original = format!("[foo bar]{suffix} tail\n\n[foo bar]: https://original.test");
            let mut tab = wysiwyg_tab(&original);
            tab.caret.range = 1..4;
            assert_eq!(tab.selected_markdown_for_clipboard(), "[foo][foo bar]");

            for end in [original.find(']').unwrap(), original.find(" tail").unwrap()] {
                let mut tab = wysiwyg_tab(&original);
                tab.delete_wysiwyg_selection(4..end);
                assert_eq!(
                    tab.content,
                    "[foo][foo bar] tail\n\n[foo bar]: https://original.test"
                );
                assert_eq!(
                    tab.editable_link_at(2).unwrap().url,
                    "https://original.test"
                );
                assert!(tab.undo());
                assert_eq!(tab.content, original);
            }
        }
    }

    #[test]
    fn editing_a_reference_link_preserves_the_shared_definition() {
        let mut tab =
            wysiwyg_tab("[foo bar][] and [other][foo bar]\n\n[foo bar]: https://original.test");
        let link = tab.editable_link_at(2).unwrap();
        assert!(tab.update_link(link.full_range, "new label", &link.url));
        assert!(tab
            .content
            .starts_with("[new label][foo bar] and [other][foo bar]"));

        let link = tab.editable_link_at(2).unwrap();
        assert!(tab.update_link(link.full_range, "new label", "https://new.test"));
        assert_eq!(
            tab.content,
            "[new label](https://new.test) and [other][foo bar]\n\n[foo bar]: https://original.test"
        );
    }

    #[test]
    fn boundary_safe_paste_closes_and_reopens_split_spans() {
        // Multi-line paste over partial bold + plain
        let mut tab = wysiwyg_tab("**Hello** world");
        tab.paste_text_in_mode(4..12, "A\nB", ViewMode::Wysiwyg);
        assert_eq!(tab.content, "**He**A\nBrld");
        assert_eq!(display(&mut tab), "HeA\nBrld");

        // Markdown paste containing `=` (highlight) over partial bold + plain
        let mut tab2 = wysiwyg_tab("**Hello** world");
        tab2.paste_text_in_mode(4..12, "==hi== ", ViewMode::Wysiwyg);
        assert_eq!(tab2.content, "**He**==hi== rld");
        assert_eq!(display(&mut tab2), "Hehi rld");
    }

    #[test]
    fn editable_link_at_and_update_link_preserve_title_and_wrap_spaces() {
        let mut tab = wysiwyg_tab("see [docs](https://a.com \"Guide\") now");
        let link = tab.editable_link_at(6).expect("link at caret");
        assert_eq!(link.label, "docs");
        assert_eq!(link.url, "https://a.com");
        assert_eq!(link.title_tail, " \"Guide\"");

        assert!(tab.update_link(link.full_range.clone(), "api [v2]", "https://b.com/a b"));
        assert_eq!(
            tab.content,
            "see [api \\[v2\\]](<https://b.com/a b> \"Guide\") now"
        );
        assert_eq!(display(&mut tab), "see api [v2] now");

        // Unlinking removes markup and keeps label
        let link2 = tab.editable_link_at(6).expect("updated link");
        assert!(tab.update_link(link2.full_range, "plain docs", ""));
        assert_eq!(tab.content, "see plain docs now");
    }

    /// `&caps;`, `&nvle;` and `&nang;` decode to text with the same byte length
    /// as the entity, which once made the caret land inside a character.
    #[test]
    fn same_length_entities_navigate_select_and_delete_atomically() {
        for (entity, decoded) in [
            ("&caps;", "\u{2229}\u{FE00}"),
            ("&nvle;", "\u{2264}\u{20D2}"),
            ("&nang;", "\u{2220}\u{20D2}"),
        ] {
            let md = format!("a {entity} b");
            let end = 2 + entity.len();
            let mut tab = wysiwyg_tab(&md);
            assert_eq!(display(&mut tab), format!("a {decoded} b"));

            tab.place(2, false);
            tab.move_right_in_mode(false, ViewMode::Wysiwyg);
            assert_eq!(tab.cursor_offset(), end, "{entity}");
            tab.move_left_in_mode(false, ViewMode::Wysiwyg);
            assert_eq!(tab.cursor_offset(), 2, "{entity}");

            tab.move_right_in_mode(true, ViewMode::Wysiwyg);
            assert_eq!(tab.selection_range(), 2..end, "{entity}");
            assert_eq!(tab.selected_visible_text(), decoded, "{entity}");
            assert_eq!(tab.selected_markdown_for_clipboard(), entity, "{entity}");

            for inside in 3..end {
                tab.place(inside, false);
                let at = tab.cursor_offset();
                assert!(at == 2 || at == end, "{entity}: placed at {inside} -> {at}");
                // Selecting from any caret position must slice on char boundaries.
                tab.move_right_in_mode(true, ViewMode::Wysiwyg);
                let _ = tab.selected_visible_text();
            }

            tab.place(end, false);
            tab.smart_backspace_in_mode(ViewMode::Wysiwyg);
            assert_eq!(tab.content, "a  b", "{entity}");

            let mut tab = wysiwyg_tab(&md);
            tab.place(2, false);
            tab.delete_forward_in_mode(ViewMode::Wysiwyg);
            assert_eq!(tab.content, "a  b", "{entity}");
        }
    }

    #[test]
    fn flanking_space_split_formatted_link_crlf_and_code_in_link_edge_cases() {
        // 1. Deleting/copying half of a bold span peels flanking spaces cleanly (no `**hello **`).
        let mut t1 = wysiwyg_tab("**hello world**");
        t1.caret.range = 2..8; // "hello "
        assert_eq!(t1.selected_markdown_for_clipboard(), "**hello** ");
        t1.delete_wysiwyg_selection(8..13); // delete "world"
        assert_eq!(t1.content, "**hello** ");
        assert_eq!(display(&mut t1), "hello ");

        let mut t1b = wysiwyg_tab("**hello world**");
        t1b.delete_wysiwyg_selection(2..7); // delete "hello"
        assert_eq!(t1b.content, " **world**");
        assert_eq!(display(&mut t1b), " world");

        // 2. Formatted link split preserves surrounding text inside outer span & avoids double-wrap.
        let mut t2 = wysiwyg_tab("**see [hello world](https://a.com) now**");
        let e_start = t2.content.find("e [").unwrap();
        let w_start = t2.content.find("world").unwrap();
        t2.delete_wysiwyg_selection(e_start..w_start);
        assert_eq!(t2.content, "**se[world](https://a.com) now**");
        assert_eq!(display(&mut t2), "seworld now");

        let mut t2b = wysiwyg_tab("**[hello world](https://a.com)**");
        let h_start = t2b.content.find("hello").unwrap();
        t2b.caret.range = h_start..h_start + 5;
        assert_eq!(
            t2b.selected_markdown_for_clipboard(),
            "**[hello](https://a.com)**"
        );

        // 3. CRLF line-ending selection and LF trailing-newline selection.
        let mut crlf = wysiwyg_tab("**Hello**\r\n*world*");
        crlf.caret.range = 4..11; // "llo**\r\n"
        assert_eq!(crlf.selected_markdown_for_clipboard(), "**llo**\r\n");
        crlf.delete_wysiwyg_selection(4..11);
        assert!(!crlf.content.contains("llo"));
        assert!(crlf.content.starts_with("**He**"));

        let mut lf = wysiwyg_tab("**Hello**\n*world*");
        lf.caret.range = 4..10; // "llo**\n"
        assert_eq!(lf.selected_markdown_for_clipboard(), "**llo**\n");

        // 4. `editable_link_at` / `update_link` preserve formatted labels, linked images, trailing `\`, and `<` URLs.
        let mut fmt_link = wysiwyg_tab("[**bold**](https://a.com)");
        let ed = fmt_link.editable_link_at(4).expect("formatted link");
        assert_eq!(ed.label, "**bold**");
        assert!(fmt_link.update_link(ed.full_range, &ed.label, "https://b.com"));
        assert_eq!(fmt_link.content, "[**bold**](https://b.com)");

        let mut img_link = wysiwyg_tab("[![alt](img.png)](https://a.com)");
        let ied = img_link.editable_link_at(3).expect("linked image");
        assert!(img_link.update_link(ied.full_range, &ied.label, "https://b.com"));
        assert_eq!(img_link.content, "[![alt](img.png)](https://b.com)");

        let mut trail_link = wysiwyg_tab("[a](https://a.com)");
        let ted = trail_link.editable_link_at(1).expect("link");
        assert!(trail_link.update_link(ted.full_range, "foo\\", "https://a.com/<x>"));
        assert_eq!(trail_link.content, "[foo\\\\](<https://a.com/x>)");

        // 5. Typing inside code span wrapped by link/bold picks Code (re-fencing ticks, literal `*`/`]`).
        let mut code_link = wysiwyg_tab("[`code`](https://a.com)");
        code_link.place(4, false); // inside `code`
        type_text(&mut code_link, "`");
        assert_eq!(code_link.content, "[``co`de``](https://a.com)");
        type_text(&mut code_link, "]");
        assert!(!code_link.content.contains("\\]"));

        let mut code_bold = wysiwyg_tab("**`ab`**");
        code_bold.place(4, false);
        type_text(&mut code_bold, "*");
        assert_eq!(code_bold.content, "**`a*b`**");
    }

    #[test]
    fn html_entity_1step_navigation_atomic_delete_and_decoded_copy() {
        // "a &mdash; b": bytes 0='a', 1=' ', 2..9="&mdash;", 9=' ', 10='b'
        let mut tab = wysiwyg_tab("a &mdash; b");
        assert_eq!(display(&mut tab), "a — b");

        // 1-step Right & Left navigation over `&mdash;`
        tab.place(2, false);
        tab.move_right_in_mode(false, ViewMode::Wysiwyg);
        assert_eq!(tab.cursor_offset(), 9);
        tab.move_left_in_mode(false, ViewMode::Wysiwyg);
        assert_eq!(tab.cursor_offset(), 2);

        // Shift+Right selects the entire `&mdash;` atomically, and copy gives decoded text + raw MD.
        tab.move_right_in_mode(true, ViewMode::Wysiwyg);
        assert_eq!(tab.selection_range(), 2..9);
        assert_eq!(tab.selected_visible_text(), "—");
        assert_eq!(tab.selected_markdown_for_clipboard(), "&mdash;");

        // Clicking/placing strictly inside `&mdash;` snaps to the nearer edge.
        tab.place(4, false);
        assert_eq!(tab.cursor_offset(), 2);
        tab.place(7, false);
        assert_eq!(tab.cursor_offset(), 9);

        // Atomic Backspace removes `&mdash;` in one keypress.
        tab.place(9, false);
        tab.smart_backspace_in_mode(ViewMode::Wysiwyg);
        assert_eq!(tab.content, "a  b");
        assert_eq!(tab.cursor_offset(), 2);

        // Atomic Delete removes `&mdash;` in one keypress.
        let mut tab2 = wysiwyg_tab("a &mdash; b");
        tab2.place(2, false);
        tab2.delete_forward_in_mode(ViewMode::Wysiwyg);
        assert_eq!(tab2.content, "a  b");
        assert_eq!(tab2.cursor_offset(), 2);

        // Entity as sole content of bold span: Backspace & Delete remove the whole `**&mdash;**`.
        let mut tab3 = wysiwyg_tab("**&mdash;**");
        tab3.place(tab3.content.len(), false);
        tab3.smart_backspace_in_mode(ViewMode::Wysiwyg);
        assert_eq!(tab3.content, "");

        let mut tab4 = wysiwyg_tab("**&mdash;**");
        tab4.place(0, false);
        tab4.delete_forward_in_mode(ViewMode::Wysiwyg);
        assert_eq!(tab4.content, "");

        // Raw mode keeps raw byte-by-byte navigation & editing.
        let mut tab5 = wysiwyg_tab("a &mdash; b");
        tab5.set_view_mode(ViewMode::Raw);
        tab5.place(2, false);
        tab5.move_right_in_mode(false, ViewMode::Raw);
        assert_eq!(tab5.cursor_offset(), 3);
    }

    #[test]
    fn html_entity_word_nav_word_delete_select_word_and_mode_switch_snap() {
        // Ctrl+Right / Ctrl+Left must cross `&mdash;` without getting trapped.
        let mut tab = wysiwyg_tab("a &mdash; b");
        tab.place(2, false);
        tab.move_word_right(false);
        assert_eq!(tab.cursor_offset(), 9);
        tab.move_word_left(false);
        assert_eq!(tab.cursor_offset(), 2);

        // Ctrl+Delete / Ctrl+Backspace remove `&mdash;` atomically.
        let mut del_r = wysiwyg_tab("a &mdash; b");
        del_r.place(2, false);
        del_r.delete_word_right();
        assert_eq!(del_r.content, "a  b");

        let mut del_l = wysiwyg_tab("a &mdash; b");
        del_l.place(9, false);
        del_l.delete_word_left();
        assert_eq!(del_l.content, "a  b");

        // Compound word `&eacute;lan` ("élan") steps and selects as one whole word.
        let mut word = wysiwyg_tab("go &eacute;lan now");
        word.place(3, false);
        word.move_word_right(false);
        assert_eq!(word.cursor_offset(), 14);
        word.move_word_left(false);
        assert_eq!(word.cursor_offset(), 3);
        word.place(3, false);
        word.select_word();
        assert_eq!(word.selection_range(), 3..14);
        assert_eq!(word.selected_visible_text(), "\u{e9}lan");

        // Partial raw range inside an entity must not emit the full decoded glyph in visible_text.
        word.caret.range = 4..10; // "eacute"
        assert_eq!(word.selected_visible_text(), "eacute");
        assert_eq!(word.selected_markdown_for_clipboard(), "eacute");

        // Switching Raw -> WYSIWYG with caret mid-entity snaps to an edge so Delete is atomic.
        let mut mode_tab = wysiwyg_tab("a &mdash; b");
        mode_tab.set_view_mode(ViewMode::Raw);
        mode_tab.place(5, false); // inside `&mdash;` (2..9)
        mode_tab.set_view_mode(ViewMode::Wysiwyg);
        assert!(mode_tab.cursor_offset() == 2 || mode_tab.cursor_offset() == 9);

        let mut mid_del = wysiwyg_tab("a &mdash; b");
        mid_del.caret.move_to(5);
        mid_del.delete_forward_in_mode(ViewMode::Wysiwyg);
        assert_eq!(mid_del.content, "a  b");
    }
}
