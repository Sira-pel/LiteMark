//! Phase 3 rich parsing passes:
//! 1. Document-level link reference definition (`[ref]: url`) & footnote (`[^1]: note`) index.
//! 2. Multi-line inline spans across soft line breaks (`**bold\ncontinued**`, `[link\ntext](url)`).

use super::*;
use std::collections::{HashMap, HashSet};

/// Document-level index of link reference definitions and footnote definitions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RefIndex {
    /// Normalized CommonMark link reference label -> destination URL (first definition wins).
    pub(crate) links: HashMap<String, Arc<str>>,
    /// Defined footnote labels (e.g. `"1"`, `"note"`).
    pub(crate) footnotes: HashSet<String>,
    /// Sorted line indices of every accepted link-reference or footnote definition line.
    pub(crate) def_lines: Vec<u32>,
}

impl RefIndex {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.links.is_empty() && self.footnotes.is_empty()
    }

    #[inline]
    pub(crate) fn defs_equal(&self, other: &Self) -> bool {
        self.links == other.links && self.footnotes == other.footnotes
    }

    /// When `new` defines exactly the same labels and footnotes and only some
    /// destinations changed, the `(old, new)` URL pairs that changed. Which
    /// references resolve depends only on the labels, so such an edit can be
    /// applied by swapping URLs instead of re-parsing every line.
    ///
    /// On success, `new` keeps this index's `Arc` for every unchanged URL, so
    /// resolved lines (which share those `Arc`s) stay pointer-equal to it.
    pub(crate) fn url_only_changes(&self, new: &mut Self) -> Option<Vec<(Arc<str>, Arc<str>)>> {
        if self.links.len() != new.links.len()
            || self.footnotes != new.footnotes
            || !self.links.keys().all(|label| new.links.contains_key(label))
        {
            return None;
        }
        let mut changes = Vec::new();
        for (label, old_url) in &self.links {
            let new_url = new.links.get_mut(label).expect("checked above");
            if old_url == new_url {
                *new_url = Arc::clone(old_url);
            } else {
                changes.push((Arc::clone(old_url), Arc::clone(new_url)));
            }
        }
        Some(changes)
    }
}

/// Point every resolved reference link that uses one of the `old` URLs of
/// `changes` at its `new` URL. Reference links share the index's `Arc`, so a
/// pointer match never touches an inline link that merely has the same text.
pub(crate) fn patch_ref_urls(lines: &mut [ParsedLine], changes: &[(Arc<str>, Arc<str>)]) {
    if changes.is_empty() {
        return;
    }
    let replacement = |url: &Arc<str>| {
        changes
            .iter()
            .find(|(old, _)| Arc::ptr_eq(old, url))
            .map(|(_, new)| Arc::clone(new))
    };
    for line in lines {
        let Some(inline) = line.inline.as_deref_mut() else {
            continue;
        };
        let Some(hits) = &inline.link_hits else {
            continue;
        };
        if !hits.iter().any(|(_, url)| replacement(url).is_some()) {
            continue;
        }
        let patched: LineLinkHits = hits
            .iter()
            .map(|(range, url)| (*range, replacement(url).unwrap_or_else(|| Arc::clone(url))))
            .collect();
        inline.link_hits = Some(patched);
    }
}

/// CommonMark §4.7 link reference label normalization: trim surrounding
/// whitespace, collapse internal whitespace runs to a single ASCII space, and
/// Unicode case-fold (`to_lowercase`).
pub(crate) fn normalize_ref_label(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_ws = false;
    for ch in raw.trim().chars() {
        if ch.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            in_ws = false;
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

/// Fast filter for lines that might be a link reference definition or footnote
/// definition (up to 3 leading columns, starts with `[`, contains `]:`).
#[inline]
pub(crate) fn is_ref_def_candidate(line: &str) -> bool {
    let (indent_bytes, indent_cols) = split_indent(line);
    if indent_cols > 3 {
        return false;
    }
    let rest = &line[indent_bytes..];
    rest.starts_with('[') && rest.contains("]:")
}

/// Parse a single-line CommonMark link reference definition:
/// `[label]: destination` or `[label]: <destination> "optional title"`.
pub(crate) fn parse_link_ref_def(line: &str) -> Option<(String, String)> {
    let (indent_bytes, indent_cols) = split_indent(line);
    if indent_cols > 3 {
        return None;
    }
    let rest = &line[indent_bytes..];
    if !rest.starts_with('[') || rest.starts_with("[^") {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut i = 1usize;
    let mut non_ws = false;
    let mut chars = 0usize;
    let mut close = None;
    while i < bytes.len() {
        if chars >= 999 {
            return None;
        }
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => {
                non_ws = true;
                chars += 2;
                i += 2;
            }
            b'[' => return None,
            b']' => {
                close = Some(i);
                break;
            }
            b' ' | b'\t' => {
                chars += 1;
                i += 1;
            }
            _ => {
                non_ws = true;
                chars += 1;
                i += 1;
            }
        }
    }
    let close = close?;
    if !non_ws || bytes.get(close + 1) != Some(&b':') {
        return None;
    }
    let raw_label = &rest[1..close];
    let mut pos = close + 2;
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    if pos >= bytes.len() {
        return None;
    }
    let (dest, after_dest) = if bytes[pos] == b'<' {
        let start = pos + 1;
        let mut j = start;
        let mut end_gt = None;
        while j < bytes.len() {
            match bytes[j] {
                b'\\' if j + 1 < bytes.len() => j += 2,
                b'>' => {
                    end_gt = Some(j);
                    break;
                }
                b'<' | b'\n' | b'\r' => return None,
                _ => j += 1,
            }
        }
        let end_gt = end_gt?;
        (&rest[start..end_gt], end_gt + 1)
    } else {
        let start = pos;
        let mut j = start;
        let mut paren_depth = 0usize;
        while j < bytes.len() {
            let b = bytes[j];
            if b == b'\\' && j + 1 < bytes.len() {
                j += 2;
                continue;
            }
            if b <= 0x20 || b == 0x7f {
                break;
            }
            match b {
                b'(' => {
                    paren_depth += 1;
                    if paren_depth > 32 {
                        return None;
                    }
                    j += 1;
                }
                b')' => {
                    if paren_depth == 0 {
                        return None;
                    }
                    paren_depth -= 1;
                    j += 1;
                }
                _ => j += 1,
            }
        }
        if paren_depth != 0 || j == start {
            return None;
        }
        (&rest[start..j], j)
    };
    if dest.is_empty() {
        return None;
    }
    let mut tail = after_dest;
    let ws_start = tail;
    while tail < bytes.len() && matches!(bytes[tail], b' ' | b'\t') {
        tail += 1;
    }
    if tail < bytes.len() {
        // Optional title requires separating whitespace after destination.
        if tail == ws_start {
            return None;
        }
        let closer = match bytes[tail] {
            b'"' => b'"',
            b'\'' => b'\'',
            b'(' => b')',
            _ => return None,
        };
        tail += 1;
        let mut closed_title = false;
        while tail < bytes.len() {
            if bytes[tail] == b'\\' && tail + 1 < bytes.len() {
                tail += 2;
                continue;
            }
            if closer == b')' && bytes[tail] == b'(' {
                return None;
            }
            if bytes[tail] == closer {
                tail += 1;
                closed_title = true;
                break;
            }
            tail += 1;
        }
        if !closed_title {
            return None;
        }
        while tail < bytes.len() && matches!(bytes[tail], b' ' | b'\t') {
            tail += 1;
        }
        if tail < bytes.len() {
            return None;
        }
    }
    let norm = normalize_ref_label(raw_label);
    if norm.is_empty() {
        return None;
    }
    Some((norm, dest.to_string()))
}

/// Parse a footnote definition line (`[^label]: ...`), returning `label`.
pub(crate) fn parse_footnote_def(line: &str) -> Option<String> {
    let (indent_bytes, indent_cols) = split_indent(line);
    if indent_cols > 3 {
        return None;
    }
    let rest = &line[indent_bytes..];
    if !rest.starts_with("[^") {
        return None;
    }
    let label_len = footnote_label_byte_len(&rest[2..])?;
    if rest.as_bytes().get(2 + label_len) != Some(&b':') {
        return None;
    }
    // `label_len` includes the closing `]`.
    let label = &rest[2..2 + label_len - 1];
    Some(label.to_string())
}

/// Build the document-level [`RefIndex`] from classified lines.
///
/// Link reference definitions and footnote definitions inside code blocks,
/// frontmatter, tables, headings, lists, or blockquotes are ignored; link
/// reference definitions cannot interrupt an open paragraph (CommonMark §4.7).
pub(crate) fn build_ref_index(lines: &[ParsedLine], text: &str) -> RefIndex {
    let mut index = RefIndex::default();
    let mut prev_is_prose_para = false;
    for line in lines {
        if line.kind != LineKind::Paragraph || line.quote_depth != 0 {
            prev_is_prose_para = false;
            continue;
        }
        let raw = &text[line.source.clone()];
        if is_ref_def_candidate(raw) {
            if let Some(label) = parse_footnote_def(raw) {
                index.footnotes.insert(label);
                index.def_lines.push(line.line_index);
                prev_is_prose_para = false;
                continue;
            }
            if !prev_is_prose_para {
                if let Some((label, url)) = parse_link_ref_def(raw) {
                    index.links.entry(label).or_insert_with(|| Arc::from(url));
                    index.def_lines.push(line.line_index);
                    prev_is_prose_para = false;
                    continue;
                }
            }
        }
        prev_is_prose_para = true;
    }
    index
}

/// Apply resolved reference links (`[text][ref]`, `[ref][]`, `[ref]`) and
/// footnote references (`[^1]`) on top of `pulldown-cmark`'s inline output.
pub(crate) fn apply_ref_links_and_footnotes(
    input: &str,
    base: usize,
    ref_index: &RefIndex,
    blocked_ranges: &[std::ops::Range<usize>],
    raw_hidden: &mut Vec<std::ops::Range<usize>>,
    inline_pairs: &mut Vec<InlinePair>,
    styled_segments: &mut Vec<RawStyledSegment>,
) {
    if ref_index.is_empty() || !input.as_bytes().contains(&b'[') {
        return;
    }
    let bytes = input.as_bytes();
    let mut blocked_list: Vec<std::ops::Range<usize>> = blocked_ranges.to_vec();
    for p in inline_pairs.iter() {
        if matches!(p.kind, InlineTagKind::Code | InlineTagKind::Link) {
            blocked_list.push(p.open_delim.start..p.close_delim.end);
        }
    }
    let blocked = merge_ranges(blocked_list);
    let is_blocked = |abs_pos: usize| -> bool {
        let after = blocked.partition_point(|b| b.start <= abs_pos);
        after > 0 && blocked[after - 1].end > abs_pos
    };

    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'[' || is_escaped_at(bytes, i) || is_blocked(base + i) {
            i += 1;
            continue;
        }
        // Images `![alt][ref]`, `![alt][]`, and `![alt]` are not links.
        if i > 0 && bytes[i - 1] == b'!' && !is_escaped_at(bytes, i - 1) {
            if let Some(close_alt) = find_matching_close_bracket(bytes, i) {
                if bytes.get(close_alt + 1) == Some(&b'[') {
                    if let Some(close_ref) = find_simple_close_bracket(bytes, close_alt + 1) {
                        let ref_slice = &input[close_alt + 2..close_ref];
                        let key = if ref_slice.is_empty() {
                            normalize_ref_label(&input[i + 1..close_alt])
                        } else {
                            normalize_ref_label(ref_slice)
                        };
                        if ref_index.links.contains_key(&key) {
                            i = close_ref + 1;
                            continue;
                        }
                    }
                } else {
                    let key = normalize_ref_label(&input[i + 1..close_alt]);
                    if ref_index.links.contains_key(&key) {
                        i = close_alt + 1;
                        continue;
                    }
                }
            }
            i += 1;
            continue;
        }

        // 1. Footnote reference `[^label]` (not followed by `:` definition syntax).
        if !ref_index.footnotes.is_empty() && bytes.get(i + 1) == Some(&b'^') {
            if let Some(label_len) = footnote_label_byte_len(&input[i + 2..]) {
                let close_bracket = i + 2 + label_len - 1;
                let after = close_bracket + 1;
                if bytes.get(after) != Some(&b':') && !is_blocked(base + close_bracket) {
                    let label = &input[i + 2..close_bracket];
                    if ref_index.footnotes.contains(label) {
                        // Hide `^` so `[^1]` displays cleanly as `[1]`, styled as a code pill.
                        let caret_abs = (base + i + 1)..(base + i + 2);
                        raw_hidden.push(caret_abs.clone());
                        apply_style_range(
                            styled_segments,
                            (base + i)..(base + i + 1),
                            raw_hidden,
                            |s| s.code = true,
                        );
                        apply_style_range(
                            styled_segments,
                            (base + i + 2)..(base + after),
                            raw_hidden,
                            |s| s.code = true,
                        );
                        i = after;
                        continue;
                    }
                }
            }
        }

        // 2. Reference link: `[text][ref]`, `[ref][]`, or shortcut `[ref]`.
        if !ref_index.links.is_empty() {
            if let Some(close_label) = find_matching_close_bracket(bytes, i) {
                if close_label > i + 1 && !is_blocked(base + close_label) {
                    let label_slice = &input[i + 1..close_label];
                    let next = bytes.get(close_label + 1).copied();
                    let matched: Option<(usize, Arc<str>)> = match next {
                        Some(b'(') | Some(b':') => None,
                        Some(b'[') => {
                            if let Some(close_ref) =
                                find_simple_close_bracket(bytes, close_label + 1)
                            {
                                let ref_slice = &input[close_label + 2..close_ref];
                                let key = if ref_slice.is_empty() {
                                    normalize_ref_label(label_slice)
                                } else {
                                    normalize_ref_label(ref_slice)
                                };
                                ref_index
                                    .links
                                    .get(&key)
                                    .map(|url| (close_ref + 1, Arc::clone(url)))
                            } else {
                                None
                            }
                        }
                        _ => {
                            let key = normalize_ref_label(label_slice);
                            ref_index
                                .links
                                .get(&key)
                                .map(|url| (close_label + 1, Arc::clone(url)))
                        }
                    };
                    if let Some((link_end, url)) = matched {
                        let open_d = (base + i)..(base + i + 1);
                        let inner = (base + i + 1)..(base + close_label);
                        let close_d = (base + close_label)..(base + link_end);
                        raw_hidden.push(open_d.clone());
                        raw_hidden.push(close_d.clone());
                        inline_pairs.push(InlinePair::new(
                            InlineTagKind::Link,
                            open_d,
                            inner.clone(),
                            close_d,
                        ));
                        apply_style_range(styled_segments, inner, raw_hidden, |s| {
                            s.link_url = Some(Arc::clone(&url));
                        });
                        i = link_end;
                        continue;
                    }
                }
            }
        }

        i += 1;
    }
}

/// Find the closing `]` matching `[` at `open`, skipping backslash escapes and
/// inline code spans while allowing balanced inner `[...]`.
fn find_matching_close_bracket(bytes: &[u8], open: usize) -> Option<usize> {
    let mut i = open + 1;
    let mut depth = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'`' => {
                let tick_start = i;
                while i < bytes.len() && bytes[i] == b'`' {
                    i += 1;
                }
                let width = i - tick_start;
                let mut cur = i;
                let mut closed = None;
                while cur < bytes.len() {
                    if bytes[cur] == b'`' {
                        let s = cur;
                        while cur < bytes.len() && bytes[cur] == b'`' {
                            cur += 1;
                        }
                        if cur - s == width {
                            closed = Some(cur);
                            break;
                        }
                    } else {
                        cur += 1;
                    }
                }
                if let Some(end) = closed {
                    i = end;
                }
            }
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// Find the closing `]` of a reference label `[ref]` (no nested unescaped `[`).
fn find_simple_close_bracket(bytes: &[u8], open: usize) -> Option<usize> {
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

/// Apply `apply_fn` to every visible sub-range of `span`, splitting existing
/// styled segments and creating new segments for uncovered visible gaps.
fn apply_style_range(
    styled_segments: &mut Vec<RawStyledSegment>,
    span: std::ops::Range<usize>,
    raw_hidden: &[std::ops::Range<usize>],
    mut apply_fn: impl FnMut(&mut RawStyledSegment),
) {
    if span.end <= span.start {
        return;
    }
    let hidden = merge_ranges(
        raw_hidden
            .iter()
            .filter(|h| h.start < span.end && h.end > span.start)
            .cloned()
            .collect(),
    );

    // 1. Split and style any existing segments overlapping `span`.
    let mut rebuilt = Vec::with_capacity(styled_segments.len() + 2);
    let mut covered: Vec<std::ops::Range<usize>> = Vec::new();
    for s in styled_segments.drain(..) {
        if s.source.start < span.end && s.source.end > span.start {
            if s.source.start < span.start {
                rebuilt.push(RawStyledSegment {
                    source: s.source.start..span.start,
                    ..s.clone()
                });
            }
            let mid_start = s.source.start.max(span.start);
            let mid_end = s.source.end.min(span.end);
            if mid_end > mid_start {
                let mut mid = s.clone();
                mid.source = mid_start..mid_end;
                apply_fn(&mut mid);
                covered.push(mid_start..mid_end);
                rebuilt.push(mid);
            }
            if s.source.end > span.end {
                rebuilt.push(RawStyledSegment {
                    source: span.end..s.source.end,
                    ..s
                });
            }
        } else {
            rebuilt.push(s);
        }
    }

    // 2. Fill uncovered visible gaps inside `span` (skipping hidden markers).
    covered.extend(hidden);
    let occupied = merge_ranges(covered);
    let mut cur = span.start;
    for occ in occupied {
        if occ.end <= cur {
            continue;
        }
        if occ.start >= span.end {
            break;
        }
        let gap_end = occ.start.min(span.end);
        if gap_end > cur {
            let mut seg = RawStyledSegment {
                source: cur..gap_end,
                bold: false,
                italic: false,
                underline: false,
                strike: false,
                highlight: false,
                code: false,
                link_url: None,
            };
            apply_fn(&mut seg);
            rebuilt.push(seg);
        }
        cur = cur.max(occ.end);
    }
    if cur < span.end {
        let mut seg = RawStyledSegment {
            source: cur..span.end,
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            highlight: false,
            code: false,
            link_url: None,
        };
        apply_fn(&mut seg);
        rebuilt.push(seg);
    }

    rebuilt.sort_by_key(|s| s.source.start);
    styled_segments.reserve(rebuilt.len());
    for s in rebuilt {
        if let Some(last) = styled_segments.last_mut() {
            if last.source.end == s.source.start
                && last.bold == s.bold
                && last.italic == s.italic
                && last.underline == s.underline
                && last.strike == s.strike
                && last.highlight == s.highlight
                && last.code == s.code
                && last.link_url == s.link_url
            {
                last.source.end = s.source.end;
                continue;
            }
        }
        styled_segments.push(s);
    }
}

/// Re-resolve single-line inline syntax on lines containing `[` whenever a
/// non-empty [`RefIndex`] is present (or when definitions were edited/removed).
pub(crate) fn resolve_ref_lines(
    lines: &mut [ParsedLine],
    text: &str,
    range: std::ops::Range<usize>,
    ref_index: &RefIndex,
    scratch: &mut InlineScratch,
) {
    let start = range.start.min(lines.len());
    let end = range.end.min(lines.len());
    for idx in start..end {
        let raw_line = &text[lines[idx].source.clone()];
        let bytes = raw_line.as_bytes();
        if !bytes.contains(&b'[') && !bytes.contains(&b']') && lines[idx].link_hits_arc().is_none()
        {
            continue;
        }
        match &lines[idx].kind {
            LineKind::Empty
            | LineKind::CodeFence { .. }
            | LineKind::CodeLine
            | LineKind::HorizontalRule
            | LineKind::Frontmatter { .. }
            | LineKind::TableDelimiter => continue,
            LineKind::TableRow { .. } => {
                let pending = PendingInline {
                    line_idx: idx,
                    extra_hidden: None,
                    allow_hard_break: false,
                };
                resolve_pending_inline(&mut lines[idx], raw_line, &pending, ref_index, scratch);
                continue;
            }
            LineKind::Heading { .. }
            | LineKind::Paragraph
            | LineKind::Blockquote
            | LineKind::ListItem { .. } => {}
        }
        let allow_hard_break = matches!(
            lines[idx].kind,
            LineKind::Paragraph | LineKind::Blockquote | LineKind::ListItem { .. }
        ) && lines.get(idx + 1).is_some_and(|next| {
            let next_raw = &text[next.source.clone()];
            if lines[idx].quote_depth > 0 {
                strip_blockquote_markers(next_raw, 3)
                    .map(|(_, q)| !next_raw[q..].trim().is_empty())
                    .unwrap_or(false)
            } else {
                !next_raw.trim().is_empty()
            }
        });
        let extra_hidden = if matches!(lines[idx].kind, LineKind::Heading { .. }) {
            let content_end = lines[idx].content_end as usize;
            (content_end < raw_line.len()).then(|| LineRange::from_rel(content_end..raw_line.len()))
        } else {
            None
        };
        // Restore full `content_end` on non-heading lines so hard-break `\` is re-checked cleanly.
        if !matches!(lines[idx].kind, LineKind::Heading { .. }) {
            lines[idx].content_end = raw_line.len() as u32;
        }
        let pending = PendingInline {
            line_idx: idx,
            extra_hidden,
            allow_hard_break,
        };
        resolve_pending_inline(&mut lines[idx], raw_line, &pending, ref_index, scratch);
    }
}

/// Longest soft-break chain (consecutive paragraph / quote lines with no blank
/// line between them) whose inline spans may cross line breaks. Longer chains
/// keep per-line inline parsing, so an edit never has to re-read more than
/// this many lines on either side of it.
pub(crate) const MAX_SOFT_RUN_LINES: usize = 64;

/// Structural check (without needing `text`) whether `cur` could be a
/// soft-break paragraph continuation of `prev`. Used by incremental
/// `apply_edit` to avoid splitting a multi-line paragraph at `restart` or
/// `resync`.
#[inline]
pub(crate) fn could_be_para_continuation(prev: &ParsedLine, cur: &ParsedLine) -> bool {
    let prev_ok = matches!(
        prev.kind,
        LineKind::Paragraph | LineKind::Blockquote | LineKind::ListItem { .. }
    );
    if !prev_ok || prev.quote_depth != cur.quote_depth {
        return false;
    }
    if prev.quote_depth == 0 {
        matches!(cur.kind, LineKind::Paragraph)
    } else {
        matches!(cur.kind, LineKind::Blockquote)
    }
}

fn is_soft_para_start(line: &ParsedLine, text: &str) -> bool {
    if !matches!(
        line.kind,
        LineKind::Paragraph | LineKind::Blockquote | LineKind::ListItem { .. }
    ) {
        return false;
    }
    if is_image_candidate_line(line, text) {
        return false;
    }
    let raw = &text[line.source.clone()];
    let body_start = (line.prefix_len as usize).min(raw.len());
    if raw[body_start..].trim().is_empty() {
        return false;
    }
    if line.kind == LineKind::Paragraph
        && line.quote_depth == 0
        && is_ref_def_candidate(raw)
        && (parse_footnote_def(raw).is_some() || parse_link_ref_def(raw).is_some())
    {
        return false;
    }
    true
}

fn is_soft_para_continuation(prev: &ParsedLine, cur: &ParsedLine, text: &str) -> bool {
    if !could_be_para_continuation(prev, cur) || is_image_candidate_line(cur, text) {
        return false;
    }
    let raw = &text[cur.source.clone()];
    let body_start = (cur.prefix_len as usize).min(raw.len());
    if raw[body_start..].trim().is_empty() {
        return false;
    }
    if cur.quote_depth == 0 && is_ref_def_candidate(raw) && parse_footnote_def(raw).is_some() {
        return false;
    }
    true
}

/// Fast check: true when a line has at least one visible (non-hidden, non-code)
/// byte that could participate in a cross-line inline span (`*`, `_`, `` ` ``,
/// `~`, `=`, `[`, `]`, `<`).
fn line_has_unconsumed_inline_trigger(line: &ParsedLine, text: &str) -> bool {
    let raw = &text[line.source.clone()];
    let bytes = raw.as_bytes();
    let body_start = (line.prefix_len as usize).min(bytes.len());
    if body_start >= bytes.len() {
        return false;
    }
    // Quick SIMD-like scan before checking hidden ranges.
    let has_any = bytes[body_start..]
        .iter()
        .any(|&b| matches!(b, b'*' | b'_' | b'`' | b'~' | b'=' | b'[' | b']' | b'<'));
    if !has_any {
        return false;
    }
    let pairs = line.line_inline_pairs();
    let is_consumed_or_code = |pos: usize| -> bool {
        let p = pos as u32;
        for pair in pairs {
            if pair.kind == InlineTagKind::Code && p >= pair.inner.start && p < pair.inner.end {
                return true;
            }
            if (p >= pair.open_delim.start && p < pair.open_delim.end)
                || (p >= pair.close_delim.start && p < pair.close_delim.end)
            {
                return true;
            }
        }
        false
    };
    let mut i = body_start;
    while i < bytes.len() {
        let b = bytes[i];
        if matches!(b, b'*' | b'_' | b'`' | b'~' | b'=' | b'[' | b']' | b'<')
            && !is_escaped_at(bytes, i)
            && !is_consumed_or_code(i)
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Resolve multi-line inline spans across soft line breaks for all soft-break
/// paragraph runs overlapping `range` (e.g., `**bold\ncontinued**`,
/// `[link\ntext](url)`, `> *quoted\n> italic*`).
pub(crate) fn resolve_multiline_inline_paragraphs(
    lines: &mut [ParsedLine],
    text: &str,
    range: std::ops::Range<usize>,
    ref_index: &RefIndex,
    scratch: &mut InlineScratch,
) {
    let len = lines.len();
    if len < 2 || range.start >= range.end {
        return;
    }
    let limit = range.end.min(len);
    // Expand backwards to the top of the enclosing soft-break chain, but never
    // more than `MAX_SOFT_RUN_LINES` lines: a longer chain is never resolved,
    // so the walk can stop there and cost stays local to the edit.
    let mut i = range.start.min(len);
    let mut long = false;
    while i > 0 && is_soft_para_continuation(&lines[i - 1], &lines[i], text) {
        if range.start - i >= MAX_SOFT_RUN_LINES {
            long = true;
            break;
        }
        i -= 1;
    }
    while i < limit {
        // `i` is the top of a chain (or inside a chain already known to be long).
        let chain_start = i;
        let mut end = i + 1;
        while end < len && is_soft_para_continuation(&lines[end - 1], &lines[end], text) {
            end += 1;
            if end - chain_start > MAX_SOFT_RUN_LINES {
                long = true;
            }
            if long && end >= limit {
                break;
            }
        }
        i = end;
        if std::mem::take(&mut long) {
            continue;
        }
        let Some(run_start) = (chain_start..end).find(|&k| is_soft_para_start(&lines[k], text))
        else {
            continue;
        };
        let run_end = end;
        if run_end - run_start < 2 {
            continue;
        }
        // Only run the multi-line pass if at least two lines have unconsumed
        // delimiter/link trigger bytes (zero cost for normal prose paragraphs).
        let trigger_lines = (run_start..run_end)
            .filter(|&k| line_has_unconsumed_inline_trigger(&lines[k], text))
            .take(2)
            .count();
        if trigger_lines < 2 {
            continue;
        }
        reparse_paragraph_run(lines, text, run_start..run_end, ref_index, scratch);
    }
}

fn join_paragraph_run(
    lines: &[ParsedLine],
    text: &str,
    run: std::ops::Range<usize>,
) -> (String, Vec<(usize, usize, usize, usize)>) {
    let mut joined = String::new();
    let mut spans: Vec<(usize, usize, usize, usize)> = Vec::with_capacity(run.len());
    for k in run.clone() {
        let raw_line = &text[lines[k].source.clone()];
        let mut body_start = (lines[k].prefix_len as usize).min(raw_line.len());
        // Avoid leading 4-space indentation on the first line triggering
        // indented-code parsing inside `pulldown-cmark`.
        if k == run.start {
            let trimmed = raw_line[body_start..].trim_start_matches([' ', '\t']);
            body_start = raw_line.len() - trimmed.len();
        }
        if !spans.is_empty() {
            joined.push('\n');
        }
        let j_start = joined.len();
        joined.push_str(&raw_line[body_start..]);
        let j_end = joined.len();
        spans.push((k, body_start, j_start, j_end));
    }
    (joined, spans)
}

/// Cross-line [`InlinePair`]s (with document-absolute byte offsets) for any
/// soft-break paragraph runs overlapping `range`.
pub(crate) fn multiline_inline_pairs_for_lines(
    lines: &[ParsedLine],
    text: &str,
    range: std::ops::Range<usize>,
    ref_index: &RefIndex,
) -> Vec<InlinePair> {
    let mut out = Vec::new();
    let len = lines.len();
    if len < 2 || range.start >= range.end {
        return out;
    }
    let limit = range.end.min(len);
    let mut i = range.start.min(len);
    let mut long = false;
    while i > 0 && is_soft_para_continuation(&lines[i - 1], &lines[i], text) {
        if range.start - i >= MAX_SOFT_RUN_LINES {
            long = true;
            break;
        }
        i -= 1;
    }
    let mut scratch = InlineScratch::default();
    while i < limit {
        let chain_start = i;
        let mut end = i + 1;
        while end < len && is_soft_para_continuation(&lines[end - 1], &lines[end], text) {
            end += 1;
            if end - chain_start > MAX_SOFT_RUN_LINES {
                long = true;
            }
            if long && end >= limit {
                break;
            }
        }
        i = end;
        if std::mem::take(&mut long) {
            continue;
        }
        let Some(run_start) = (chain_start..end).find(|&k| is_soft_para_start(&lines[k], text))
        else {
            continue;
        };
        let run_end = end;
        if run_end - run_start < 2 {
            continue;
        }
        let trigger_lines = (run_start..run_end)
            .filter(|&k| line_has_unconsumed_inline_trigger(&lines[k], text))
            .take(2)
            .count();
        if trigger_lines < 2 {
            continue;
        }
        let (joined, spans) = join_paragraph_run(lines, text, run_start..run_end);
        scratch.clear_inline();
        parse_inline_with_pulldown(&joined, 0, false, false, ref_index, &mut scratch);

        let map_pos = |pos: usize| -> usize {
            let idx = spans.partition_point(|&(_, _, _, j_end)| j_end < pos);
            if let Some(&(k, body_start, j_start, _)) = spans.get(idx) {
                lines[k].source.start + body_start + pos.saturating_sub(j_start)
            } else if let Some(&(k, _, _, _)) = spans.last() {
                lines[k].source.end
            } else {
                0
            }
        };

        for p in &scratch.inline_pairs {
            let crosses = spans
                .iter()
                .any(|&(_, _, _, j_end)| p.open_delim.start < j_end && p.close_delim.end > j_end);
            if !crosses {
                continue;
            }
            out.push(InlinePair {
                kind: p.kind,
                open_delim: map_pos(p.open_delim.start)..map_pos(p.open_delim.end),
                inner: map_pos(p.inner.start)..map_pos(p.inner.end),
                close_delim: map_pos(p.close_delim.start)..map_pos(p.close_delim.end),
                group_open_start: map_pos(p.group_open_start),
                group_close_end: map_pos(p.group_close_end),
            });
        }
    }
    out.sort_by_key(|p| (p.open_delim.start, std::cmp::Reverse(p.close_delim.end)));
    out
}

fn reparse_paragraph_run(
    lines: &mut [ParsedLine],
    text: &str,
    run: std::ops::Range<usize>,
    ref_index: &RefIndex,
    scratch: &mut InlineScratch,
) {
    let (joined, spans) = join_paragraph_run(lines, text, run);

    scratch.clear_inline();
    parse_inline_with_pulldown(&joined, 0, false, false, ref_index, scratch);

    // Check whether at least one inline pair actually crosses a `\n` line break.
    let crosses_line = scratch.inline_pairs.iter().any(|p| {
        spans
            .iter()
            .any(|&(_, _, _, j_end)| p.open_delim.start < j_end && p.close_delim.end > j_end)
    });
    if !crosses_line {
        return;
    }

    let all_hidden = std::mem::take(&mut scratch.raw_hidden);
    let all_pairs = std::mem::take(&mut scratch.inline_pairs);
    let all_segments = std::mem::take(&mut scratch.styled_segments);
    let all_subs = std::mem::take(&mut scratch.substitutions);

    for (pos, &(k, body_start, j_start, j_end)) in spans.iter().enumerate() {
        let line = &mut lines[k];
        let raw_line = &text[line.source.clone()];
        let prefix_len = line.prefix_len as usize;
        let is_last = pos + 1 == spans.len();

        scratch.raw_hidden.clear();
        scratch.inline_pairs.clear();
        scratch.styled_segments.clear();
        scratch.substitutions.clear();

        if prefix_len > 0 {
            scratch.raw_hidden.push(0..prefix_len);
        }
        for h in &all_hidden {
            if h.end <= j_start || h.start >= j_end {
                continue;
            }
            let s = h.start.max(j_start) - j_start + body_start;
            let e = h.end.min(j_end) - j_start + body_start;
            if e > s {
                scratch.raw_hidden.push(s..e);
            }
        }
        // Hard-break trailing `\` before `\n` on non-last lines, and preserve a
        // trailing `\` on the last line of a soft-break run when the initial
        // pass detected a hard break before a non-blank breaking line.
        let had_trailing_hard_break = is_last && (line.content_end as usize) < raw_line.len();
        let mut content_end = raw_line.len();
        if (!is_last || had_trailing_hard_break)
            && raw_line.ends_with('\\')
            && !is_escaped_at(raw_line.as_bytes(), raw_line.len() - 1)
            && !all_pairs.iter().any(|p| {
                p.kind == InlineTagKind::Code && p.inner.start < j_end && p.inner.end >= j_end
            })
        {
            let slash = raw_line.len() - 1;
            scratch.raw_hidden.push(slash..raw_line.len());
            content_end = slash;
        }

        for p in &all_pairs {
            if p.open_delim.start >= j_start && p.close_delim.end <= j_end {
                let shift = |r: &std::ops::Range<usize>| {
                    (r.start - j_start + body_start)..(r.end - j_start + body_start)
                };
                scratch.inline_pairs.push(InlinePair::new(
                    p.kind,
                    shift(&p.open_delim),
                    shift(&p.inner),
                    shift(&p.close_delim),
                ));
            }
        }
        finalize_pair_groups(&mut scratch.inline_pairs);

        for seg in &all_segments {
            if seg.source.end <= j_start || seg.source.start >= j_end {
                continue;
            }
            let s = seg.source.start.max(j_start) - j_start + body_start;
            let e = seg.source.end.min(j_end) - j_start + body_start;
            let e = e.min(content_end);
            if e > s {
                let mut cloned = seg.clone();
                cloned.source = s..e;
                scratch.styled_segments.push(cloned);
            }
        }
        if scratch
            .styled_segments
            .iter()
            .all(RawStyledSegment::is_plain)
        {
            scratch.styled_segments.clear();
        }

        for sub in &all_subs {
            let s_start = sub.range.start as usize;
            let s_end = sub.range.end as usize;
            if s_start >= j_start && s_end <= j_end {
                let mapped_start = s_start - j_start + body_start;
                let mapped_end = s_end - j_start + body_start;
                if mapped_end <= content_end {
                    scratch.substitutions.push(LineSubstitution {
                        range: LineRange::from_rel(mapped_start..mapped_end),
                        replacement: sub.replacement.clone(),
                    });
                }
            }
        }

        merge_line_ranges_into(&mut scratch.raw_hidden, &mut scratch.merged_hidden);
        let display_text_owned = build_display(
            raw_line,
            prefix_len,
            &scratch.merged_hidden,
            &scratch.substitutions,
        );
        let (prefix_hidden, hidden_ranges) =
            pack_hidden_ranges(line.prefix_len, &scratch.merged_hidden);
        line.content_end = content_end as u32;
        line.prefix_hidden = prefix_hidden;
        line.hidden_ranges = hidden_ranges;
        line.inline = LineInline::boxed_slices(
            &scratch.inline_pairs,
            &mut scratch.styled_segments,
            display_text_owned,
            &mut scratch.substitutions,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_fenced_code_inside_blockquotes_and_auto_close_on_quote_exit() {
        let md = "> ```rust\n> let x = **not_bold**;\n> ```\n> after\n\n> > ```\n> > deep\nplain";
        let doc = parse_document(md);
        assert_eq!(doc.lines[0].quote_depth, 1);
        assert!(matches!(
            &doc.lines[0].kind,
            LineKind::CodeFence {
                opening: true,
                language: Some(lang)
            } if lang.as_ref().as_ref() == "rust"
        ));
        assert_eq!(doc.lines[0].display_text(md), "");

        assert_eq!(doc.lines[1].quote_depth, 1);
        assert_eq!(doc.lines[1].kind, LineKind::CodeLine);
        assert_eq!(doc.lines[1].display_text(md), "let x = **not_bold**;");
        assert!(doc.lines[1].styled_segments().is_empty());

        assert_eq!(doc.lines[2].quote_depth, 1);
        assert!(matches!(
            doc.lines[2].kind,
            LineKind::CodeFence { opening: false, .. }
        ));
        assert_eq!(doc.lines[3].kind, LineKind::Blockquote);
        assert_eq!(doc.lines[3].display_text(md), "after");

        // Unclosed double-quoted fence closes automatically when blockquote ends.
        assert_eq!(doc.lines[5].quote_depth, 2);
        assert!(matches!(
            doc.lines[5].kind,
            LineKind::CodeFence { opening: true, .. }
        ));
        assert_eq!(doc.lines[6].quote_depth, 2);
        assert_eq!(doc.lines[6].kind, LineKind::CodeLine);
        assert_eq!(doc.lines[6].display_text(md), "deep");
        assert_eq!(doc.lines[7].quote_depth, 0);
        assert_eq!(doc.lines[7].kind, LineKind::Paragraph);
        assert_eq!(doc.lines[7].display_text(md), "plain");
    }

    #[test]
    fn nested_lists_inside_blockquotes_and_blockquotes_inside_lists() {
        let md = "> - a\n>   - b\n>     - c\n> 1. one\n>    - [x] task\n\n>     not a list\n\n- > quoted item\n1. > ordered quote";
        let doc = parse_document(md);

        assert_eq!(doc.lines[0].quote_depth, 1);
        assert!(matches!(
            doc.lines[0].kind,
            LineKind::ListItem { indent_cols: 0, .. }
        ));
        assert_eq!(doc.lines[0].display_text(md), "a");

        assert_eq!(doc.lines[1].quote_depth, 1);
        assert!(matches!(
            doc.lines[1].kind,
            LineKind::ListItem { indent_cols: 2, .. }
        ));
        assert_eq!(doc.lines[1].display_text(md), "b");

        assert_eq!(doc.lines[2].quote_depth, 1);
        assert!(matches!(
            doc.lines[2].kind,
            LineKind::ListItem { indent_cols: 4, .. }
        ));
        assert_eq!(doc.lines[2].display_text(md), "c");

        assert_eq!(doc.lines[4].quote_depth, 1);
        assert!(matches!(
            doc.lines[4].kind,
            LineKind::ListItem {
                task: Some(true),
                indent_cols: 3,
                ..
            }
        ));
        assert_eq!(doc.lines[4].display_text(md), "task");

        // 4+ spaces with no open list in blockquote remains plain Blockquote.
        assert_eq!(doc.lines[6].quote_depth, 1);
        assert_eq!(doc.lines[6].kind, LineKind::Blockquote);

        // Blockquotes inside list items (`- > quote`, `1. > quote`).
        assert_eq!(doc.lines[8].quote_depth, 1);
        assert!(matches!(
            doc.lines[8].kind,
            LineKind::ListItem { ordered: false, .. }
        ));
        assert_eq!(doc.lines[8].display_text(md), "quoted item");

        assert_eq!(doc.lines[9].quote_depth, 1);
        assert!(matches!(
            doc.lines[9].kind,
            LineKind::ListItem {
                ordered: true,
                number: 1,
                ..
            }
        ));
        assert_eq!(doc.lines[9].display_text(md), "ordered quote");
    }

    #[test]
    fn multiline_inline_spans_render_cleanly_across_soft_breaks() {
        let md = "**bold\ncontinued**\n\n[link\ntext](https://example.com)\n\n> *quoted\n> italic*\n\n==mark\nline==";
        let doc = parse_document(md);

        // Multi-line bold
        assert_eq!(doc.lines[0].display_text(md), "bold");
        assert!(doc.lines[0].styled_segments().iter().all(|s| s.bold()));
        assert_eq!(doc.lines[1].display_text(md), "continued");
        assert!(doc.lines[1].styled_segments().iter().all(|s| s.bold()));

        // Multi-line inline link
        assert_eq!(doc.lines[3].display_text(md), "link");
        assert_eq!(doc.lines[4].display_text(md), "text");
        assert_eq!(doc.lines[3].link_hits().len(), 1);
        assert_eq!(
            doc.lines[3].link_hits()[0].1.as_ref(),
            "https://example.com"
        );
        assert_eq!(doc.lines[4].link_hits().len(), 1);
        assert_eq!(
            doc.lines[4].link_hits()[0].1.as_ref(),
            "https://example.com"
        );

        // Quoted multi-line italic
        assert_eq!(doc.lines[6].display_text(md), "quoted");
        assert!(doc.lines[6].styled_segments().iter().any(|s| s.italic()));
        assert_eq!(doc.lines[7].display_text(md), "italic");
        assert!(doc.lines[7].styled_segments().iter().any(|s| s.italic()));

        // Multi-line highlight
        assert_eq!(doc.lines[9].display_text(md), "mark");
        assert!(doc.lines[9].styled_segments().iter().any(|s| s.highlight()));
        assert_eq!(doc.lines[10].display_text(md), "line");
        assert!(doc.lines[10]
            .styled_segments()
            .iter()
            .any(|s| s.highlight()));
    }

    #[test]
    fn document_reference_links_and_footnotes_resolve_and_update_incrementally() {
        let mut md = String::from(
            "See [the **guide**][My  Ref], [my ref][], [shortcut], and [multi\nline][my ref].\n\nClaim[^1] and [^missing] and [^note].\n\n",
        );
        for _ in 0..45 {
            md.push_str("filler line\n");
        }
        // Without a blank line after a prose paragraph, this is NOT a link def (CommonMark §4.7).
        md.push_str("[interrupt]: https://bad.example/interrupt\n\n");
        md.push_str("[my ref]: https://example.com/docs \"Guide\"\n");
        md.push_str("[shortcut]: <https://example.com/short>\n");
        md.push_str("[^1]: First footnote.\n");
        md.push_str("[^note]: Named footnote.\n");
        md.push_str("```\n[ignored]: https://bad.example\n```\n");

        let mut doc = parse_document(&md);
        // Line 0 has full, collapsed, shortcut, and opening of multi-line ref link.
        assert_eq!(
            doc.lines[0].display_text(&md),
            "See the guide, my ref, shortcut, and multi"
        );
        assert_eq!(doc.lines[1].display_text(&md), "line.");
        assert_eq!(doc.lines[0].link_hits().len(), 5); // "the ", "guide" (bold+link), "my ref", "shortcut", "multi"
        assert_eq!(
            doc.lines[0].link_hits()[0].1.as_ref(),
            "https://example.com/docs"
        );
        assert_eq!(
            doc.lines[1].link_hits()[0].1.as_ref(),
            "https://example.com/docs"
        );

        // Footnotes: `[^1]` -> `[1]`, `[^missing]` stays `[^missing]`, `[^note]` -> `[note]`.
        assert_eq!(
            doc.lines[3].display_text(&md),
            "Claim[1] and [^missing] and [note]."
        );
        assert!(!doc.meta.ref_index.links.contains_key("ignored"));
        assert!(!doc.meta.ref_index.links.contains_key("interrupt"));

        // Incremental edit changing the URL at the bottom of the file updates line 0 & 1!
        let pos = md.find("https://example.com/docs").unwrap();
        let old_len = "https://example.com/docs".len();
        md.replace_range(pos..pos + old_len, "https://updated.example/v2");
        doc.apply_edit(&md, pos..pos + old_len, "https://updated.example/v2".len());
        assert_eq!(doc, parse_document(&md));
        assert_eq!(
            doc.lines[0].link_hits()[0].1.as_ref(),
            "https://updated.example/v2"
        );
        assert_eq!(
            doc.lines[1].link_hits()[0].1.as_ref(),
            "https://updated.example/v2"
        );

        // Incremental edit removing `[^1]: First footnote.` reverts `[1]` back to `[^1]`.
        let fn_pos = md.find("[^1]: First footnote.\n").unwrap();
        let fn_len = "[^1]: First footnote.\n".len();
        md.replace_range(fn_pos..fn_pos + fn_len, "");
        doc.apply_edit(&md, fn_pos..fn_pos + fn_len, 0);
        assert_eq!(doc, parse_document(&md));
        assert_eq!(
            doc.lines[3].display_text(&md),
            "Claim[^1] and [^missing] and [note]."
        );
    }

    #[test]
    fn parallel_parse_matches_sequential_with_phase3_features() {
        let mut md = String::new();
        for i in 0..200 {
            md.push_str(&format!("> ```rust\n> let v{i} = 1;\n> ```\n"));
            md.push_str("> - a\n>   - b\n>     - c\n- > quote in list\n");
            md.push_str(&format!(
                "**multi\nline {i}** and [ref {i}][doc-ref] and note[^n]\n\n"
            ));
        }
        md.push_str("[doc-ref]: https://example.com/ref\n[^n]: Footnote.\n");
        let par = parse_document_with_parallel(&md, true);
        let seq = parse_document_with_parallel(&md, false);
        assert_eq!(par, seq);
    }

    /// Entities whose decoded text has exactly as many UTF-8 bytes as the raw
    /// entity (`&caps;` -> "∩︀" is 6 bytes both ways) must still map as one
    /// atomic unit, never into the middle of a character.
    #[test]
    fn same_length_entities_map_atomically() {
        for (entity, decoded) in [
            ("&caps;", "\u{2229}\u{FE00}"),
            ("&nvle;", "\u{2264}\u{20D2}"),
            ("&nang;", "\u{2220}\u{20D2}"),
            ("&mdash;", "\u{2014}"),
        ] {
            let md = format!("a {entity} b");
            let doc = parse_document(&md);
            let line = &doc.lines[0];
            let display = line.display_text(&md).to_string();
            assert_eq!(display, format!("a {decoded} b"), "{entity}");
            let (start, end) = (2, 2 + entity.len());
            let (d_start, d_end) = (2, 2 + decoded.len());
            let map = line.to_offset_map();
            for src in 0..=md.len() {
                for d in [line.source_to_display(src), map.source_to_display(src)] {
                    assert!(display.is_char_boundary(d), "{entity}: src {src} -> {d}");
                    assert!(d <= d_start || d >= d_end, "{entity}: src {src} -> {d}");
                }
            }
            for d in 0..=display.len() {
                for src in [line.display_to_source(d), map.display_to_source(d)] {
                    assert!(md.is_char_boundary(src), "{entity}: disp {d} -> {src}");
                    assert!(src <= start || src >= end, "{entity}: disp {d} -> {src}");
                }
                let row = map.slice_display(0..d);
                assert!(
                    row.line_end <= start || row.line_end >= end,
                    "{entity}: slice to {d}"
                );
            }
            assert_eq!(line.source_to_display(start + 1), d_start, "{entity}");
            assert_eq!(line.source_to_display(end), d_end, "{entity}");
            assert_eq!(line.display_to_source(d_end), end, "{entity}");
        }
    }

    #[test]
    fn phase3_edge_cases_ref_image_auto_close_fence_3line_ref_and_hard_break() {
        // 1. Reference image `![alt][ref]` must not turn `[ref]` into a shortcut link.
        let img_md = "![alt][ref]\n\n[ref]: https://example.com/img.png\n";
        let img_doc = parse_document(img_md);
        assert!(
            img_doc.lines[0].link_hits().is_empty(),
            "ref image turned into link: {:?}",
            img_doc.lines[0].link_hits()
        );
        assert_eq!(img_doc.lines[0].display_text(img_md), "![alt][ref]");

        // 2. Auto-closed quoted code fence must close its `code_blocks` entry before following lines.
        let fence_md = "> > ```\n> > deep\nplain\n\n    indented";
        let fence_doc = parse_document(fence_md);
        assert_eq!(fence_doc.code_blocks.len(), 1);
        assert_eq!(
            fence_doc.code_blocks[0].1,
            fence_doc.lines[2].source.start..fence_doc.lines[2].source.start
        );
        // Line after exited quoted fence must not inherit `last_content_is_code` for indented fences.
        let fence_after = "> > ```\n> > deep\n    ```\n";
        let fence_after_doc = parse_document(fence_after);
        assert_ne!(fence_after_doc.lines[2].kind, LineKind::CodeLine);

        // 3. 3-line reference link clears middle line's link styling when ref def is deleted.
        let mut md3 =
            String::from("[multi\nmiddle\nline][myref]\n\n[myref]: https://example.com\n");
        let mut doc3 = parse_document(&md3);
        assert!(!doc3.lines[1].link_hits().is_empty());
        let def_at = md3.find("[myref]:").unwrap();
        let removed_len = md3.len() - def_at;
        md3.truncate(def_at);
        doc3.apply_edit(&md3, def_at..def_at + removed_len, 0);
        assert_eq!(doc3, parse_document(&md3));
        assert!(doc3.lines[1].link_hits().is_empty());

        // 4. Last line of a soft-break run keeps trailing hard-break `\` hidden before breaking line.
        let hb_md = "**bold\ncontinued**\\\n![img](x.png)\n";
        let hb_doc = parse_document(hb_md);
        assert_eq!(hb_doc.lines[1].display_text(hb_md), "continued");
        assert_eq!(
            hb_doc.lines[1].content_end as usize,
            hb_doc.lines[1].source.len() - 1
        );
    }

    #[test]
    fn html_entities_decode_in_wysiwyg_with_atomic_offset_mapping_and_safe_exclusions() {
        let md = "a &mdash; b &amp; &#169; &#x2014; `&mdash;` \\&mdash; &notanentity; &#10;\n\n# A &amp; B\n\n**hi &mdash;\nline &copy;**\n\n| A &amp; B | C &mdash; D |\n| --- | --- |";
        let doc = parse_document(md);

        // Line 0: named & numeric entities decode; code, escaped, unknown, and `\n` ref stay raw.
        assert_eq!(
            doc.lines[0].display_text(md),
            "a — b & © — &mdash; &mdash; &notanentity; &#10;"
        );
        assert_eq!(doc.lines[0].substitutions().len(), 4);

        // RowOffsetMap & ParsedLine mapping treat `&mdash;` (bytes 2..9 -> "—" display 2..5) atomically.
        let line0 = &doc.lines[0];
        assert_eq!(line0.source_to_display(2), 2);
        assert_eq!(line0.source_to_display(5), 2); // interior snaps to start edge
        assert_eq!(line0.source_to_display(9), 5); // right edge maps after "—" (3 UTF-8 bytes)
        assert_eq!(line0.display_to_source(2), 2);
        assert_eq!(line0.display_to_source(4), 9); // past midpoint of "—" snaps to end
        let map = line0.to_offset_map();
        assert_eq!(map.source_to_display(2), 2);
        assert_eq!(map.source_to_display(5), 2);
        assert_eq!(map.source_to_display(9), 5);
        assert_eq!(map.display_to_source(2), 2);
        assert_eq!(map.display_to_source(4), 9);

        // Plain-text visible_text decodes entities cleanly.
        assert_eq!(
            doc.visible_text(md, 0..doc.lines[0].source.end),
            "a — b & © — &mdash; &mdash; &notanentity; &#10;"
        );

        // Heading & multi-line bold preserve entities.
        assert_eq!(doc.lines[2].display_text(md), "A & B");
        assert_eq!(doc.lines[4].display_text(md), "hi —");
        assert!(doc.lines[4].styled_segments().iter().all(|s| s.bold()));
        assert_eq!(doc.lines[5].display_text(md), "line ©");
        assert!(doc.lines[5].styled_segments().iter().all(|s| s.bold()));

        // Table row records substitutions for cell rendering.
        let table_line = &doc.lines[7];
        assert_eq!(table_line.substitutions().len(), 2);
        if let LineKind::TableRow { ref body, .. } = table_line.kind {
            let mut h_scratch = [LineRange::new(0, 0); 1];
            let hidden = table_line.hidden_ranges_slice(&mut h_scratch);
            let c0 = &body.cells[0];
            let (d0, _) = RowOffsetMap::from_hidden_with_subs(
                &md[c0.clone()],
                c0.start,
                c0.start,
                table_line.source.start,
                hidden,
                table_line.substitutions(),
            );
            assert_eq!(d0, "A & B");
            let c1 = &body.cells[1];
            let (d1, _) = RowOffsetMap::from_hidden_with_subs(
                &md[c1.clone()],
                c1.start,
                c1.start,
                table_line.source.start,
                hidden,
                table_line.substitutions(),
            );
            assert_eq!(d1, "C — D");
        } else {
            panic!("expected TableRow");
        }
    }
}
