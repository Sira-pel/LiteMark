//! The note outline: the headings of a Markdown document, read from the
//! parse the editor already keeps, so nothing is parsed again for it.

use crate::markdown::{
    atx_display_content_range, exact_thematic_break, parse_document, setext_underline_level,
    LineKind, ParsedDocument,
};
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

/// One heading of the outline.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineItem {
    /// 1 for `#` up to 6 for `######`.
    pub level: u8,
    /// Heading text with inline Markdown stripped (`**bold**` is "bold").
    pub text: String,
    /// Byte offset of the start of the heading line.
    pub offset: usize,
    /// 0-based line index of the heading in `ParsedDocument::lines`.
    pub line_index: u32,
}

/// Compact heading index entry (`12 B`, `Copy`, zero per-heading heap allocations).
/// The display title is extracted from the document's source line on demand
/// (only for visible rows in the expanded outline card or `#anchor` jumps).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutlineEntry {
    /// Byte offset of the start of the heading line.
    pub offset: u32,
    /// 0-based line index of the heading.
    pub line_index: u32,
    /// Character count of the display title (clamped to `u16::MAX`), used to
    /// size the expanded outline card without allocating strings.
    pub char_len: u16,
    /// 1 for `#` up to 6 for `######`.
    pub level: u8,
}

const _: () = assert!(std::mem::size_of::<OutlineEntry>() == 12);

impl OutlineEntry {
    #[inline]
    pub fn offset(self) -> usize {
        self.offset as usize
    }
}

/// Outcome of an incremental Raw-mode outline patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutlinePatch {
    /// Only offsets/line indices shifted; heading list & titles are unchanged.
    ShiftedOnly,
    /// One or more headings were added, removed, or edited.
    HeadingsChanged,
    /// The edit may have changed heading or fence structure outside its line window.
    Rebuild,
}

/// Extract a single ATX heading line's stripped display title from `content`
/// starting at `offset`, borrowing zero-copy when the heading has no inline
/// markup.
#[cfg(test)]
pub fn heading_display_text(content: &str, offset: usize) -> std::borrow::Cow<'_, str> {
    let Some(rest) = content.get(offset..) else {
        return std::borrow::Cow::Borrowed("");
    };
    let line_end = memchr::memchr2(b'\n', b'\r', rest.as_bytes()).unwrap_or(rest.len());
    let line = &rest[..line_end];
    let raw = atx_display_content_range(line).map_or(line, |(_, range)| &line[range]);
    parse_heading_title(line, raw)
}

/// Extract an [`OutlineEntry`]'s display title, borrowing zero-copy for plain
/// headings and consulting `parsed` (when present) for inline markup so
/// reference-style links inside WYSIWYG headings resolve identically to the
/// document body.
pub fn heading_display_text_in<'a>(
    content: &'a str,
    parsed: Option<&ParsedDocument>,
    entry: OutlineEntry,
) -> std::borrow::Cow<'a, str> {
    let offset = entry.offset();
    let Some(rest) = content.get(offset..) else {
        return std::borrow::Cow::Borrowed("");
    };
    let line_end = memchr::memchr2(b'\n', b'\r', rest.as_bytes()).unwrap_or(rest.len());
    let line = &rest[..line_end];
    let raw = atx_display_content_range(line).map_or(line, |(_, range)| &line[range]);
    if !raw_heading_needs_inline_parse(raw) {
        return std::borrow::Cow::Borrowed(raw.trim());
    }
    if let Some(doc) = parsed {
        let idx = entry.line_index as usize;
        if let Some(parsed_line) = doc.lines.get(idx) {
            if parsed_line.source_start() == offset {
                let resolved = doc.resolve_line(idx, content);
                return std::borrow::Cow::Owned(resolved.display_text(content).trim().to_string());
            }
        }
    }
    parse_heading_title(line, raw)
}

fn parse_heading_title<'a>(line: &'a str, raw: &'a str) -> std::borrow::Cow<'a, str> {
    if !raw_heading_needs_inline_parse(raw) {
        return std::borrow::Cow::Borrowed(raw.trim());
    }
    let parsed = parse_document(line);
    std::borrow::Cow::Owned(if parsed.lines.is_empty() {
        String::new()
    } else {
        parsed
            .resolve_line(0, line)
            .display_text(line)
            .trim()
            .to_string()
    })
}

#[inline]
fn raw_heading_needs_inline_parse(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut prev_eq = false;
    let mut saw_amp = false;
    for &b in bytes {
        if matches!(b, b'*' | b'_' | b'~' | b'`' | b'[' | b'<' | b'\\') {
            return true;
        }
        if b == b'&' {
            saw_amp = true;
            prev_eq = false;
            continue;
        }
        if b == b';' && saw_amp {
            return true;
        }
        if b == b'=' {
            if prev_eq {
                return true;
            }
            prev_eq = true;
        } else {
            prev_eq = false;
        }
    }
    false
}

/// Every heading of `parsed`, in document order.
#[cfg(test)]
pub fn outline_items(parsed: &ParsedDocument, content: &str) -> Vec<OutlineItem> {
    parsed
        .lines
        .iter()
        .enumerate()
        .filter_map(|(idx, line)| match line.kind() {
            LineKind::Heading { level } if line.quote_depth == 0 => {
                let resolved = parsed.resolve_line(idx, content);
                Some(OutlineItem {
                    level,
                    text: resolved.display_text(content).trim().to_string(),
                    offset: line.source_start(),
                    line_index: idx as u32,
                })
            }
            _ => None,
        })
        .collect()
}

#[inline]
fn parsed_heading_char_len(
    parsed: &ParsedDocument,
    idx: usize,
    line: &crate::markdown::ParsedLine,
    content: &str,
) -> u16 {
    if !line.has_inline_triggers() {
        let start = line.prefix_end().min(line.source_end());
        let end =
            (line.source_start() + line.heading_content_end() as usize).min(line.source_end());
        let raw = content.get(start..end).unwrap_or("").trim();
        let count = if raw.is_ascii() {
            raw.len()
        } else {
            raw.chars().count()
        };
        return count.min(u16::MAX as usize) as u16;
    }
    let resolved = parsed.resolve_line(idx, content);
    resolved
        .display_text(content)
        .trim()
        .chars()
        .count()
        .min(u16::MAX as usize) as u16
}

/// Compact heading entries of `parsed`, in document order (zero per-heading
/// `String` allocations).
pub fn outline_entries(parsed: &ParsedDocument, content: &str) -> Vec<OutlineEntry> {
    let mut out: Vec<OutlineEntry> = parsed
        .lines
        .iter()
        .enumerate()
        .filter_map(|(idx, line)| match line.kind() {
            LineKind::Heading { level } if line.quote_depth == 0 => Some(OutlineEntry {
                offset: line.source_start,
                line_index: idx as u32,
                char_len: parsed_heading_char_len(parsed, idx, line, content),
                level,
            }),
            _ => None,
        })
        .collect();
    out.shrink_to_fit();
    out
}

/// True when an incremental parse splice changed neither any heading in the
/// spliced range nor any subsequent heading's line index or byte offset.
#[cfg(test)]
pub fn can_skip_outline_patch(
    items: &[OutlineItem],
    parsed: &ParsedDocument,
    restart: usize,
    removed: usize,
    inserted: usize,
    byte_delta: isize,
) -> bool {
    let first_ix = items.partition_point(|it| (it.line_index as usize) < restart);
    let end_ix = items.partition_point(|it| (it.line_index as usize) < restart + removed);
    if first_ix != end_ix {
        return false;
    }
    let has_new_heading = parsed.lines[restart..restart + inserted]
        .iter()
        .any(|line| matches!(line.kind(), LineKind::Heading { .. }) && line.quote_depth == 0);
    if has_new_heading {
        return false;
    }
    end_ix == items.len() || (byte_delta == 0 && inserted == removed)
}

/// True when an incremental parse splice changed neither any heading in the
/// spliced range nor any subsequent heading's line index or byte offset.
pub fn can_skip_outline_entry_patch(
    items: &[OutlineEntry],
    parsed: &ParsedDocument,
    restart: usize,
    removed: usize,
    inserted: usize,
    byte_delta: isize,
) -> bool {
    let first_ix = items.partition_point(|it| (it.line_index as usize) < restart);
    let end_ix = items.partition_point(|it| (it.line_index as usize) < restart + removed);
    if first_ix != end_ix {
        return false;
    }
    let has_new_heading = parsed.lines[restart..restart + inserted]
        .iter()
        .any(|line| matches!(line.kind(), LineKind::Heading { .. }) && line.quote_depth == 0);
    if has_new_heading {
        return false;
    }
    end_ix == items.len() || (byte_delta == 0 && inserted == removed)
}

/// Incrementally update compact `items` from a [`ParsedDocument::apply_edit`] splice.
/// Returns `true` if any heading was added, removed, or changed.
pub fn patch_outline_entries(
    items: &mut Vec<OutlineEntry>,
    parsed: &ParsedDocument,
    content: &str,
    restart: usize,
    removed: usize,
    inserted: usize,
    byte_delta: isize,
) -> bool {
    let first_ix = items.partition_point(|it| (it.line_index as usize) < restart);
    let end_ix = items.partition_point(|it| (it.line_index as usize) < restart + removed);
    let new_headings: Vec<OutlineEntry> = parsed.lines[restart..restart + inserted]
        .iter()
        .enumerate()
        .filter_map(|(off, line)| match line.kind() {
            LineKind::Heading { level } if line.quote_depth == 0 => {
                let idx = restart + off;
                Some(OutlineEntry {
                    offset: line.source_start,
                    line_index: idx as u32,
                    char_len: parsed_heading_char_len(parsed, idx, line, content),
                    level,
                })
            }
            _ => None,
        })
        .collect();
    let line_delta = inserted as isize - removed as isize;
    if byte_delta != 0 || line_delta != 0 {
        for item in &mut items[end_ix..] {
            item.line_index = (item.line_index as isize + line_delta) as u32;
            item.offset = (item.offset as isize + byte_delta) as u32;
        }
    }
    let changed = first_ix != end_ix || !new_headings.is_empty();
    if changed {
        items.splice(first_ix..end_ix, new_headings);
    }
    changed
}

/// Incrementally update `items` from a [`ParsedDocument::apply_edit`] splice.
#[cfg(test)]
pub fn patch_outline_items(
    items: &mut Vec<OutlineItem>,
    parsed: &ParsedDocument,
    content: &str,
    restart: usize,
    removed: usize,
    inserted: usize,
    byte_delta: isize,
) {
    let first_ix = items.partition_point(|it| (it.line_index as usize) < restart);
    let end_ix = items.partition_point(|it| (it.line_index as usize) < restart + removed);
    let new_headings: Vec<OutlineItem> = parsed.lines[restart..restart + inserted]
        .iter()
        .enumerate()
        .filter_map(|(off, line)| match line.kind() {
            LineKind::Heading { level } if line.quote_depth == 0 => {
                let idx = restart + off;
                let resolved = parsed.resolve_line(idx, content);
                Some(OutlineItem {
                    level,
                    text: resolved.display_text(content).trim().to_string(),
                    offset: line.source_start(),
                    line_index: idx as u32,
                })
            }
            _ => None,
        })
        .collect();
    let line_delta = inserted as isize - removed as isize;
    for item in &mut items[end_ix..] {
        item.line_index = (item.line_index as isize + line_delta) as u32;
        item.offset = (item.offset as isize + byte_delta) as usize;
    }
    if first_ix != end_ix || !new_headings.is_empty() {
        items.splice(first_ix..end_ix, new_headings);
    }
}

fn leading_fence_info(line: &str) -> Option<(u8, usize, &str)> {
    let bytes = line.as_bytes();
    let mut col = 0usize;
    let mut i = 0usize;
    while i < bytes.len() && col < 4 {
        match bytes[i] {
            b' ' => {
                col += 1;
                i += 1;
            }
            b'\t' => {
                col += 4 - (col % 4);
                if col > 3 {
                    return None;
                }
                i += 1;
            }
            _ => break,
        }
    }
    if col > 3 || i >= bytes.len() {
        return None;
    }
    let ch = bytes[i];
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let start = i;
    while i < bytes.len() && bytes[i] == ch {
        i += 1;
    }
    let len = i - start;
    if len >= 3 {
        Some((ch, len, &line[i..]))
    } else {
        None
    }
}

/// Fenced code block byte span in Raw mode (`16 B`, `Copy`), tracking opening
/// and closing line bounds so incremental edits can tell whether a fence
/// boundary was touched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawFence {
    pub open_start: u32,
    pub open_end: u32,
    pub close_start: u32,
    pub close_end: u32,
}

const _: () = assert!(std::mem::size_of::<RawFence>() == 16);

#[inline]
fn sat_u32(v: usize) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// Lightweight heading scan for Raw mode that skips building a full AST.
#[cfg(test)]
pub fn outline_items_raw(content: &str) -> Vec<OutlineItem> {
    outline_items_and_fences_raw(content).0
}

fn raw_line_bounds(bytes: &[u8], start: usize, end: usize) -> (usize, usize) {
    let Some(rel) = memchr::memchr2(b'\n', b'\r', &bytes[start..end]) else {
        return (end, end);
    };
    let line_end = start + rel;
    let crlf = bytes[line_end] == b'\r' && bytes.get(line_end + 1) == Some(&b'\n');
    (line_end, (line_end + 1 + usize::from(crlf)).min(end))
}

fn scan_raw_entries_range(
    content: &str,
    start: usize,
    end: usize,
    mut line_index: u32,
) -> (Vec<OutlineEntry>, Vec<RawFence>) {
    let mut items = Vec::new();
    let mut fences = Vec::new();
    let bytes = content.as_bytes();
    let mut pos = start;
    let mut open_fence: Option<(u8, usize, usize, usize)> = None;
    let mut after_block = start == 0;
    let mut setext_underline = false;
    let frontmatter_end = if start == 0 {
        crate::markdown::engine::detect_frontmatter(content).map_or(0, |fm| fm.byte_end)
    } else {
        0
    };

    while pos < end {
        let line_start = pos;
        let (line_end, line_next) = raw_line_bounds(bytes, pos, end);
        let line = &content[line_start..line_end];
        let can_start_setext = after_block;
        after_block = std::mem::take(&mut setext_underline);

        // `# comment` and ``` in frontmatter are YAML, not Markdown.
        if line_start < frontmatter_end {
            after_block |= line_next == frontmatter_end;
            line_index += 1;
            if line_next >= end {
                break;
            }
            pos = line_next;
            continue;
        }

        if let Some((marker, open_len, open_start, open_end)) = open_fence {
            if let Some((ch, len, rest)) = leading_fence_info(line) {
                if ch == marker && len >= open_len && rest.bytes().all(|b| b == b' ' || b == b'\t')
                {
                    fences.push(RawFence {
                        open_start: sat_u32(open_start),
                        open_end: sat_u32(open_end),
                        close_start: sat_u32(line_start),
                        close_end: sat_u32(line_next),
                    });
                    open_fence = None;
                    after_block = true;
                }
            }
        } else {
            let first_non_ws = line.bytes().find(|&b| b != b' ' && b != b'\t');
            let mut heading = None;
            if matches!(first_non_ws, Some(b'#' | b'`' | b'~')) {
                if let Some((ch, len, rest)) = leading_fence_info(line) {
                    if ch == b'~' || !rest.as_bytes().contains(&b'`') {
                        open_fence = Some((ch, len, line_start, line_next));
                    }
                } else if let Some((level, range)) = atx_display_content_range(line) {
                    heading = Some((level, &line[range]));
                }
            }
            if heading.is_none()
                && open_fence.is_none()
                && can_start_setext
                && first_non_ws.is_some()
                && !after_block
                && line_next < end
                && bytes
                    .get(line_next)
                    .is_some_and(|&b| matches!(b, b'=' | b'-' | b' ' | b'\t'))
            {
                let (next_end, _) = raw_line_bounds(bytes, line_next, end);
                if let Some(level) = setext_underline_level(&content[line_next..next_end]) {
                    let candidate = parse_document(&content[line_start..next_end]);
                    if candidate
                        .lines
                        .get(1)
                        .is_some_and(|line| matches!(line.kind(), LineKind::SetextUnderline))
                    {
                        heading = Some((level, line));
                        setext_underline = true;
                    }
                }
            }
            if let Some((level, raw)) = heading {
                let char_len = parse_heading_title(line, raw).chars().count();
                items.push(OutlineEntry {
                    offset: sat_u32(line_start),
                    line_index,
                    char_len: char_len.min(u16::MAX as usize) as u16,
                    level,
                });
            }
            after_block |= heading.is_some()
                || first_non_ws.is_none()
                || (matches!(first_non_ws, Some(b'-' | b'*' | b'_'))
                    && exact_thematic_break(line, 0));
        }

        line_index += 1;
        if line_next >= end {
            break;
        }
        pos = line_next;
    }

    if let Some((_, _, open_start, open_end)) = open_fence {
        fences.push(RawFence {
            open_start: sat_u32(open_start),
            open_end: sat_u32(open_end),
            close_start: sat_u32(end),
            close_end: sat_u32(end),
        });
    }

    (items, fences)
}

/// Lightweight compact heading + fence scan for Raw mode (zero per-heading
/// `String` allocations).
pub fn outline_entries_and_fences_raw(content: &str) -> (Vec<OutlineEntry>, Vec<RawFence>) {
    let (mut items, mut fences) = scan_raw_entries_range(content, 0, content.len(), 0);
    items.shrink_to_fit();
    fences.shrink_to_fit();
    (items, fences)
}

/// Lightweight ATX heading + fence scan for Raw mode.
#[cfg(test)]
pub fn outline_items_and_fences_raw(content: &str) -> (Vec<OutlineItem>, Vec<RawFence>) {
    let (entries, fences) = outline_entries_and_fences_raw(content);
    let items = entries
        .into_iter()
        .map(|e| OutlineItem {
            level: e.level,
            text: heading_display_text(content, e.offset()).into_owned(),
            offset: e.offset(),
            line_index: e.line_index,
        })
        .collect();
    (items, fences)
}

/// Binary-search fence check for an edited window `[win_start..old_win_end)`.
/// Returns `Err(())` if the window touches a fence open/close line (needs rebuild),
/// `Ok(Some(idx))` if strictly inside fence `idx`, or `Ok(None)` if outside all fences.
fn check_fence_overlap(
    fences: &[RawFence],
    win_start: usize,
    old_win_end: usize,
) -> Result<Option<usize>, ()> {
    if fences.is_empty() {
        return Ok(None);
    }
    // Fences are disjoint and sorted by `open_start`. The only fences that can
    // overlap `[win_start..old_win_end)` are the last fence starting <= `win_start`
    // and any fence starting in `(win_start..old_win_end)`.
    let first_after_start = fences.partition_point(|f| (f.open_start as usize) <= win_start);
    let check_from = first_after_start.saturating_sub(1);
    for (idx, f) in fences.iter().enumerate().skip(check_from) {
        let open_start = f.open_start as usize;
        if open_start >= old_win_end {
            break;
        }
        let open_end = f.open_end as usize;
        let close_start = f.close_start as usize;
        let close_end = f.close_end as usize;
        let touches_open = win_start < open_end && old_win_end > open_start;
        let touches_close =
            close_start < close_end && win_start < close_end && old_win_end > close_start;
        if touches_open || touches_close {
            return Err(());
        }
        if win_start >= open_end && old_win_end <= close_start {
            return Ok(Some(idx));
        }
    }
    Ok(None)
}

/// Incrementally patch compact Raw-mode `items` and `fences` after an edit
/// `old_range` replaced by `new_len` bytes in `content`.
pub fn patch_outline_entries_raw(
    items: &mut Vec<OutlineEntry>,
    fences: &mut [RawFence],
    content: &str,
    old_range: std::ops::Range<usize>,
    new_len: usize,
    line_delta: isize,
    line_index_at: impl FnOnce(&[OutlineEntry], usize) -> u32,
) -> OutlinePatch {
    let bytes = content.as_bytes();
    let new_end = old_range.start + new_len;
    if new_end > bytes.len() || old_range.start > old_range.end {
        return OutlinePatch::Rebuild;
    }
    let byte_delta = new_len as isize - (old_range.end - old_range.start) as isize;

    // Expand to full line boundaries in `content`. Back up 1 byte if `start` sits
    // right after `\r` so a split `\r\n` expands to the start of that line.
    let mut probe = old_range.start;
    if probe > 0 && bytes[probe - 1] == b'\r' {
        probe -= 1;
    }
    let win_start = crate::model::text_ops::line_start_at(content, probe);

    let mut new_win_end = new_end;
    if new_win_end < bytes.len() {
        if let Some(rel) = memchr::memchr2(b'\n', b'\r', &bytes[new_win_end..]) {
            let e = new_win_end + rel;
            new_win_end = if bytes[e] == b'\r' && bytes.get(e + 1) == Some(&b'\n') {
                e + 2
            } else {
                e + 1
            };
        } else {
            new_win_end = bytes.len();
        }
    }
    // Frontmatter decides which lines below it are headings at all, so rebuild
    // when the edit is in it or may have added or removed it.
    let (frontmatter, decided_at) = crate::markdown::engine::scan_frontmatter(content);
    let touches_frontmatter = if win_start == 0 {
        frontmatter.is_some()
            || crate::markdown::engine::frontmatter_may_close_in(&content[new_win_end..])
    } else {
        content.starts_with("---") && win_start < decided_at
    };
    if touches_frontmatter {
        return OutlinePatch::Rebuild;
    }
    let Some(old_win_end_signed) = (new_win_end as isize).checked_sub(byte_delta) else {
        return OutlinePatch::Rebuild;
    };
    if old_win_end_signed < win_start as isize {
        return OutlinePatch::Rebuild;
    }
    let old_win_end = old_win_end_signed as usize;

    // Bail out if the new edited window has any fence marker candidate.
    let new_slice = &content[win_start..new_win_end];
    if new_slice.contains("```") || new_slice.contains("~~~") {
        return OutlinePatch::Rebuild;
    }

    let Ok(inside_fence_idx) = check_fence_overlap(fences, win_start, old_win_end) else {
        return OutlinePatch::Rebuild;
    };

    if let Some(f_idx) = inside_fence_idx {
        if byte_delta != 0 {
            fences[f_idx].close_start = (fences[f_idx].close_start as isize + byte_delta) as u32;
            fences[f_idx].close_end = (fences[f_idx].close_end as isize + byte_delta) as u32;
            for f in &mut fences[f_idx + 1..] {
                f.open_start = (f.open_start as isize + byte_delta) as u32;
                f.open_end = (f.open_end as isize + byte_delta) as u32;
                f.close_start = (f.close_start as isize + byte_delta) as u32;
                f.close_end = (f.close_end as isize + byte_delta) as u32;
            }
        }
        if byte_delta != 0 || line_delta != 0 {
            let first_after = items.partition_point(|it| it.offset() < old_win_end);
            for it in &mut items[first_after..] {
                it.offset = (it.offset as isize + byte_delta) as u32;
                it.line_index = (it.line_index as isize + line_delta) as u32;
            }
        }
        return OutlinePatch::ShiftedOnly;
    }

    let first_ix = items.partition_point(|it| it.offset() < win_start);
    let end_ix = items.partition_point(|it| it.offset() < old_win_end);
    // A Setext heading depends on the two lines around its title. Rebuild if
    // the edit can affect a nearby underline or removed an old one entirely.
    let prev_end = win_start - crate::model::text_ops::line_ending_len_before(content, win_start);
    if first_ix > 0 && win_start > 0 {
        let prev = items[first_ix - 1].offset();
        if prev == crate::model::text_ops::line_start_at(content, prev_end)
            && atx_display_content_range(&content[prev..prev_end]).is_none()
        {
            return OutlinePatch::Rebuild;
        }
    }
    let mut probe = win_start;
    let (_, following) = raw_line_bounds(bytes, new_win_end, bytes.len());
    let (_, probe_end) = raw_line_bounds(bytes, following, bytes.len());
    while probe < probe_end {
        let (end, next) = raw_line_bounds(bytes, probe, probe_end);
        if setext_underline_level(&content[probe..end]).is_some() {
            return OutlinePatch::Rebuild;
        }
        probe = next;
    }

    let (mut new_items, _) = scan_raw_entries_range(content, win_start, new_win_end, 0);
    if !new_items.is_empty() {
        let base_line = line_index_at(&items[..first_ix], win_start);
        for it in &mut new_items {
            it.line_index += base_line;
        }
    }

    if byte_delta != 0 || line_delta != 0 {
        for it in &mut items[end_ix..] {
            it.offset = (it.offset as isize + byte_delta) as u32;
            it.line_index = (it.line_index as isize + line_delta) as u32;
        }
    }
    let headings_changed = first_ix != end_ix || !new_items.is_empty();
    if headings_changed {
        items.splice(first_ix..end_ix, new_items);
    }
    if byte_delta != 0 {
        let fence_after = fences.partition_point(|f| (f.open_start as usize) < old_win_end);
        for f in &mut fences[fence_after..] {
            f.open_start = (f.open_start as isize + byte_delta) as u32;
            f.open_end = (f.open_end as isize + byte_delta) as u32;
            f.close_start = (f.close_start as isize + byte_delta) as u32;
            f.close_end = (f.close_end as isize + byte_delta) as u32;
        }
    }
    if headings_changed {
        OutlinePatch::HeadingsChanged
    } else {
        OutlinePatch::ShiftedOnly
    }
}

/// Incrementally patch Raw-mode `items` and `fences` after an edit `old_range`
/// replaced by `new_len` bytes in `content`. Returns `false` if fence state may
/// have changed and a full scan is required.
#[cfg(test)]
pub fn patch_outline_items_raw(
    items: &mut Vec<OutlineItem>,
    fences: &mut [RawFence],
    content: &str,
    old_range: std::ops::Range<usize>,
    new_len: usize,
    line_delta: isize,
    line_index_at: impl FnOnce(&[OutlineItem], usize) -> u32,
) -> bool {
    let bytes = content.as_bytes();
    let new_end = old_range.start + new_len;
    if new_end > bytes.len() || old_range.start > old_range.end {
        return false;
    }
    let byte_delta = new_len as isize - (old_range.end - old_range.start) as isize;

    let mut probe = old_range.start;
    if probe > 0 && bytes[probe - 1] == b'\r' {
        probe -= 1;
    }
    let win_start = crate::model::text_ops::line_start_at(content, probe);

    let mut new_win_end = new_end;
    if new_win_end < bytes.len() {
        if let Some(rel) = memchr::memchr2(b'\n', b'\r', &bytes[new_win_end..]) {
            let e = new_win_end + rel;
            new_win_end = if bytes[e] == b'\r' && bytes.get(e + 1) == Some(&b'\n') {
                e + 2
            } else {
                e + 1
            };
        } else {
            new_win_end = bytes.len();
        }
    }
    let Some(old_win_end_signed) = (new_win_end as isize).checked_sub(byte_delta) else {
        return false;
    };
    if old_win_end_signed < win_start as isize {
        return false;
    }
    let old_win_end = old_win_end_signed as usize;

    let new_slice = &content[win_start..new_win_end];
    if new_slice.contains("```") || new_slice.contains("~~~") {
        return false;
    }

    let Ok(inside_fence_idx) = check_fence_overlap(fences, win_start, old_win_end) else {
        return false;
    };

    if let Some(f_idx) = inside_fence_idx {
        if byte_delta != 0 {
            fences[f_idx].close_start = (fences[f_idx].close_start as isize + byte_delta) as u32;
            fences[f_idx].close_end = (fences[f_idx].close_end as isize + byte_delta) as u32;
            for f in &mut fences[f_idx + 1..] {
                f.open_start = (f.open_start as isize + byte_delta) as u32;
                f.open_end = (f.open_end as isize + byte_delta) as u32;
                f.close_start = (f.close_start as isize + byte_delta) as u32;
                f.close_end = (f.close_end as isize + byte_delta) as u32;
            }
        }
        if byte_delta != 0 || line_delta != 0 {
            let first_after = items.partition_point(|it| it.offset < old_win_end);
            for it in &mut items[first_after..] {
                it.offset = (it.offset as isize + byte_delta) as usize;
                it.line_index = (it.line_index as isize + line_delta) as u32;
            }
        }
        return true;
    }

    let first_ix = items.partition_point(|it| it.offset < win_start);
    let end_ix = items.partition_point(|it| it.offset < old_win_end);
    let base_line = line_index_at(&items[..first_ix], win_start);
    let (new_entries, _) = scan_raw_entries_range(content, win_start, new_win_end, base_line);
    let new_items: Vec<OutlineItem> = new_entries
        .into_iter()
        .map(|e| OutlineItem {
            level: e.level,
            text: heading_display_text(content, e.offset()).into_owned(),
            offset: e.offset(),
            line_index: e.line_index,
        })
        .collect();

    if byte_delta != 0 || line_delta != 0 {
        for it in &mut items[end_ix..] {
            it.offset = (it.offset as isize + byte_delta) as usize;
            it.line_index = (it.line_index as isize + line_delta) as u32;
        }
    }
    if first_ix != end_ix || !new_items.is_empty() {
        items.splice(first_ix..end_ix, new_items);
    }
    if byte_delta != 0 {
        let fence_after = fences.partition_point(|f| (f.open_start as usize) < old_win_end);
        for f in &mut fences[fence_after..] {
            f.open_start = (f.open_start as isize + byte_delta) as u32;
            f.open_end = (f.open_end as isize + byte_delta) as u32;
            f.close_start = (f.close_start as isize + byte_delta) as u32;
            f.close_end = (f.close_end as isize + byte_delta) as u32;
        }
    }
    true
}

/// Index of the heading whose section holds `caret`: the last heading that
/// starts at or before it. `None` before the first heading.
#[cfg(test)]
pub fn current_heading(items: &[OutlineItem], caret: usize) -> Option<usize> {
    items
        .partition_point(|item| item.offset <= caret)
        .checked_sub(1)
}

/// Compact [`OutlineEntry`] counterpart of [`current_heading`].
pub fn current_heading_entry(items: &[OutlineEntry], caret: usize) -> Option<usize> {
    items
        .partition_point(|item| item.offset() <= caret)
        .checked_sub(1)
}

/// Which headings the collapsed strip draws when only `cap` lines fit:
/// `(item index, is current section)` for each line. Headings are sampled
/// evenly, and the line standing for the current section is the last
/// sample at or before it.
pub fn strip_sample(count: usize, cap: usize, current: Option<usize>) -> Vec<(usize, bool)> {
    let picked: Vec<usize> = if count <= cap {
        (0..count).collect()
    } else if cap == 0 {
        Vec::new()
    } else if cap == 1 {
        vec![0]
    } else {
        (0..cap).map(|i| i * (count - 1) / (cap - 1)).collect()
    };
    let active = current.and_then(|c| picked.iter().rposition(|&i| i <= c));
    picked
        .into_iter()
        .enumerate()
        .map(|(slot, index)| (index, Some(slot) == active))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::parse_document;

    fn items(text: &str) -> Vec<OutlineItem> {
        outline_items(&parse_document(text), text)
    }

    #[test]
    fn lists_levels_text_and_offsets() {
        let text = "# One\n\nbody\n\n## Two\n### Three\n";
        let got = items(text);
        let summary: Vec<_> = got.iter().map(|i| (i.level, i.text.as_str())).collect();
        assert_eq!(summary, [(1, "One"), (2, "Two"), (3, "Three")]);
        assert_eq!(got[1].offset, text.find("## Two").unwrap());
    }

    #[test]
    fn inline_markdown_is_stripped() {
        let got = items("# **bold** and `code` and [link](http://x.y)\n");
        assert_eq!(got[0].text, "bold and code and link");
    }

    #[test]
    fn fenced_code_comments_are_not_headings() {
        assert!(items("```\n# not a heading\n```\n").is_empty());
    }

    #[test]
    fn no_headings_gives_an_empty_outline() {
        assert!(items("just text\n\n- a list\n").is_empty());
        assert_eq!(current_heading(&[], 5), None);
    }

    #[test]
    fn current_heading_follows_the_caret() {
        let text = "intro\n# A\ntext\n## B\nmore\n# C\n";
        let got = items(text);
        assert_eq!(current_heading(&got, 0), None, "before the first heading");
        assert_eq!(current_heading(&got, text.find("# A").unwrap()), Some(0));
        assert_eq!(current_heading(&got, text.find("text").unwrap()), Some(0));
        assert_eq!(current_heading(&got, text.find("## B").unwrap()), Some(1));
        assert_eq!(current_heading(&got, text.find("more").unwrap()), Some(1));
        assert_eq!(current_heading(&got, text.len()), Some(2));
    }

    #[test]
    fn the_strip_shows_every_heading_when_they_fit() {
        let lines = strip_sample(3, 40, Some(1));
        assert_eq!(lines, [(0, false), (1, true), (2, false)]);
        assert!(strip_sample(3, 40, None).iter().all(|(_, on)| !on));
    }

    #[test]
    fn the_strip_is_sampled_when_too_long() {
        let lines = strip_sample(200, 40, Some(150));
        assert_eq!(lines.len(), 40);
        assert_eq!(lines[0].0, 0);
        assert_eq!(lines[39].0, 199, "keeps the last heading");
        assert_eq!(lines.iter().filter(|(_, on)| *on).count(), 1);
        let (index, _) = lines.iter().find(|(_, on)| *on).unwrap();
        assert!(
            *index <= 150 && 150 - *index < 6,
            "the nearest line before it"
        );
        assert!(strip_sample(5, 0, Some(1)).is_empty());
    }

    #[test]
    fn setext_headings_appear_in_both_outlines() {
        let text = "**First**\r\n===\r\nSecond\n---\n\n---\n\n```\nCode\n===\n```\n";
        let rendered = items(text);
        assert_eq!(rendered, outline_items_raw(text));
        assert_eq!(rendered.len(), 2);
        assert_eq!((rendered[0].level, rendered[0].text.as_str()), (1, "First"));
        assert_eq!(
            (rendered[1].level, rendered[1].text.as_str()),
            (2, "Second")
        );
    }

    #[test]
    fn raw_outline_rebuilds_when_an_edited_underline_changes_a_heading() {
        let (mut entries, mut fences) = outline_entries_and_fences_raw("Title\n---\nnext");
        assert_eq!(entries.len(), 1);
        assert_eq!(
            patch_outline_entries_raw(
                &mut entries,
                &mut fences,
                "Title\nnext",
                6..10,
                0,
                -1,
                |_, _| 1,
            ),
            OutlinePatch::Rebuild
        );
        assert_eq!(
            patch_outline_entries_raw(
                &mut Vec::new(),
                &mut fences,
                "Title\n---\nnext",
                6..6,
                4,
                1,
                |_, _| 1,
            ),
            OutlinePatch::Rebuild
        );
    }

    #[test]
    fn raw_outline_matches_parsed_outline_for_atx_and_fences() {
        let doc = "# One\r\n\r\n```\r\n# inside\r\n```\r\n## **Two** `code` ##\n~~~\n# tilde\n~~~\n    # indented\n> # quoted\n### Three\r";
        let expected = items(doc);
        let got = outline_items_raw(doc);
        assert_eq!(got, expected);
        assert_eq!(got.len(), 3);
    }

    #[test]
    fn incremental_outline_patch_matches_full_scan_across_random_edits() {
        let mut text = "# Top\n\npara one\n\n## Mid\n\n```\n# fenced\n```\n\n### End\n".to_string();
        let mut doc = parse_document(&text);
        let mut cached = outline_items(&doc, &text);
        let snippets = [
            "abc",
            "\n# Added\n",
            "\n```\n",
            "## ",
            "### Sub\nline\n",
            " ",
            "\n",
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for step in 0..150 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let a = (seed as usize) % (text.len() + 1);
            let b = ((seed >> 16) as usize) % (text.len() + 1);
            let mut start = a.min(b);
            let mut end = a.max(b).min((start + 24).min(text.len()));
            while !text.is_char_boundary(start) {
                start -= 1;
            }
            while !text.is_char_boundary(end) {
                end += 1;
            }
            let ins = if (seed >> 32).is_multiple_of(3) {
                ""
            } else {
                snippets[((seed >> 40) as usize) % snippets.len()]
            };
            text.replace_range(start..end, ins);
            doc.apply_edit(&text, start..end, ins.len());
            if let Some((_, restart, removed, inserted)) = doc.meta.last_splice {
                if !can_skip_outline_patch(
                    &cached,
                    &doc,
                    restart,
                    removed,
                    inserted,
                    doc.meta.last_byte_delta,
                ) {
                    patch_outline_items(
                        &mut cached,
                        &doc,
                        &text,
                        restart,
                        removed,
                        inserted,
                        doc.meta.last_byte_delta,
                    );
                }
            } else {
                cached = outline_items(&doc, &text);
            }
            assert_eq!(cached, outline_items(&doc, &text), "step {step}");
        }
    }

    #[test]
    fn raw_outline_skips_comments_and_fences_in_frontmatter() {
        let text = "---\ntitle: x\n# comment\n  ```\n---\nSetext\n---\n\n# Real\n";
        let (items, fences) = outline_items_and_fences_raw(text);
        let found: Vec<_> = items
            .iter()
            .map(|i| (i.text.as_str(), i.line_index))
            .collect();
        assert_eq!(found, [("Setext", 5), ("Real", 8)]);
        assert!(fences.is_empty());
        let doc = parse_document(text);
        assert_eq!(items, outline_items(&doc, text));
    }

    #[test]
    fn raw_outline_patch_matches_full_scan_when_frontmatter_changes() {
        let texts = [
            "---\ntitle: x\n# comment\n---\n\n# Real\n\ntext\n",
            "---\r\ntitle: x\r\n# comment\r\n---\r\n# Real\r\n",
            "---\ntitle: x\n# comment\n# more\n",
            "--\ntitle: x\n# comment\n---\n# Real\n",
            "# Top\n\ntext\n",
        ];
        let snippets = [
            "",
            "-",
            "---\n",
            "---\na: b\n",
            "x",
            "\n",
            "# h\n",
            "a: b\n",
        ];
        let mut patched = 0;
        for text in texts {
            for start in 0..=text.len() {
                for len in [0, 1, 4, 5] {
                    let end = (start + len).min(text.len());
                    for ins in snippets {
                        let mut new = text.to_string();
                        new.replace_range(start..end, ins);
                        let lines =
                            |t: &str| crate::model::text_ops::count_line_endings(t.as_bytes());
                        let (mut items, mut fences) = outline_entries_and_fences_raw(text);
                        let outcome = patch_outline_entries_raw(
                            &mut items,
                            &mut fences,
                            &new,
                            start..end,
                            ins.len(),
                            lines(&new) as isize - lines(text) as isize,
                            |_, at| lines(&new[..at]) as u32,
                        );
                        if outcome != OutlinePatch::Rebuild {
                            patched += 1;
                            assert_eq!(
                                (items, fences),
                                outline_entries_and_fences_raw(&new),
                                "{text:?} {start}..{end} -> {ins:?}"
                            );
                        }
                    }
                }
            }
        }
        assert!(patched > 500, "only {patched} edits were patched");
    }

    #[test]
    fn incremental_raw_outline_patch_matches_full_scan_across_random_edits() {
        let mut text = "# Top\n\npara one\n\n## Mid\r\n\r\n```\n# fenced\n```\n\n~~~\n# tilde\n~~~\n\n### End\n".to_string();
        let (mut cached, mut fences) = outline_items_and_fences_raw(&text);
        let snippets = [
            "abc",
            "\n# Added\n",
            "\r\n## CRLF Heading\r\n",
            "\n```\n",
            "\n~~~\n",
            "## ",
            "### Sub\nline\n",
            " ",
            "\n",
            "\r",
            "\r\n",
            "é😀",
        ];
        let mut seed = 0xD1B5_4A32_D192_ED03u64;
        let mut patched_count = 0usize;
        for step in 0..200 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let a = (seed as usize) % (text.len() + 1);
            let b = ((seed >> 16) as usize) % (text.len() + 1);
            let mut start = a.min(b);
            let mut end = a.max(b).min((start + 24).min(text.len()));
            while !text.is_char_boundary(start) {
                start -= 1;
            }
            while !text.is_char_boundary(end) {
                end += 1;
            }
            let ins = if (seed >> 32).is_multiple_of(3) {
                ""
            } else {
                snippets[((seed >> 40) as usize) % snippets.len()]
            };
            let old_lines = crate::model::text_ops::count_line_endings(text.as_bytes());
            text.replace_range(start..end, ins);
            let new_lines = crate::model::text_ops::count_line_endings(text.as_bytes());
            let line_delta = new_lines as isize - old_lines as isize;
            let ok = patch_outline_items_raw(
                &mut cached,
                &mut fences,
                &text,
                start..end,
                ins.len(),
                line_delta,
                |_, off| crate::model::text_ops::count_line_endings(&text.as_bytes()[..off]) as u32,
            );
            if ok {
                patched_count += 1;
            } else {
                (cached, fences) = outline_items_and_fences_raw(&text);
            }
            assert_eq!(cached, outline_items_raw(&text), "step {step}");
        }
        assert!(patched_count > 50, "only {patched_count}/200 patched");
    }
}

/// The anchor GitHub and most Markdown tools give a heading: lowercase,
/// punctuation dropped, spaces turned into hyphens. `## Next steps!` is
/// `next-steps`.
pub fn heading_slug(text: &str) -> String {
    text.trim()
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|c| {
            c.is_alphanumeric()
                || matches!(c, ' ' | '-' | '_')
                || c.general_category_group() == GeneralCategoryGroup::Mark
        })
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

/// The heading a `#fragment` link points to. Headings with the same anchor
/// are told apart as `name`, `name-1`, `name-2`, as on GitHub. Failing
/// that, a fragment that is a heading's own text (any case) also matches,
/// for links written by hand as `#Next steps`.
#[cfg(test)]
pub fn find_heading_anchor(items: &[OutlineItem], fragment: &str) -> Option<usize> {
    let wanted = fragment.trim().to_lowercase();
    if wanted.is_empty() {
        return None;
    }
    // The keys are assigned anchors, and the values record the last suffix
    // tried for that base. A literal heading can occupy a generated suffix.
    let mut assigned = std::collections::HashMap::<String, usize>::new();
    for item in items {
        let slug = heading_slug(&item.text);
        let mut anchor = slug.clone();
        let mut suffix = assigned.get(&slug).copied().unwrap_or(0);
        while assigned.contains_key(&anchor) {
            suffix += 1;
            anchor = format!("{slug}-{suffix}");
        }
        if anchor == wanted {
            return Some(item.offset);
        }
        if suffix > 0 {
            assigned.insert(slug, suffix);
        }
        assigned.insert(anchor, 0);
    }
    items
        .iter()
        .find(|item| item.text.trim().to_lowercase() == wanted)
        .map(|item| item.offset)
}

/// Compact [`OutlineEntry`] counterpart of [`find_heading_anchor`], extracting
/// heading display text from `content` (and `parsed` when present) on demand.
pub fn find_heading_anchor_in(
    entries: &[OutlineEntry],
    content: &str,
    parsed: Option<&ParsedDocument>,
    fragment: &str,
) -> Option<usize> {
    let wanted = fragment.trim().to_lowercase();
    if wanted.is_empty() {
        return None;
    }
    let mut assigned = std::collections::HashMap::<String, usize>::new();
    for &entry in entries {
        let title = heading_display_text_in(content, parsed, entry);
        let slug = heading_slug(&title);
        let mut anchor = slug.clone();
        let mut suffix = assigned.get(&slug).copied().unwrap_or(0);
        while assigned.contains_key(&anchor) {
            suffix += 1;
            anchor = format!("{slug}-{suffix}");
        }
        if anchor == wanted {
            return Some(entry.offset());
        }
        if suffix > 0 {
            assigned.insert(slug, suffix);
        }
        assigned.insert(anchor, 0);
    }
    entries
        .iter()
        .find(|&&entry| {
            heading_display_text_in(content, parsed, entry)
                .trim()
                .to_lowercase()
                == wanted
        })
        .map(|entry| entry.offset())
}

#[cfg(test)]
mod anchor_tests {
    use super::*;

    fn item(text: &str, offset: usize) -> OutlineItem {
        OutlineItem {
            level: 2,
            text: text.into(),
            offset,
            line_index: 0,
        }
    }

    #[test]
    fn slugs_match_common_markdown_anchors() {
        assert_eq!(heading_slug("Decisions"), "decisions");
        assert_eq!(heading_slug("Next steps!"), "next-steps");
        assert_eq!(heading_slug("Q&A: 2026 plan"), "qa-2026-plan");
        assert_eq!(heading_slug("snake_case and-dash"), "snake_case-and-dash");
        assert_eq!(heading_slug("Café notes"), "café-notes");
    }

    #[test]
    fn anchors_find_headings_including_repeats() {
        let items = [
            item("Intro", 0),
            item("Notes", 10),
            item("Decisions", 20),
            item("Notes", 30),
        ];
        assert_eq!(find_heading_anchor(&items, "decisions"), Some(20));
        assert_eq!(find_heading_anchor(&items, "Decisions"), Some(20));
        assert_eq!(find_heading_anchor(&items, "notes"), Some(10));
        assert_eq!(find_heading_anchor(&items, "notes-1"), Some(30));
        assert_eq!(find_heading_anchor(&items, "missing"), None);
        assert_eq!(find_heading_anchor(&items, ""), None);
    }

    #[test]
    fn generated_anchors_skip_all_assigned_names() {
        let items = [
            item("Notes", 0),
            item("Notes-1", 10),
            item("Notes", 20),
            item("Notes-2", 30),
            item("Notes", 40),
        ];
        assert_eq!(find_heading_anchor(&items, "notes"), Some(0));
        assert_eq!(find_heading_anchor(&items, "notes-1"), Some(10));
        assert_eq!(find_heading_anchor(&items, "notes-2"), Some(20));
        assert_eq!(find_heading_anchor(&items, "notes-2-1"), Some(30));
        assert_eq!(find_heading_anchor(&items, "notes-3"), Some(40));
    }

    #[test]
    fn anchors_keep_combining_marks_in_multiword_headings() {
        let items = [item("Cafe\u{0301} notes!", 5)];
        assert_eq!(heading_slug(&items[0].text), "cafe\u{0301}-notes");
        assert_eq!(find_heading_anchor(&items, "cafe\u{0301}-notes"), Some(5));
    }

    #[test]
    fn a_heading_text_written_out_also_matches() {
        let items = [item("Next steps", 5)];
        assert_eq!(find_heading_anchor(&items, "Next steps"), Some(5));
        assert_eq!(find_heading_anchor(&items, "next-steps"), Some(5));
    }

    #[test]
    fn compact_outline_entries_match_full_items_and_anchors() {
        let doc_text = "# **Bold** Intro\n\n## See [Docs][d]\n\n## Notes\n\n## Notes\n\n[d]: https://example.com\n";
        let parsed = parse_document(doc_text);
        let entries = outline_entries(&parsed, doc_text);
        let items = outline_items(&parsed, doc_text);
        assert_eq!(entries.len(), items.len());
        for (e, it) in entries.iter().zip(items.iter()) {
            assert_eq!(e.offset(), it.offset);
            assert_eq!(e.line_index, it.line_index);
            assert_eq!(e.level, it.level);
            let title = heading_display_text_in(doc_text, Some(&parsed), *e);
            assert_eq!(title, it.text);
            assert_eq!(e.char_len as usize, it.text.chars().count());
        }
        assert_eq!(
            find_heading_anchor_in(&entries, doc_text, Some(&parsed), "see-docs"),
            Some(items[1].offset)
        );
        assert_eq!(
            find_heading_anchor_in(&entries, doc_text, Some(&parsed), "notes-1"),
            Some(items[3].offset)
        );
        assert_eq!(
            find_heading_anchor_in(&entries, doc_text, Some(&parsed), "Bold Intro"),
            Some(items[0].offset)
        );
    }

    #[test]
    fn compact_raw_outline_patch_matches_full_scan_across_random_edits() {
        let mut text = "# Top\n\npara one\n\n## Mid\r\n\r\n```\n# fenced\n```\n\n~~~\n# tilde\n~~~\n\n### End\n".to_string();
        let (mut cached, mut fences) = outline_entries_and_fences_raw(&text);
        let snippets = [
            "abc",
            "\n# Added\n",
            "\r\n## CRLF Heading\r\n",
            "\n```\n",
            "\n~~~\n",
            "## ",
            "### Sub\nline\n",
            " ",
            "\n",
            "\r",
            "\r\n",
            "é😀",
        ];
        let mut seed = 0x517c_c1b7_2722_0a95u64;
        let mut shifted_only = 0usize;
        let mut headings_changed = 0usize;
        for step in 0..250 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let a = (seed as usize) % (text.len() + 1);
            let b = ((seed >> 16) as usize) % (text.len() + 1);
            let mut start = a.min(b);
            let mut end = a.max(b).min((start + 24).min(text.len()));
            while !text.is_char_boundary(start) {
                start -= 1;
            }
            while !text.is_char_boundary(end) {
                end += 1;
            }
            let ins = if (seed >> 32).is_multiple_of(3) {
                ""
            } else {
                snippets[((seed >> 40) as usize) % snippets.len()]
            };
            let old_lines = crate::model::text_ops::count_line_endings(text.as_bytes());
            text.replace_range(start..end, ins);
            let new_lines = crate::model::text_ops::count_line_endings(text.as_bytes());
            let line_delta = new_lines as isize - old_lines as isize;
            let outcome = patch_outline_entries_raw(
                &mut cached,
                &mut fences,
                &text,
                start..end,
                ins.len(),
                line_delta,
                |_, off| crate::model::text_ops::count_line_endings(&text.as_bytes()[..off]) as u32,
            );
            match outcome {
                OutlinePatch::ShiftedOnly => shifted_only += 1,
                OutlinePatch::HeadingsChanged => headings_changed += 1,
                OutlinePatch::Rebuild => {
                    (cached, fences) = outline_entries_and_fences_raw(&text);
                }
            }
            let (expected, expected_fences) = outline_entries_and_fences_raw(&text);
            assert_eq!(cached, expected, "entries mismatch at step {step}");
            assert_eq!(fences, expected_fences, "fences mismatch at step {step}");
        }
        assert!(
            shifted_only > 20,
            "expected shifted_only patches, got {shifted_only}"
        );
        assert!(
            headings_changed > 20,
            "expected headings_changed patches, got {headings_changed}"
        );
    }
}
