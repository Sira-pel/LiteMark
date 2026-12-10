//! GFM table detection: pipes, cells, delimiter rows and column alignment.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TableColumnAlign {
    /// Delimiter is plain `---`. A table edit must not turn this into `:---`.
    #[default]
    None,
    Left,
    Center,
    Right,
}

pub(super) fn code_span_ranges(line: &str) -> Vec<std::ops::Range<usize>> {
    let bytes = line.as_bytes();
    let mut ranges = Vec::new();
    // No backtick, no code span (and no allocation).
    let Some(mut index) = memchr::memchr(b'`', bytes) else {
        return ranges;
    };
    let mut failed_widths: u64 = 0;
    let mut failed_wide: Vec<usize> = Vec::new();
    while index < bytes.len() {
        let open = index;
        while index < bytes.len() && bytes[index] == b'`' {
            index += 1;
        }
        let width = index - open;
        let already_failed = if width < 64 {
            (failed_widths & (1u64 << width)) != 0
        } else {
            failed_wide.contains(&width)
        };
        if !already_failed {
            let mut cursor = index;
            let mut closed_at = None;
            while let Some(rel) = memchr::memchr(b'`', &bytes[cursor..]) {
                let close = cursor + rel;
                cursor = close;
                while cursor < bytes.len() && bytes[cursor] == b'`' {
                    cursor += 1;
                }
                if cursor - close == width {
                    closed_at = Some(cursor);
                    break;
                }
            }
            if let Some(end) = closed_at {
                ranges.push(open..end);
                index = end;
            } else if width < 64 {
                failed_widths |= 1u64 << width;
            } else {
                failed_wide.push(width);
            }
        }
        let Some(rel) = memchr::memchr(b'`', &bytes[index..]) else {
            break;
        };
        index += rel;
    }
    ranges
}

/// `ranges` must be sorted and non-overlapping (as `code_span_ranges` and
/// `merge_ranges` return them).
pub(super) fn index_in_ranges(ranges: &[std::ops::Range<usize>], index: usize) -> bool {
    let after = ranges.partition_point(|range| range.start <= index);
    after > 0 && index < ranges[after - 1].end
}

pub(super) fn separator_pipe(bytes: &[u8], code: &[std::ops::Range<usize>], index: usize) -> bool {
    if index >= bytes.len() || bytes[index] != b'|' || index_in_ranges(code, index) {
        return false;
    }
    let mut slashes = 0usize;
    let mut look = index;
    while look > 0 && bytes[look - 1] == b'\\' && !index_in_ranges(code, look - 1) {
        slashes += 1;
        look -= 1;
    }
    slashes.is_multiple_of(2)
}

#[inline]
fn pipe_unescaped_plain(bytes: &[u8], index: usize) -> bool {
    let mut slashes = 0usize;
    let mut look = index;
    while look > 0 && bytes[look - 1] == b'\\' {
        slashes += 1;
        look -= 1;
    }
    slashes.is_multiple_of(2)
}

/// Byte offsets of `|` that are not escaped with a backslash or inside code.
pub fn unescaped_pipe_offsets(line: &str) -> Vec<usize> {
    let bytes = line.as_bytes();
    let code = code_span_ranges(line);
    let mut offsets = Vec::new();
    let mut scan = 0usize;
    while let Some(rel) = memchr::memchr(b'|', &bytes[scan..]) {
        let index = scan + rel;
        if separator_pipe(bytes, &code, index) {
            offsets.push(index);
        }
        scan = index + 1;
    }
    offsets
}

pub(crate) fn table_cell_ranges(line: &str) -> Vec<std::ops::Range<usize>> {
    table_cell_ranges_with_pipe(line).0
}

#[inline]
pub(super) fn table_cell_ranges_into(line: &str, out: &mut Vec<std::ops::Range<usize>>) {
    let _ = table_cell_ranges_with_pipe_into(line, out);
}

pub(super) fn table_cell_ranges_with_pipe(line: &str) -> (Vec<std::ops::Range<usize>>, bool) {
    let mut ranges = Vec::new();
    let has_pipe = table_cell_ranges_with_pipe_into(line, &mut ranges);
    (ranges, has_pipe)
}

pub(super) fn table_cell_ranges_with_pipe_into(
    line: &str,
    ranges: &mut Vec<std::ops::Range<usize>>,
) -> bool {
    ranges.clear();
    let bytes = line.as_bytes();
    let mut start = 0;
    while start < bytes.len() && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    let mut end = bytes.len();
    while end > start && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    if start >= end {
        return false;
    }

    // Fast path: no backticks -> no code spans, jump directly between `|` via SIMD memchr.
    if memchr::memchr(b'`', &bytes[start..end]).is_none() {
        let mut has_pipe = false;
        if bytes[start] == b'|' {
            has_pipe = true;
            start += 1;
        }
        while start < end {
            let cell_start = start;
            let mut scan = start;
            let mut found_pipe = None;
            while let Some(rel) = memchr::memchr(b'|', &bytes[scan..end]) {
                let at = scan + rel;
                if pipe_unescaped_plain(bytes, at) {
                    found_pipe = Some(at);
                    break;
                }
                scan = at + 1;
            }
            if let Some(at) = found_pipe {
                ranges.push(cell_start..at);
                has_pipe = true;
                start = at + 1;
                if start >= end {
                    break;
                }
            } else {
                ranges.push(cell_start..end);
                break;
            }
        }
        return has_pipe;
    }

    let code = code_span_ranges(line);
    let mut has_pipe = false;
    if separator_pipe(bytes, &code, start) {
        has_pipe = true;
        start += 1;
    }
    let mut code_idx = code.partition_point(|span| span.end <= start);
    while start < end {
        let cell_start = start;
        let mut found_pipe = false;
        while start < end {
            while code_idx < code.len() && code[code_idx].end <= start {
                code_idx += 1;
            }
            let next_code_start = code.get(code_idx).map_or(end, |span| span.start.min(end));
            if start == next_code_start && code_idx < code.len() {
                start = code[code_idx].end.min(end);
                code_idx += 1;
                continue;
            }
            // Scan plain slice `start..next_code_start` with SIMD `memchr`.
            if let Some(rel) = memchr::memchr(b'|', &bytes[start..next_code_start]) {
                let at = start + rel;
                if separator_pipe(bytes, &code, at) {
                    start = at;
                    found_pipe = true;
                    break;
                }
                start = at + 1;
            } else {
                start = next_code_start;
            }
        }
        let cell_end = start.min(end);
        ranges.push(cell_start..cell_end);
        if found_pipe {
            has_pipe = true;
            start += 1;
            if start >= end {
                break;
            }
        } else {
            break;
        }
    }
    has_pipe
}

/// Cell text between unescaped pipes. `\|` stays inside the cell.
#[cfg(test)]
pub fn split_table_cells(line: &str) -> Vec<String> {
    table_cell_ranges(line)
        .into_iter()
        .map(|range| line[range].trim().to_string())
        .collect()
}

/// `---` is unset, `:---` is left, `:---:` is center, and `---:` is right.
pub fn table_column_align(cell: &str) -> TableColumnAlign {
    let cell = cell.trim();
    if !cell.contains('-') {
        return TableColumnAlign::None;
    }
    match (cell.starts_with(':'), cell.ends_with(':')) {
        (true, true) => TableColumnAlign::Center,
        (true, false) => TableColumnAlign::Left,
        (false, true) => TableColumnAlign::Right,
        (false, false) => TableColumnAlign::None,
    }
}

pub(super) fn is_delimiter_cell(cell: &str) -> bool {
    let bytes = cell.as_bytes();
    let mut index = 0;
    let mut end = bytes.len();
    while index < end && bytes[index] == b' ' {
        index += 1;
    }
    while end > index && bytes[end - 1] == b' ' {
        end -= 1;
    }
    if index >= end {
        return false;
    }
    if bytes[index] == b':' {
        index += 1;
    }
    while index < end && bytes[index] == b' ' {
        index += 1;
    }
    let hyphens_at = index;
    while index < end && bytes[index] == b'-' {
        index += 1;
    }
    if index == hyphens_at {
        return false;
    }
    while index < end && bytes[index] == b' ' {
        index += 1;
    }
    if index < end && bytes[index] == b':' {
        index += 1;
    }
    index == end
}

pub(crate) fn delimiter_alignments(line: &str) -> Option<Vec<TableColumnAlign>> {
    let (ranges, has_pipe) = table_cell_ranges_with_pipe(line);
    if !has_pipe || ranges.is_empty() {
        return None;
    }
    let mut alignments = Vec::with_capacity(ranges.len());
    for range in ranges {
        let cell = &line[range];
        if !is_delimiter_cell(cell) {
            return None;
        }
        alignments.push(table_column_align(cell));
    }
    Some(alignments)
}

#[inline]
pub(super) fn is_empty_table_row(line: &str) -> bool {
    // Match the block parser's blank lines so a table cannot span an Empty
    // line. A lone `|` padded by ASCII whitespace also ends the table.
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() {
        return true;
    }
    match bytes[i] {
        b'|' => bytes[i + 1..].iter().all(|b| b.is_ascii_whitespace()),
        b if b == 0x0b || !b.is_ascii() => line_is_blank(&line[i..]),
        _ => false,
    }
}

#[inline]
pub(crate) fn line_breaks_table(line: &str) -> bool {
    line_breaks_table_in_context(line, false)
}

#[inline]
fn line_breaks_table_in_context(line: &str, permissive_fences: bool) -> bool {
    let body = strip_all_space_and_tab(line);
    let Some(&first) = body.as_bytes().first() else {
        return true;
    };
    match first {
        b'|' => false,
        b'>' => true,
        b'\r' => is_blank_line(body),
        b'#' => atx_heading(body).is_some(),
        b'`' | b'~' if permissive_fences => trimmed_starts_with_triple(body, Some(first), first),
        b'`' | b'~' => opening_fence(body).is_some(),
        b'-' | b'*' => is_thematic_break(body) || is_list_marker_line(body),
        b'_' => is_thematic_break(body),
        b'+' | b'0'..=b'9' => is_list_marker_line(body),
        b'<' => is_html_block_start(body),
        b'[' => is_footnote_definition(body),
        b if permissive_fences && (b < b' ' || !b.is_ascii()) => {
            let trimmed = body.trim_start();
            trimmed.starts_with("```") || trimmed.starts_with("~~~")
        }
        _ => false,
    }
}

pub(super) struct TableBlock {
    pub(super) last: usize,
    pub(super) last_byte_end: usize,
    pub(super) delimiter: usize,
    pub(super) alignments: Vec<TableColumnAlign>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct DetectedTable {
    pub(super) first: usize,
    pub(super) last: usize,
    pub(super) delimiter: usize,
    pub(super) source: std::ops::Range<usize>,
    pub(super) alignments: Arc<[TableColumnAlign]>,
}

pub(super) fn table_block(
    header: SourceLine<'_>,
    delimiter: Option<SourceLine<'_>>,
    text: &str,
    start: usize,
    permissive_fences: bool,
    header_cells: &mut Vec<std::ops::Range<usize>>,
) -> Option<TableBlock> {
    // A header row needs a pipe; most lines have none, so check that first.
    if memchr::memchr(b'|', header.text.as_bytes()).is_none() || line_breaks_table(header.text) {
        return None;
    }
    let delim = delimiter?;
    if leading_column(header.text) >= 4 {
        return None;
    }
    if leading_column(delim.text) >= 4 {
        return None;
    }
    let delim_first = delim
        .text
        .as_bytes()
        .iter()
        .copied()
        .find(|b| !b.is_ascii_whitespace())?;
    if !matches!(delim_first, b'|' | b':' | b'-') {
        return None;
    }
    let has_pipe = table_cell_ranges_with_pipe_into(header.text, header_cells);
    if !has_pipe || header_cells.is_empty() {
        return None;
    }
    let alignments = delimiter_alignments(delim.text)?;
    if alignments.len() != header_cells.len() {
        return None;
    }
    let mut last = start + 1;
    let mut last_byte_end = delim.start + delim.text.len();
    let bytes = text.as_bytes();
    let mut pos = delim.end;
    let mut index = start + 2;
    while pos < bytes.len() {
        let (text_end, next_pos) = match memchr::memchr2(b'\n', b'\r', &bytes[pos..]) {
            None => (bytes.len(), bytes.len()),
            Some(skip) => {
                let at = pos + skip;
                let crlf = bytes[at] == b'\r' && bytes.get(at + 1) == Some(&b'\n');
                (at, at + 1 + usize::from(crlf))
            }
        };
        let row_text = &text[pos..text_end];
        // Table rows keep the list/quote tracker active. Match the fence
        // precedence in `parse_lines` so the table cannot resume after a fence.
        if line_breaks_table_in_context(row_text, permissive_fences) || is_empty_table_row(row_text)
        {
            break;
        }
        last = index;
        last_byte_end = text_end;
        index += 1;
        pos = next_pos;
    }
    Some(TableBlock {
        last,
        last_byte_end,
        delimiter: start + 1,
        alignments,
    })
}
