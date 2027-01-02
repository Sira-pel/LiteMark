use super::engine::{
    can_close_highlight, can_open_highlight, code_span_has_padding, detect_frontmatter,
    is_double_tilde_strike, is_escaped_at,
};
use std::sync::Arc;

mod blocks;
mod lists;
mod rich;
mod tables;

pub(crate) use blocks::*;
pub use lists::*;
use rich::*;
pub use tables::*;

#[derive(Clone, Copy)]
pub(super) struct SourceLine<'a> {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) text: &'a str,
}

/// Source lines of a text from a line start to the end (plus the empty last
/// line after a final line ending), split lazily on demand with a stack-only
/// 1-line lookahead buffer (zero heap allocations).
pub(super) struct LineSource<'a> {
    text: &'a str,
    /// Optional 1-line lookahead already split ahead of the next line to yield.
    peek: Option<SourceLine<'a>>,
    /// Byte where the next unsplit line starts.
    next: usize,
    /// Cached `text.is_empty() || text.ends_with(['\n', '\r'])`.
    has_trailing_empty: bool,
    /// Every line, including any final empty one, has been split.
    done: bool,
}

impl<'a> LineSource<'a> {
    #[inline]
    fn from(text: &'a str, from: usize) -> Self {
        let bytes = text.as_bytes();
        let has_trailing_empty = bytes.is_empty() || matches!(bytes.last(), Some(b'\n' | b'\r'));
        Self {
            text,
            peek: None,
            next: from,
            has_trailing_empty,
            done: false,
        }
    }

    /// Streaming view of all lines of `text` starting at byte 0.
    #[inline]
    fn all(text: &'a str) -> Self {
        Self::from(text, 0)
    }

    #[inline]
    fn next_line(&mut self) -> Option<SourceLine<'a>> {
        if let Some(line) = self.peek.take() {
            return Some(line);
        }
        self.read_next()
    }

    #[inline]
    fn peek_next(&mut self) -> Option<SourceLine<'a>> {
        if self.peek.is_none() && !self.done {
            self.peek = self.read_next();
        }
        self.peek
    }

    #[inline]
    fn read_next(&mut self) -> Option<SourceLine<'a>> {
        if self.done {
            return None;
        }
        let bytes = self.text.as_bytes();
        let start = self.next;
        if start >= bytes.len() {
            self.done = true;
            if self.has_trailing_empty {
                return Some(SourceLine {
                    start: bytes.len(),
                    end: bytes.len(),
                    text: "",
                });
            }
            return None;
        }
        let (text_end, end) = match memchr::memchr2(b'\n', b'\r', &bytes[start..]) {
            None => (bytes.len(), bytes.len()),
            Some(skip) => {
                let at = start + skip;
                let crlf = bytes[at] == b'\r' && bytes.get(at + 1) == Some(&b'\n');
                (at, at + 1 + usize::from(crlf))
            }
        };
        self.next = end;
        if end >= bytes.len() && !self.has_trailing_empty {
            self.done = true;
        }
        Some(SourceLine {
            start,
            end,
            text: &self.text[start..text_end],
        })
    }
}

// ============================================================================
// Line-Indexed Syntax Projection & Offset Map for Unified True WYSIWYG Editor
// ============================================================================

fn is_blank_line(line: &str) -> bool {
    line.bytes()
        .all(|byte| matches!(byte, b' ' | b'\t' | b'\r'))
}

fn strip_all_space_and_tab(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
        index += 1;
    }
    &line[index..]
}

fn is_thematic_break(line: &str) -> bool {
    let bytes = line.as_bytes();
    let Some(&marker) = bytes.first() else {
        return false;
    };
    if !matches!(marker, b'-' | b'_' | b'*') {
        return false;
    }
    let mut count = 0;
    for &byte in bytes {
        if byte == marker {
            count += 1;
        } else if !matches!(byte, b' ' | b'\t' | b'\r') {
            return false;
        }
    }
    count >= 3
}

fn marker_run(body: &str) -> Option<(u8, usize)> {
    let bytes = body.as_bytes();
    let marker = *bytes.first()?;
    if marker != b'`' && marker != b'~' {
        return None;
    }
    let mut length = 0;
    while length < bytes.len() && bytes[length] == marker {
        length += 1;
    }
    if length < 3 || (marker == b'`' && bytes[length..].contains(&b'`')) {
        return None;
    }
    Some((marker, length))
}

fn opening_fence(line: &str) -> Option<(u8, usize)> {
    marker_run(line)
}

fn is_list_marker_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let rest = if matches!(bytes[0], b'-' | b'+' | b'*') {
        &bytes[1..]
    } else if bytes[0].is_ascii_digit() {
        let mut index = 0;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == 0 || index > 9 || index >= bytes.len() {
            return false;
        }
        if !matches!(bytes[index], b'.' | b')') {
            return false;
        }
        &bytes[index + 1..]
    } else {
        return false;
    };
    rest.is_empty() || matches!(rest[0], b' ' | b'\t' | b'\r')
}

fn is_html_block_tag(name: &[u8]) -> bool {
    let Ok(key) = std::str::from_utf8(name) else {
        return false;
    };
    if key.is_empty() || key.len() > 16 {
        return false;
    }
    const TAGS: &str = "address article aside base basefont blockquote body caption center col colgroup dd details dialog dir div dl dt fieldset figcaption figure footer form frame frameset h1 h2 h3 h4 h5 h6 head header hr html iframe legend li link main menu menuitem nav noframes ol optgroup option p param search section summary table tbody td tfoot th thead title tr track ul";
    TAGS.split(' ').any(|tag| tag.eq_ignore_ascii_case(key))
}

fn html_block_type_1_to_6(rest: &[u8]) -> bool {
    const TYPE_1: [&[u8]; 4] = [b"script", b"pre", b"style", b"textarea"];
    for tag in TYPE_1 {
        if rest.len() < tag.len() || !rest[..tag.len()].eq_ignore_ascii_case(tag) {
            continue;
        }
        if rest.len() == tag.len() {
            return true;
        }
        let next = rest[tag.len()];
        if next.is_ascii_whitespace() || next == b'>' {
            return true;
        }
    }
    if rest.starts_with(b"!--") || rest.starts_with(b"?") || rest.starts_with(b"![CDATA[") {
        return true;
    }
    if rest.len() >= 2 && rest[0] == b'!' && rest[1].is_ascii_alphabetic() {
        return true;
    }
    let slash = usize::from(rest.first() == Some(&b'/'));
    let tail = &rest[slash..];
    let mut name_len = 0;
    while name_len < tail.len() && tail[name_len].is_ascii_alphanumeric() {
        name_len += 1;
    }
    if !is_html_block_tag(&tail[..name_len]) {
        return false;
    }
    let after = &tail[name_len..];
    after.is_empty()
        || matches!(after[0], b' ' | b'\t' | b'\r' | b'\n' | b'>')
        || after.starts_with(b"/>")
}

fn is_html_block_start(line: &str) -> bool {
    let bytes = line.as_bytes();
    bytes.first() == Some(&b'<') && html_block_type_1_to_6(&bytes[1..])
}

fn is_ascii_punctuation(byte: u8) -> bool {
    matches!(byte, b'!'..=b'/' | b':'..=b'@' | b'['..=b'`' | b'{'..=b'~')
}

fn is_pulldown_whitespace(byte: u8) -> bool {
    (0x09..=0x0d).contains(&byte) || byte == b' '
}

fn footnote_label_byte_len(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut only_white_space = true;
    let mut codepoints = 0usize;
    loop {
        if codepoints >= 1000 {
            return None;
        }
        match *bytes.get(index)? {
            b'[' => return None,
            b']' => break,
            b'|' if index > 0 && bytes[index - 1] == b'\\' => {
                index += 1;
                only_white_space = false;
            }
            b'\\' if bytes.get(index + 1) == Some(&b'|') => {
                index += 2;
                codepoints += 1;
                only_white_space = false;
            }
            b'\\'
                if bytes
                    .get(index + 1)
                    .is_some_and(|byte| is_ascii_punctuation(*byte)) =>
            {
                index += 2;
                codepoints += 2;
                only_white_space = false;
            }
            byte if is_pulldown_whitespace(byte) => {
                let start = index;
                let mut whitespaces = 0usize;
                while index < bytes.len() && is_pulldown_whitespace(bytes[index]) {
                    if matches!(bytes[index], b'\n' | b'\r') {
                        return None;
                    }
                    whitespaces += if bytes[index] == b' ' { 1 } else { 2 };
                    index += 1;
                }
                if whitespaces > 1 {
                    codepoints += index - start;
                } else {
                    codepoints += 1;
                }
            }
            byte => {
                only_white_space = false;
                index += 1;
                if byte & 0b1000_0000 != 0 {
                    codepoints += 1;
                }
            }
        }
    }
    if only_white_space {
        None
    } else {
        Some(index + 1)
    }
}

fn is_footnote_definition(line: &str) -> bool {
    let bytes = line.as_bytes();
    if !bytes.starts_with(b"[^") {
        return false;
    }
    let Some(label_len) = footnote_label_byte_len(&line[2..]) else {
        return false;
    };
    bytes.get(2 + label_len) == Some(&b':')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Empty,
    Paragraph,
    Heading {
        level: u8,
    }, // 1..=6
    SetextUnderline,
    Blockquote,
    ListItem {
        ordered: bool,
        number: u32,
        task: Option<bool>, // Some(true) = [x], Some(false) = [ ], None = normal bullet/number
        indent_cols: u16,
        /// Byte offset of `"[ ]"` or `"[x]"` relative to `source.start`, or `u16::MAX` if none.
        checkbox_offset: u16,
    },
    CodeFence {
        /// Line-relative byte range of the trimmed language info string (`0..0` = none).
        lang: LineRange,
        opening: bool,
    },
    CodeLine,
    HorizontalRule,
    Frontmatter {
        delimiter: bool,
    },
    TableDelimiter,
    TableRow {
        is_header: bool,
        /// Index into [`ParsedDocument::table_rows`].
        row_index: u32,
    },
}

/// Shared metadata for one GFM table block in [`ParsedDocument::tables`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableMeta {
    /// Column alignments parsed from the table's delimiter row.
    pub alignments: Arc<[TableColumnAlign]>,
    /// Full table block byte range in the document.
    pub source: LineRange,
}

/// Compact metadata for one table row in [`TableRows`] (`16 B`, `Copy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableRowData {
    pub table_index: u32,
    range_start: u32,
    /// Columns of the table, which every row has.
    col_count: u32,
    /// Cells the row's line really has, at most `col_count`.
    stored: u32,
}

/// Flat contiguous storage for all parsed table row cell ranges in a document.
/// For each row, `ranges[range_start..range_start + stored]` stores editable `cells`
/// and `ranges[range_start + stored..range_start + 2 * stored]` stores `raw_cells`
/// (all relative to the row's `ParsedLine::source_start()`).
/// Cells a short row leaves out are not stored: a table of 2,000 columns and
/// 2,000 one-cell rows is 16 KB of text but would need 4 million cells.
/// [`TableRowRef`] fills them in.
/// Eliminates per-row heap allocations on large tables (e.g. 20k-row tables).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableRows {
    rows: Vec<TableRowData>,
    ranges: Vec<LineRange>,
}

/// Converts a row or range index to the `u32` stored in [`TableRowData`].
///
/// Indexes past `u32::MAX` would need tens of gigabytes of table cells, so
/// this only fires on a bug. Debug builds assert; release builds saturate
/// instead of silently wrapping to a small, wrong index.
#[inline]
fn table_index_u32(n: usize) -> u32 {
    let converted = u32::try_from(n);
    debug_assert!(converted.is_ok(), "table row index {n} does not fit in u32");
    converted.unwrap_or(u32::MAX)
}

/// Shifts a stored `u32` index by `delta`, with the same limits as
/// [`table_index_u32`]. A result below zero is also a bug.
#[inline]
fn shift_table_index(index: u32, delta: isize) -> u32 {
    let shifted = (index as isize).checked_add(delta).unwrap_or(isize::MAX);
    debug_assert!(
        shifted >= 0,
        "table row index {index} shifted below zero by {delta}"
    );
    table_index_u32(shifted.max(0) as usize)
}

impl TableRows {
    #[inline]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    #[allow(dead_code)]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        self.rows.clear();
        self.ranges.clear();
    }

    #[inline]
    pub(super) fn shrink_to_fit(&mut self) {
        self.rows.shrink_to_fit();
        self.ranges.shrink_to_fit();
    }

    #[inline]
    pub(super) fn get(
        &self,
        row_index: usize,
    ) -> Option<(TableRowData, &[LineRange], &[LineRange])> {
        let row = *self.rows.get(row_index)?;
        let start = row.range_start as usize;
        let mid = start + row.stored as usize;
        let end = mid + row.stored as usize;
        Some((row, &self.ranges[start..mid], &self.ranges[mid..end]))
    }

    /// The cells the row's line really has.
    #[inline]
    pub(super) fn cells_rel(&self, row_index: usize) -> &[LineRange] {
        let row = self.rows[row_index];
        let start = row.range_start as usize;
        &self.ranges[start..start + row.stored as usize]
    }

    #[inline]
    pub(super) fn reserve(&mut self, rows: usize, ranges: usize) {
        self.rows.reserve(rows);
        self.ranges.reserve(ranges);
    }

    /// Append a row of `cols` columns whose line has `stored` cells, returning
    /// the mutable slice `[cells.. | raw_cells..]` to populate directly.
    #[inline]
    pub(super) fn push_row(
        &mut self,
        table_index: u32,
        cols: usize,
        stored: usize,
    ) -> (u32, &mut [LineRange]) {
        let row_index = table_index_u32(self.rows.len());
        let range_start = self.ranges.len();
        self.ranges
            .resize(range_start + stored * 2, LineRange::default());
        self.rows.push(TableRowData {
            table_index,
            range_start: table_index_u32(range_start),
            col_count: table_index_u32(cols),
            stored: table_index_u32(stored),
        });
        (row_index, &mut self.ranges[range_start..])
    }

    pub(super) fn offset_table_indices(&mut self, base_t: u32) {
        for row in &mut self.rows {
            row.table_index += base_t;
        }
    }

    pub(super) fn splice_rows(
        &mut self,
        prefix_row_count: usize,
        old_row_end: usize,
        mut new_rows: TableRows,
        table_delta: isize,
    ) {
        let range_lo = self
            .rows
            .get(prefix_row_count)
            .map_or(self.ranges.len(), |r| r.range_start as usize);
        let range_hi = self
            .rows
            .get(old_row_end)
            .map_or(self.ranges.len(), |r| r.range_start as usize);
        let range_delta = new_rows.ranges.len() as isize - (range_hi - range_lo) as isize;
        if range_lo > 0 {
            for row in &mut new_rows.rows {
                row.range_start = table_index_u32(row.range_start as usize + range_lo);
            }
        }
        if table_delta != 0 || range_delta != 0 {
            for row in &mut self.rows[old_row_end..] {
                if table_delta != 0 {
                    row.table_index = shift_table_index(row.table_index, table_delta);
                }
                if range_delta != 0 {
                    row.range_start = shift_table_index(row.range_start, range_delta);
                }
            }
        }
        self.ranges.splice(range_lo..range_hi, new_rows.ranges);
        self.rows
            .splice(prefix_row_count..old_row_end, new_rows.rows);
    }

    pub(super) fn truncate_and_extend(&mut self, prefix_row_count: usize, mut new_rows: TableRows) {
        let range_lo = self
            .rows
            .get(prefix_row_count)
            .map_or(self.ranges.len(), |r| r.range_start as usize);
        self.ranges.truncate(range_lo);
        self.rows.truncate(prefix_row_count);
        if range_lo > 0 {
            for row in &mut new_rows.rows {
                row.range_start = table_index_u32(row.range_start as usize + range_lo);
            }
        }
        self.ranges.extend(new_rows.ranges);
        self.rows.extend(new_rows.rows);
    }
}

/// Zero-allocation view of a parsed table row's metadata and line-relative cells.
#[derive(Debug, Clone)]
pub struct TableRowRef<'a> {
    pub line_start: usize,
    /// Cells the line really has. Use [`Self::cell_rel`] and [`Self::cells`]
    /// to also see the ones it leaves out.
    stored_cells: &'a [LineRange],
    stored_raw_cells: &'a [LineRange],
    cols: usize,
    /// Range of a cell the line leaves out: empty, at the end of the line.
    missing: LineRange,
    pub alignments: &'a Arc<[TableColumnAlign]>,
    pub table_source: std::ops::Range<usize>,
}

impl<'a> TableRowRef<'a> {
    #[inline]
    pub fn col_count(&self) -> usize {
        self.cols
    }

    /// Line-relative range of cell `col`, or `None` outside the table.
    #[inline]
    pub fn cell_rel(&self, col: usize) -> Option<LineRange> {
        (col < self.cols).then(|| self.stored_cells.get(col).copied().unwrap_or(self.missing))
    }

    /// Like [`Self::cell_rel`], with the padding next to the pipes.
    #[inline]
    pub fn raw_cell_rel(&self, col: usize) -> Option<LineRange> {
        (col < self.cols).then(|| {
            self.stored_raw_cells
                .get(col)
                .copied()
                .unwrap_or(self.missing)
        })
    }

    #[inline]
    pub fn cell(&self, col: usize) -> std::ops::Range<usize> {
        self.cell_rel(col)
            .expect("column inside the table")
            .to_abs(self.line_start)
    }

    #[inline]
    pub fn cells(
        &self,
    ) -> impl ExactSizeIterator<Item = std::ops::Range<usize>> + DoubleEndedIterator + 'a {
        abs_cells(self.stored_cells, self.cols, self.missing, self.line_start)
    }

    #[inline]
    pub fn raw_cells(
        &self,
    ) -> impl ExactSizeIterator<Item = std::ops::Range<usize>> + DoubleEndedIterator + 'a {
        abs_cells(
            self.stored_raw_cells,
            self.cols,
            self.missing,
            self.line_start,
        )
    }
}

/// Absolute ranges of all `cols` cells, with `missing` for those not stored.
#[inline]
fn abs_cells(
    stored: &[LineRange],
    cols: usize,
    missing: LineRange,
    base: usize,
) -> impl ExactSizeIterator<Item = std::ops::Range<usize>> + DoubleEndedIterator + '_ {
    (0..cols).map(move |col| stored.get(col).copied().unwrap_or(missing).to_abs(base))
}

/// Line-relative byte range (`u32` offsets from `ParsedLine::source.start`).
/// Supports lines up to 4 GB without `u16` overflow, while keeping `ParsedLine`
/// compact and making `Shift::parsed_line` skip all per-line inline vectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LineRange {
    pub start: u32,
    pub end: u32,
}

impl LineRange {
    #[inline]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    #[inline]
    pub fn from_rel(range: std::ops::Range<usize>) -> Self {
        Self {
            start: u32::try_from(range.start).unwrap_or(u32::MAX),
            end: u32::try_from(range.end).unwrap_or(u32::MAX),
        }
    }

    #[inline]
    pub const fn to_abs(self, line_start: usize) -> std::ops::Range<usize> {
        (line_start + self.start as usize)..(line_start + self.end as usize)
    }
}

pub const STYLE_BOLD: u8 = 1 << 0;
pub const STYLE_ITALIC: u8 = 1 << 1;
pub const STYLE_UNDERLINE: u8 = 1 << 2;
pub const STYLE_STRIKE: u8 = 1 << 3;
pub const STYLE_CODE: u8 = 1 << 4;
pub const STYLE_LINK: u8 = 1 << 5;
pub const STYLE_HIGHLIGHT: u8 = 1 << 6;
/// A math formula (`$x$` or `$$x$$`): the segment covers the whole span,
/// dollar signs included, and its text stays visible as source.
pub const STYLE_MATH: u8 = 1 << 7;

/// Compact line-relative styled segment (`12 B`, `Copy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StyledSegment {
    pub range: LineRange,
    pub flags: u8,
    pub link_index: u16,
}

impl StyledSegment {
    #[inline]
    pub const fn source(&self, line_start: usize) -> std::ops::Range<usize> {
        self.range.to_abs(line_start)
    }

    #[inline]
    pub const fn bold(&self) -> bool {
        (self.flags & STYLE_BOLD) != 0
    }

    #[inline]
    pub const fn italic(&self) -> bool {
        (self.flags & STYLE_ITALIC) != 0
    }

    #[inline]
    pub const fn underline(&self) -> bool {
        (self.flags & STYLE_UNDERLINE) != 0
    }

    #[inline]
    pub const fn strike(&self) -> bool {
        (self.flags & STYLE_STRIKE) != 0
    }

    #[inline]
    pub const fn code(&self) -> bool {
        (self.flags & STYLE_CODE) != 0
    }

    #[inline]
    pub const fn math(&self) -> bool {
        (self.flags & STYLE_MATH) != 0
    }

    #[inline]
    pub const fn is_link(&self) -> bool {
        (self.flags & STYLE_LINK) != 0
    }

    #[inline]
    pub const fn highlight(&self) -> bool {
        (self.flags & STYLE_HIGHLIGHT) != 0
    }

    #[inline]
    pub const fn to_abs(self, line_start: usize) -> AbsStyledSegment {
        AbsStyledSegment {
            source: self.range.to_abs(line_start),
            bold: self.bold(),
            italic: self.italic(),
            underline: self.underline(),
            strike: self.strike(),
            highlight: self.highlight(),
            code: self.code(),
            is_link: self.is_link(),
        }
    }
}

/// Document-absolute view of a [`StyledSegment`] for multi-line editing helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbsStyledSegment {
    pub source: std::ops::Range<usize>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub highlight: bool,
    pub code: bool,
    pub is_link: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RawStyledSegment {
    pub(super) source: std::ops::Range<usize>,
    pub(super) bold: bool,
    pub(super) italic: bool,
    pub(super) underline: bool,
    pub(super) strike: bool,
    pub(super) highlight: bool,
    pub(super) code: bool,
    pub(super) math: bool,
    pub(super) link_url: Option<Arc<str>>,
}

impl RawStyledSegment {
    #[inline]
    pub(super) fn is_plain(&self) -> bool {
        !self.bold
            && !self.italic
            && !self.underline
            && !self.strike
            && !self.highlight
            && !self.code
            && !self.math
            && self.link_url.is_none()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum InlineTagKind {
    Bold,
    Italic,
    Underline,
    Strike,
    Highlight,
    Code,
    Link,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlinePair {
    pub kind: InlineTagKind,
    pub open_delim: std::ops::Range<usize>,
    pub inner: std::ops::Range<usize>,
    pub close_delim: std::ops::Range<usize>,
    /// Min `open_delim.start` among non-link pairs that share `inner`.
    pub group_open_start: usize,
    /// Max `close_delim.end` among non-link pairs that share `inner`.
    pub group_close_end: usize,
}

impl InlinePair {
    pub fn new(
        kind: InlineTagKind,
        open_delim: std::ops::Range<usize>,
        inner: std::ops::Range<usize>,
        close_delim: std::ops::Range<usize>,
    ) -> Self {
        let group_open_start = open_delim.start;
        let group_close_end = close_delim.end;
        Self {
            kind,
            open_delim,
            inner,
            close_delim,
            group_open_start,
            group_close_end,
        }
    }
}

/// Line-relative stored representation of [`InlinePair`] (`36 B`, `Copy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineInlinePair {
    pub kind: InlineTagKind,
    pub open_delim: LineRange,
    pub inner: LineRange,
    pub close_delim: LineRange,
    pub group_open_start: u32,
    pub group_close_end: u32,
}

impl LineInlinePair {
    #[inline]
    pub fn from_rel(pair: &InlinePair) -> Self {
        Self {
            kind: pair.kind,
            open_delim: LineRange::from_rel(pair.open_delim.clone()),
            inner: LineRange::from_rel(pair.inner.clone()),
            close_delim: LineRange::from_rel(pair.close_delim.clone()),
            group_open_start: u32::try_from(pair.group_open_start).unwrap_or(u32::MAX),
            group_close_end: u32::try_from(pair.group_close_end).unwrap_or(u32::MAX),
        }
    }

    #[inline]
    pub const fn to_abs(self, line_start: usize) -> InlinePair {
        InlinePair {
            kind: self.kind,
            open_delim: self.open_delim.to_abs(line_start),
            inner: self.inner.to_abs(line_start),
            close_delim: self.close_delim.to_abs(line_start),
            group_open_start: line_start + self.group_open_start as usize,
            group_close_end: line_start + self.group_close_end as usize,
        }
    }
}

/// An atomic display substitution on a line (e.g. HTML entity `&mdash;` -> `—`).
/// Raw source bytes (`range`) remain untouched in the buffer while WYSIWYG
/// renders `replacement` as one indivisible unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineSubstitution {
    pub range: LineRange,
    pub replacement: Box<str>,
}

/// One visible slice mapping `(display_range, source_range, atomic)`.
pub type RowSegment = (std::ops::Range<usize>, std::ops::Range<usize>, bool);

/// Inline single-segment storage for [`RowOffsetMap`], avoiding a `Vec` heap
/// allocation for the >95% of rows that map a single contiguous range.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RowSegments {
    One(RowSegment),
    Many(Vec<RowSegment>),
}

impl Default for RowSegments {
    fn default() -> Self {
        Self::Many(Vec::new())
    }
}

impl RowSegments {
    #[inline]
    fn from_vec(mut v: Vec<RowSegment>) -> Self {
        if v.len() == 1 {
            Self::One(v.pop().unwrap())
        } else {
            Self::Many(v)
        }
    }

    #[inline]
    fn as_slice(&self) -> &[RowSegment] {
        match self {
            Self::One(seg) => std::slice::from_ref(seg),
            Self::Many(v) => v.as_slice(),
        }
    }
}

/// Maps between a visible WYSIWYG display string and original source byte offsets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RowOffsetMap {
    /// Visible slices from the source buffer: `(display_range, source_range, atomic)`.
    /// An atomic slice (an HTML entity substitution or a tab shown as spaces)
    /// is one indivisible unit: offsets map only to its edges, never inside.
    /// It is an explicit flag because a substitution can have exactly as many
    /// bytes as its source (`&caps;` is 6 bytes, and so is its decoded text).
    segments: RowSegments,
    pub line_start: usize,
    pub line_end: usize,
    pub visible_start: usize,
}

impl RowOffsetMap {
    #[inline]
    pub fn segments(&self) -> &[RowSegment] {
        self.segments.as_slice()
    }

    pub fn identity(start: usize, end: usize) -> Self {
        let len = end.saturating_sub(start);
        Self {
            segments: RowSegments::One((0..len, start..end, false)),
            line_start: start,
            line_end: end,
            visible_start: start,
        }
    }

    /// The map `from_hidden` builds, without the display string: only the
    /// line's byte range and its hidden ranges are needed, so it can be
    /// rebuilt on demand instead of being kept for every line.
    #[cfg(test)]
    pub fn from_hidden_ranges(
        line_start: usize,
        line_end: usize,
        visible_start: usize,
        hidden_base: usize,
        hidden: &[LineRange],
    ) -> Self {
        Self::from_hidden_ranges_with_subs(
            line_start,
            line_end,
            visible_start,
            hidden_base,
            hidden,
            &[],
        )
    }

    pub fn from_hidden_ranges_with_subs(
        line_start: usize,
        line_end: usize,
        visible_start: usize,
        hidden_base: usize,
        hidden: &[LineRange],
        subs: &[LineSubstitution],
    ) -> Self {
        let clamped_vis = visible_start.clamp(line_start, line_end);
        // Zero-allocation fast paths for plain lines and prefix-only lines
        // (headings, list items, quotes without inline markup).
        if subs.is_empty() {
            if hidden.is_empty() {
                let len = line_end.saturating_sub(line_start);
                return Self {
                    segments: RowSegments::One((0..len, line_start..line_end, false)),
                    line_start,
                    line_end,
                    visible_start: clamped_vis,
                };
            }
            if hidden.len() == 1 {
                let abs = hidden[0].to_abs(hidden_base);
                let hs = abs.start.clamp(line_start, line_end);
                let he = abs.end.clamp(line_start, line_end);
                if hs == line_start {
                    let seg = if he < line_end {
                        (0..(line_end - he), he..line_end, false)
                    } else {
                        (0..0, clamped_vis..clamped_vis, false)
                    };
                    return Self {
                        segments: RowSegments::One(seg),
                        line_start,
                        line_end,
                        visible_start: clamped_vis,
                    };
                }
                if he == line_end {
                    let seg = if hs > line_start {
                        (0..(hs - line_start), line_start..hs, false)
                    } else {
                        (0..0, clamped_vis..clamped_vis, false)
                    };
                    return Self {
                        segments: RowSegments::One(seg),
                        line_start,
                        line_end,
                        visible_start: clamped_vis,
                    };
                }
            }
        }
        let mut segments = Vec::with_capacity(hidden.len() + subs.len() * 2 + 1);
        let mut disp = 0usize;
        let mut push = |src: std::ops::Range<usize>, disp_len: usize, atomic: bool| {
            let start = disp;
            disp += disp_len;
            segments.push((start..disp, src, atomic));
        };
        let mut cursor = line_start;
        let mut hi = 0usize;
        let mut si = 0usize;
        while hi < hidden.len() || si < subs.len() {
            let next_h = hidden.get(hi).map(|h| {
                let abs = h.to_abs(hidden_base);
                (
                    abs.start.clamp(line_start, line_end),
                    abs.end.clamp(line_start, line_end),
                )
            });
            let next_s = subs.get(si).map(|s| {
                let abs = s.range.to_abs(hidden_base);
                (abs.start, abs.end, s.replacement.len())
            });
            let take_sub = match (next_h, next_s) {
                (Some((hs, _)), Some((ss, _, _))) => ss < hs,
                (None, Some(_)) => true,
                _ => false,
            };
            if take_sub {
                let (ss, se, rlen) = next_s.unwrap();
                si += 1;
                if se <= cursor || ss < line_start || se > line_end {
                    continue;
                }
                if ss > cursor {
                    push(cursor..ss, ss - cursor, false);
                }
                push(ss..se, rlen, true);
                cursor = cursor.max(se);
            } else {
                let (hs, he) = next_h.unwrap();
                hi += 1;
                if he <= cursor {
                    continue;
                }
                if hs > cursor {
                    push(cursor..hs, hs - cursor, false);
                }
                cursor = cursor.max(he);
            }
        }
        if cursor < line_end {
            push(cursor..line_end, line_end - cursor, false);
        }
        let segments = if segments.is_empty() {
            RowSegments::One((0..0, clamped_vis..clamped_vis, false))
        } else {
            RowSegments::from_vec(segments)
        };
        Self {
            segments,
            line_start,
            line_end,
            visible_start: clamped_vis,
        }
    }

    #[cfg(test)]
    pub fn from_hidden(
        line_text: &str,
        line_start: usize,
        visible_start: usize,
        hidden_base: usize,
        hidden: &[LineRange],
    ) -> (String, Self) {
        Self::from_hidden_with_subs(
            line_text,
            line_start,
            visible_start,
            hidden_base,
            hidden,
            &[],
        )
    }

    pub fn from_hidden_with_subs(
        line_text: &str,
        line_start: usize,
        visible_start: usize,
        hidden_base: usize,
        hidden: &[LineRange],
        subs: &[LineSubstitution],
    ) -> (String, Self) {
        let line_end = line_start + line_text.len();
        let clamped_vis = visible_start.clamp(line_start, line_end);
        if subs.is_empty() {
            // Fast path: no substitutions — walk visible gaps twice to size exactly.
            let for_each_visible = |f: &mut dyn FnMut(std::ops::Range<usize>)| {
                let mut cursor = line_start;
                for &h in hidden {
                    let abs = h.to_abs(hidden_base);
                    let h_start = abs.start.clamp(line_start, line_end);
                    let h_end = abs.end.clamp(line_start, line_end);
                    if h_start > cursor {
                        f(cursor..h_start);
                    }
                    cursor = cursor.max(h_end);
                }
                if cursor < line_end {
                    f(cursor..line_end);
                }
            };

            let mut visible_bytes = 0usize;
            let mut visible_count = 0usize;
            for_each_visible(&mut |r| {
                visible_bytes += r.len();
                visible_count += 1;
            });

            let mut display = String::with_capacity(visible_bytes);
            if visible_count == 0 {
                return (
                    display,
                    Self {
                        segments: RowSegments::One((0..0, clamped_vis..clamped_vis, false)),
                        line_start,
                        line_end,
                        visible_start: clamped_vis,
                    },
                );
            }
            if visible_count == 1 {
                let mut only: Option<RowSegment> = None;
                for_each_visible(&mut |src| {
                    let slice = &line_text[(src.start - line_start)..(src.end - line_start)];
                    display.push_str(slice);
                    only = Some((0..display.len(), src, false));
                });
                return (
                    display,
                    Self {
                        segments: RowSegments::One(only.unwrap()),
                        line_start,
                        line_end,
                        visible_start: clamped_vis,
                    },
                );
            }
            let mut segments = Vec::with_capacity(visible_count);
            for_each_visible(&mut |src| {
                let slice = &line_text[(src.start - line_start)..(src.end - line_start)];
                let disp_start = display.len();
                display.push_str(slice);
                segments.push((disp_start..display.len(), src, false));
            });

            return (
                display,
                Self {
                    segments: RowSegments::Many(segments),
                    line_start,
                    line_end,
                    visible_start: clamped_vis,
                },
            );
        }

        let mut display = String::with_capacity(line_text.len());
        let mut segments = Vec::with_capacity(hidden.len() + subs.len() * 2 + 1);
        let mut cursor = line_start;
        let mut hi = 0usize;
        let mut si = 0usize;
        while hi < hidden.len() || si < subs.len() {
            let next_h = hidden.get(hi).map(|h| {
                let abs = h.to_abs(hidden_base);
                (
                    abs.start.clamp(line_start, line_end),
                    abs.end.clamp(line_start, line_end),
                )
            });
            let next_s = subs.get(si).map(|s| {
                let abs = s.range.to_abs(hidden_base);
                (abs.start, abs.end, s.replacement.as_ref())
            });
            let take_sub = match (next_h, next_s) {
                (Some((hs, _)), Some((ss, _, _))) => ss < hs,
                (None, Some(_)) => true,
                _ => false,
            };
            if take_sub {
                let (ss, se, repl) = next_s.unwrap();
                si += 1;
                if se <= cursor || ss < line_start || se > line_end {
                    continue;
                }
                if ss > cursor {
                    let slice = &line_text[(cursor - line_start)..(ss - line_start)];
                    let disp_start = display.len();
                    display.push_str(slice);
                    segments.push((disp_start..display.len(), cursor..ss, false));
                }
                let disp_start = display.len();
                display.push_str(repl);
                segments.push((disp_start..display.len(), ss..se, true));
                cursor = cursor.max(se);
            } else {
                let (hs, he) = next_h.unwrap();
                hi += 1;
                if he <= cursor {
                    continue;
                }
                if hs > cursor {
                    let slice = &line_text[(cursor - line_start)..(hs - line_start)];
                    let disp_start = display.len();
                    display.push_str(slice);
                    segments.push((disp_start..display.len(), cursor..hs, false));
                }
                cursor = cursor.max(he);
            }
        }
        if cursor < line_end {
            let slice = &line_text[(cursor - line_start)..(line_end - line_start)];
            let disp_start = display.len();
            display.push_str(slice);
            segments.push((disp_start..display.len(), cursor..line_end, false));
        }
        let segments = if segments.is_empty() {
            RowSegments::One((0..0, clamped_vis..clamped_vis, false))
        } else {
            RowSegments::from_vec(segments)
        };
        (
            display,
            Self {
                segments,
                line_start,
                line_end,
                visible_start: clamped_vis,
            },
        )
    }

    /// Show each `\t` of a raw row as spaces up to the next `tab_width` column
    /// (counted from the row start). Returns `None` when the row has no tab.
    /// The text keeps its real tabs; only the shaped string and this map change.
    pub fn expand_tabs(text: &str, row_start: usize, tab_width: usize) -> Option<(String, Self)> {
        if tab_width == 0 || memchr::memchr(b'\t', text.as_bytes()).is_none() {
            return None;
        }
        let mut display = String::with_capacity(text.len() + 3 * tab_width);
        let mut segments = Vec::new();
        let mut col = 0usize;
        let mut run_src = 0usize;
        let mut run_disp = 0usize;
        for (i, ch) in text.char_indices() {
            if ch != '\t' {
                display.push(ch);
                col += 1;
                continue;
            }
            if i > run_src {
                segments.push((
                    run_disp..display.len(),
                    row_start + run_src..row_start + i,
                    false,
                ));
            }
            let width = tab_width - col % tab_width;
            let disp_start = display.len();
            display.extend(std::iter::repeat_n(' ', width));
            segments.push((
                disp_start..display.len(),
                row_start + i..row_start + i + 1,
                true,
            ));
            col += width;
            run_src = i + 1;
            run_disp = display.len();
        }
        if text.len() > run_src {
            segments.push((
                run_disp..display.len(),
                row_start + run_src..row_start + text.len(),
                false,
            ));
        }
        let end = row_start + text.len();
        Some((
            display,
            Self {
                segments: RowSegments::from_vec(segments),
                line_start: row_start,
                line_end: end,
                visible_start: row_start,
            },
        ))
    }

    /// Map a byte offset in the source Markdown to the byte offset in `ShapedLine`.
    pub fn source_to_display(&self, src: usize) -> usize {
        let segs = self.segments.as_slice();
        if segs.is_empty() {
            return 0;
        }
        for (disp, s, atomic) in segs {
            if src < s.start {
                return disp.start;
            }
            if src >= s.start && src <= s.end {
                if *atomic {
                    // An expanded span (a tab shown as spaces): the caret sits at
                    // one edge of it, never inside.
                    return if src == s.end { disp.end } else { disp.start };
                }
                return disp.start + (src - s.start).min(disp.len());
            }
        }
        segs.last().map(|(d, _, _)| d.end).unwrap_or(0)
    }

    /// Map a byte offset in `ShapedLine` back to source Markdown.
    pub fn display_to_source(&self, disp: usize) -> usize {
        let segs = self.segments.as_slice();
        if segs.is_empty() {
            return self.visible_start;
        }
        for (d, s, atomic) in segs {
            if disp < d.end {
                if *atomic {
                    // Inside an expanded span, snap to the nearer edge.
                    let into = disp.saturating_sub(d.start);
                    return if into * 2 >= d.len() { s.end } else { s.start };
                }
                let offset_in_seg = disp.saturating_sub(d.start).min(s.len());
                return s.start + offset_in_seg;
            }
        }
        segs.last().map(|(_, s, _)| s.end).unwrap_or(self.line_end)
    }

    fn slice_source(
        pos: usize,
        d: &std::ops::Range<usize>,
        s: &std::ops::Range<usize>,
        atomic: bool,
    ) -> usize {
        if atomic {
            if pos <= d.start {
                s.start
            } else if pos >= d.end || (pos - d.start) * 2 >= d.len() {
                s.end
            } else {
                s.start
            }
        } else {
            s.start + (pos - d.start)
        }
    }

    /// Slice a sub-map for a wrapped visual row covering `disp_range` in `display_text`.
    /// `(line_start, line_end)` of `slice_display(disp_range)`, without
    /// building the sliced map.
    #[cfg(test)]
    pub fn slice_bounds(&self, disp_range: std::ops::Range<usize>) -> (usize, usize) {
        let mut first = None;
        let mut last = None;
        for (d, s, atomic) in self.segments.as_slice() {
            if d.end <= disp_range.start || d.start >= disp_range.end {
                continue;
            }
            let overlap_start = d.start.max(disp_range.start);
            let overlap_end = d.end.min(disp_range.end);
            if overlap_end > overlap_start
                || (d.start == d.end && d.start >= disp_range.start && d.start <= disp_range.end)
            {
                first.get_or_insert_with(|| Self::slice_source(overlap_start, d, s, *atomic));
                last = Some(Self::slice_source(overlap_end, d, s, *atomic));
            }
        }
        (
            first.unwrap_or_else(|| self.display_to_source(disp_range.start)),
            last.unwrap_or_else(|| self.display_to_source(disp_range.end)),
        )
    }

    pub fn slice_display(&self, disp_range: std::ops::Range<usize>) -> Self {
        if let RowSegments::One((d, s, atomic)) = &self.segments {
            if d.end > disp_range.start && d.start < disp_range.end {
                let overlap_start = d.start.max(disp_range.start);
                let overlap_end = d.end.min(disp_range.end);
                if overlap_end > overlap_start
                    || (d.start == d.end
                        && d.start >= disp_range.start
                        && d.start <= disp_range.end)
                {
                    let src_start = Self::slice_source(overlap_start, d, s, *atomic);
                    let src_end = Self::slice_source(overlap_end, d, s, *atomic);
                    let new_d_start = overlap_start - disp_range.start;
                    let new_d_end = overlap_end - disp_range.start;
                    return Self {
                        segments: RowSegments::One((
                            new_d_start..new_d_end,
                            src_start..src_end,
                            *atomic,
                        )),
                        line_start: src_start,
                        line_end: src_end,
                        visible_start: src_start,
                    };
                }
            }
            let line_start = self.display_to_source(disp_range.start);
            let line_end = self.display_to_source(disp_range.end);
            return Self {
                segments: RowSegments::One((0..0, line_start..line_start, false)),
                line_start,
                line_end,
                visible_start: line_start,
            };
        }
        let mut sub_segments = Vec::new();
        for (d, s, atomic) in self.segments.as_slice() {
            if d.end <= disp_range.start || d.start >= disp_range.end {
                continue;
            }
            let overlap_start = d.start.max(disp_range.start);
            let overlap_end = d.end.min(disp_range.end);
            if overlap_end > overlap_start
                || (d.start == d.end && d.start >= disp_range.start && d.start <= disp_range.end)
            {
                let src_start = Self::slice_source(overlap_start, d, s, *atomic);
                let src_end = Self::slice_source(overlap_end, d, s, *atomic);
                let new_d_start = overlap_start - disp_range.start;
                let new_d_end = overlap_end - disp_range.start;
                sub_segments.push((new_d_start..new_d_end, src_start..src_end, *atomic));
            }
        }
        let line_start = sub_segments
            .first()
            .map(|(_, s, _)| s.start)
            .unwrap_or_else(|| self.display_to_source(disp_range.start));
        let line_end = sub_segments
            .last()
            .map(|(_, s, _)| s.end)
            .unwrap_or_else(|| self.display_to_source(disp_range.end));
        let segments = if sub_segments.is_empty() {
            RowSegments::One((0..0, line_start..line_start, false))
        } else {
            RowSegments::from_vec(sub_segments)
        };
        Self {
            segments,
            line_start,
            line_end,
            visible_start: line_start,
        }
    }
}

const KIND_EMPTY: u8 = 0;
const KIND_PARAGRAPH: u8 = 1;
const KIND_HEADING: u8 = 2;
const KIND_BLOCKQUOTE: u8 = 3;
const KIND_LIST_ITEM: u8 = 4;
const KIND_CODE_FENCE: u8 = 5;
const KIND_CODE_LINE: u8 = 6;
const KIND_HORIZONTAL_RULE: u8 = 7;
const KIND_FRONTMATTER: u8 = 8;
const KIND_TABLE_DELIMITER: u8 = 9;
const KIND_TABLE_ROW: u8 = 10;
const KIND_SETEXT_UNDERLINE: u8 = 11;

const FLAG_PREFIX_HIDDEN: u8 = 1 << 0;
const FLAG_HAS_INLINE_TRIGGERS: u8 = 1 << 1;
/// Variant-specific boolean: `opening` (CodeFence), `is_header` (TableRow),
/// `delimiter` (Frontmatter), `ordered` (ListItem).
const FLAG_KIND_B0: u8 = 1 << 2;
/// 2-bit task state for `ListItem`: `00` = None, `01` = Some(false), `10` = Some(true).
const FLAG_TASK_SHIFT: u8 = 3;
const FLAG_TASK_MASK: u8 = 0b11 << FLAG_TASK_SHIFT;

/// Compact 24-byte `Copy` block-level line representation. Inline markup is
/// resolved lazily on demand via [`ParsedDocument::resolve_line`] and cached
/// in a bounded per-document cache, so large files cost only 24 B/line with
/// zero per-line heap allocations.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ParsedLine {
    /// Start byte offset of the line in the document (excluding `\n`).
    pub source_start: u32,
    /// End byte offset of the line in the document (excluding `\n`).
    pub source_end: u32,
    /// Byte length of block prefix hidden in WYSIWYG (e.g. `# `, `- [ ] `, `> `).
    pub prefix_len: u32,
    kind_tag: u8,
    /// Blockquote nesting depth (`0` = not inside a blockquote, `1` = `> `,
    /// `2` = `> > `, etc.).
    pub quote_depth: u8,
    /// Number of those quote markers that follow a list marker, as in `- > text`.
    pub(crate) inner_quote_depth: u8,
    flags: u8,
    /// Variant-specific payload:
    /// - `Heading`: `[level as u32, heading_content_end]`
    /// - `ListItem`: `[number, (indent_cols as u32) | ((checkbox_offset as u32) << 16)]`
    /// - `CodeFence`: `[lang.start, lang.end]`
    /// - `TableRow`: `[row_index, 0]`
    /// - all others: `[0, 0]`
    kind_data: [u32; 2],
}

const _: () = assert!(std::mem::size_of::<ParsedLine>() == 24);

impl std::fmt::Debug for ParsedLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParsedLine")
            .field("source", &self.source())
            .field("prefix_len", &self.prefix_len)
            .field("quote_depth", &self.quote_depth)
            .field("inner_quote_depth", &self.inner_quote_depth)
            .field("prefix_hidden", &self.prefix_hidden())
            .field("has_inline_triggers", &self.has_inline_triggers())
            .field("kind", &self.kind())
            .field("heading_content_end", &self.heading_content_end())
            .finish()
    }
}

impl ParsedLine {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        source: std::ops::Range<usize>,
        prefix_len: u32,
        quote_depth: u8,
        inner_quote_depth: u8,
        prefix_hidden: bool,
        has_inline_triggers: bool,
        kind: LineKind,
        heading_content_end: u32,
    ) -> Self {
        let mut flags = 0u8;
        if prefix_hidden {
            flags |= FLAG_PREFIX_HIDDEN;
        }
        if has_inline_triggers {
            flags |= FLAG_HAS_INLINE_TRIGGERS;
        }
        let (kind_tag, kind_data) = match kind {
            LineKind::Empty => (KIND_EMPTY, [0, 0]),
            LineKind::Paragraph => (KIND_PARAGRAPH, [0, 0]),
            LineKind::Heading { level } => (KIND_HEADING, [level as u32, heading_content_end]),
            LineKind::SetextUnderline => (KIND_SETEXT_UNDERLINE, [0, 0]),
            LineKind::Blockquote => (KIND_BLOCKQUOTE, [0, 0]),
            LineKind::ListItem {
                ordered,
                number,
                task,
                indent_cols,
                checkbox_offset,
            } => {
                if ordered {
                    flags |= FLAG_KIND_B0;
                }
                let task_bits: u8 = match task {
                    None => 0,
                    Some(false) => 1,
                    Some(true) => 2,
                };
                flags |= task_bits << FLAG_TASK_SHIFT;
                let packed = (indent_cols as u32) | ((checkbox_offset as u32) << 16);
                (KIND_LIST_ITEM, [number, packed])
            }
            LineKind::CodeFence { lang, opening } => {
                if opening {
                    flags |= FLAG_KIND_B0;
                }
                (KIND_CODE_FENCE, [lang.start, lang.end])
            }
            LineKind::CodeLine => (KIND_CODE_LINE, [0, 0]),
            LineKind::HorizontalRule => (KIND_HORIZONTAL_RULE, [0, 0]),
            LineKind::Frontmatter { delimiter } => {
                if delimiter {
                    flags |= FLAG_KIND_B0;
                }
                (KIND_FRONTMATTER, [0, 0])
            }
            LineKind::TableDelimiter => (KIND_TABLE_DELIMITER, [0, 0]),
            LineKind::TableRow {
                is_header,
                row_index,
            } => {
                if is_header {
                    flags |= FLAG_KIND_B0;
                }
                (KIND_TABLE_ROW, [row_index, 0])
            }
        };
        Self {
            source_start: u32::try_from(source.start).unwrap_or(u32::MAX),
            source_end: u32::try_from(source.end).unwrap_or(u32::MAX),
            prefix_len,
            kind_tag,
            quote_depth,
            inner_quote_depth,
            flags,
            kind_data,
        }
    }

    #[inline]
    pub const fn source_start(&self) -> usize {
        self.source_start as usize
    }

    #[inline]
    pub const fn source_end(&self) -> usize {
        self.source_end as usize
    }

    #[inline]
    pub const fn source(&self) -> std::ops::Range<usize> {
        (self.source_start as usize)..(self.source_end as usize)
    }

    #[inline]
    pub const fn source_len(&self) -> u32 {
        self.source_end.saturating_sub(self.source_start)
    }

    /// Byte offset where the hidden block prefix ends.
    #[inline]
    pub const fn prefix_end(&self) -> usize {
        self.source_start as usize + self.prefix_len as usize
    }

    #[inline]
    pub const fn prefix_hidden(&self) -> bool {
        (self.flags & FLAG_PREFIX_HIDDEN) != 0
    }

    #[inline]
    pub const fn has_inline_triggers(&self) -> bool {
        (self.flags & FLAG_HAS_INLINE_TRIGGERS) != 0
    }

    #[inline]
    pub const fn kind(&self) -> LineKind {
        match self.kind_tag {
            KIND_EMPTY => LineKind::Empty,
            KIND_PARAGRAPH => LineKind::Paragraph,
            KIND_HEADING => LineKind::Heading {
                level: self.kind_data[0] as u8,
            },
            KIND_SETEXT_UNDERLINE => LineKind::SetextUnderline,
            KIND_BLOCKQUOTE => LineKind::Blockquote,
            KIND_LIST_ITEM => {
                let ordered = (self.flags & FLAG_KIND_B0) != 0;
                let task = match (self.flags & FLAG_TASK_MASK) >> FLAG_TASK_SHIFT {
                    1 => Some(false),
                    2 => Some(true),
                    _ => None,
                };
                let number = self.kind_data[0];
                let indent_cols = (self.kind_data[1] & 0xFFFF) as u16;
                let checkbox_offset = (self.kind_data[1] >> 16) as u16;
                LineKind::ListItem {
                    ordered,
                    number,
                    task,
                    indent_cols,
                    checkbox_offset,
                }
            }
            KIND_CODE_FENCE => LineKind::CodeFence {
                lang: LineRange::new(self.kind_data[0], self.kind_data[1]),
                opening: (self.flags & FLAG_KIND_B0) != 0,
            },
            KIND_CODE_LINE => LineKind::CodeLine,
            KIND_HORIZONTAL_RULE => LineKind::HorizontalRule,
            KIND_FRONTMATTER => LineKind::Frontmatter {
                delimiter: (self.flags & FLAG_KIND_B0) != 0,
            },
            KIND_TABLE_DELIMITER => LineKind::TableDelimiter,
            KIND_TABLE_ROW => LineKind::TableRow {
                is_header: (self.flags & FLAG_KIND_B0) != 0,
                row_index: self.kind_data[0],
            },
            _ => LineKind::Empty,
        }
    }

    /// Heading content end relative to `source_start` (before any closing `#`
    /// hash run); equals `source_len()` for non-heading lines.
    #[inline]
    pub const fn heading_content_end(&self) -> u32 {
        if self.kind_tag == KIND_HEADING {
            self.kind_data[1]
        } else {
            self.source_len()
        }
    }

    /// Trimmed language info string on an opening code fence, borrowed zero-copy
    /// from `content`.
    #[inline]
    pub fn fence_language<'a>(&self, content: &'a str) -> Option<&'a str> {
        if self.kind_tag == KIND_CODE_FENCE {
            let start = self.kind_data[0];
            let end = self.kind_data[1];
            if end > start {
                let base = self.source_start as usize;
                return content.get(base + start as usize..base + end as usize);
            }
        }
        None
    }

    /// Number of blockquotes that contain the line's list marker or content.
    #[inline]
    pub(crate) const fn outer_quote_depth(&self) -> u8 {
        self.quote_depth - self.inner_quote_depth
    }

    /// Byte range of `"[ ]"` or `"[x]"` on a task-list item, if present.
    #[inline]
    pub const fn checkbox_source(&self) -> Option<std::ops::Range<usize>> {
        match self.kind() {
            LineKind::ListItem {
                checkbox_offset, ..
            } if checkbox_offset != u16::MAX => {
                let start = self.source_start as usize + checkbox_offset as usize;
                Some(start..start + 3)
            }
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn set_table_row_index(&mut self, row_index: u32) {
        debug_assert_eq!(self.kind_tag, KIND_TABLE_ROW);
        self.kind_data[0] = row_index;
    }

    /// True when this line might produce inline data on its own (outside of any
    /// multi-line soft-break span).
    #[inline]
    pub(crate) const fn needs_inline_resolve_standalone(&self) -> bool {
        match self.kind_tag {
            KIND_PARAGRAPH | KIND_BLOCKQUOTE | KIND_LIST_ITEM | KIND_TABLE_ROW => {
                self.has_inline_triggers()
            }
            KIND_HEADING => {
                self.has_inline_triggers() || self.heading_content_end() < self.source_len()
            }
            _ => false,
        }
    }
}

pub type LineLinkHits = Arc<[(LineRange, Arc<str>)]>;

/// Lazily resolved inline markup for a single line, cached inside
/// `ParseMeta::inline_cache` on demand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedInline {
    /// Content end relative to `line.source_start()` (before closing `#` hashes
    /// on headings or a trailing hard-break `\` on paragraphs/lists/quotes).
    pub content_end: u32,
    /// True when `hidden_ranges` would hold only `[0..line.prefix_len]`.
    pub prefix_hidden: bool,
    /// All byte ranges hidden in WYSIWYG on this line, relative to
    /// `source_start` (sorted, non-overlapping). Empty when `prefix_hidden` is true.
    pub hidden_ranges: Box<[LineRange]>,
    /// Paired inline delimiter ranges (line-relative) for atomic backspace & smart toggle-off.
    pub inline_pairs: Box<[LineInlinePair]>,
    /// Visible text in WYSIWYG mode when it differs from `&content[prefix_end()..source_end()]`
    /// (e.g. inline hidden markup or HTML entity substitutions). `None` borrows zero-copy.
    pub(crate) display_text_owned: Option<Box<str>>,
    pub styled_segments: Box<[StyledSegment]>,
    /// Line-relative link spans `(range, url)`, filled once when sealed so
    /// painting can share them instead of rebuilding them every frame.
    pub link_hits: Option<LineLinkHits>,
    /// Atomic display substitutions on this line (e.g. `&mdash;` -> `—`), sorted by start.
    pub substitutions: Box<[LineSubstitution]>,
}

impl ResolvedInline {
    /// Seal line-relative inline data into an `Arc<ResolvedInline>`, or `None`
    /// when the line has no inline markup beyond its block prefix.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn build(
        content_end: u32,
        prefix_len: u32,
        line_len: u32,
        merged_hidden: &[LineRange],
        inline_pairs: &[InlinePair],
        raw_segments: &mut Vec<RawStyledSegment>,
        display_text_owned: Option<Box<str>>,
        substitutions: &mut Vec<LineSubstitution>,
    ) -> Option<Arc<Self>> {
        let (prefix_hidden, hidden_ranges) = pack_hidden_ranges(prefix_len, merged_hidden);
        if content_end == line_len
            && prefix_hidden == (prefix_len > 0)
            && hidden_ranges.is_empty()
            && inline_pairs.is_empty()
            && raw_segments.is_empty()
            && display_text_owned.is_none()
            && substitutions.is_empty()
        {
            return None;
        }
        let inline_pairs: Box<[LineInlinePair]> =
            inline_pairs.iter().map(LineInlinePair::from_rel).collect();
        let mut links: Vec<(LineRange, Arc<str>)> = Vec::new();
        let mut styled_segments: Vec<StyledSegment> = Vec::with_capacity(raw_segments.len());
        for seg in raw_segments.drain(..) {
            let range = LineRange::from_rel(seg.source.clone());
            let mut flags = 0u8;
            if seg.bold {
                flags |= STYLE_BOLD;
            }
            if seg.italic {
                flags |= STYLE_ITALIC;
            }
            if seg.underline {
                flags |= STYLE_UNDERLINE;
            }
            if seg.strike {
                flags |= STYLE_STRIKE;
            }
            if seg.highlight {
                flags |= STYLE_HIGHLIGHT;
            }
            if seg.code {
                flags |= STYLE_CODE;
            }
            if seg.math {
                flags |= STYLE_MATH;
            }
            let link_index = if let Some(url) = seg.link_url {
                flags |= STYLE_LINK;
                if seg.source.end > seg.source.start {
                    let idx = links.len();
                    links.push((range, url));
                    u16::try_from(idx).unwrap_or(u16::MAX)
                } else {
                    u16::MAX
                }
            } else {
                u16::MAX
            };
            styled_segments.push(StyledSegment {
                range,
                flags,
                link_index,
            });
        }
        let link_hits = if links.is_empty() {
            None
        } else {
            Some(Arc::from(links))
        };
        let substitutions: Box<[LineSubstitution]> = if substitutions.is_empty() {
            Box::default()
        } else {
            substitutions.sort_by_key(|s| s.range.start);
            std::mem::take(substitutions).into_boxed_slice()
        };
        Some(Arc::new(Self {
            content_end,
            prefix_hidden,
            hidden_ranges,
            inline_pairs,
            display_text_owned,
            styled_segments: styled_segments.into(),
            link_hits,
            substitutions,
        }))
    }
}

/// A [`ParsedLine`] paired with its lazily resolved inline markup (if any).
/// Implements `Deref<Target = ParsedLine>` so block-level fields and helpers
/// remain directly accessible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLine {
    pub line: ParsedLine,
    pub inline: Option<Arc<ResolvedInline>>,
}

impl std::ops::Deref for ResolvedLine {
    type Target = ParsedLine;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.line
    }
}

impl ResolvedLine {
    #[inline]
    pub fn content_end(&self) -> u32 {
        match &self.inline {
            Some(inl) => inl.content_end,
            None => self.line.heading_content_end(),
        }
    }

    #[inline]
    pub fn prefix_hidden(&self) -> bool {
        match &self.inline {
            Some(inl) => inl.prefix_hidden,
            None => self.line.prefix_hidden(),
        }
    }

    /// Line-relative hidden ranges for this line, using `scratch` when `prefix_hidden` is set.
    #[inline]
    pub(crate) fn hidden_ranges_slice<'a>(
        &'a self,
        scratch: &'a mut [LineRange; 1],
    ) -> &'a [LineRange] {
        match &self.inline {
            Some(inl) => {
                if inl.prefix_hidden {
                    scratch[0] = LineRange::new(0, self.line.prefix_len);
                    scratch
                } else {
                    &inl.hidden_ranges
                }
            }
            None => {
                if self.line.prefix_hidden() {
                    scratch[0] = LineRange::new(0, self.line.prefix_len);
                    scratch
                } else {
                    &[]
                }
            }
        }
    }

    /// Document-absolute hidden ranges for this line.
    #[inline]
    pub fn hidden_ranges_abs(
        &self,
    ) -> impl ExactSizeIterator<Item = std::ops::Range<usize>> + DoubleEndedIterator + '_ {
        let base = self.line.source_start();
        let prefix_hidden = self.prefix_hidden();
        let slice: &[LineRange] = self.inline.as_deref().map_or(&[], |i| &i.hidden_ranges);
        let len = if prefix_hidden { 1 } else { slice.len() };
        (0..len).map(move |i| {
            if prefix_hidden {
                LineRange::new(0, self.line.prefix_len)
            } else {
                slice[i]
            }
            .to_abs(base)
        })
    }

    /// Line-relative paired inline delimiter ranges.
    #[inline]
    pub fn line_inline_pairs(&self) -> &[LineInlinePair] {
        self.inline.as_deref().map_or(&[], |i| &i.inline_pairs)
    }

    /// Paired inline delimiter ranges (converted to document-absolute offsets).
    #[inline]
    pub fn inline_pairs(
        &self,
    ) -> impl ExactSizeIterator<Item = InlinePair> + DoubleEndedIterator + '_ {
        let base = self.line.source_start();
        self.line_inline_pairs().iter().map(move |p| p.to_abs(base))
    }

    #[inline]
    pub fn styled_segments(&self) -> &[StyledSegment] {
        self.inline.as_deref().map_or(&[], |i| &i.styled_segments)
    }

    /// Styled segments converted to document-absolute [`AbsStyledSegment`]s.
    #[inline]
    pub fn abs_styled_segments(
        &self,
    ) -> impl ExactSizeIterator<Item = AbsStyledSegment> + DoubleEndedIterator + '_ {
        let base = self.line.source_start();
        self.styled_segments().iter().map(move |s| s.to_abs(base))
    }

    /// Line-relative link spans `(range, url)`.
    #[cfg(test)]
    #[inline]
    pub fn link_hits(&self) -> &[(LineRange, Arc<str>)] {
        self.inline
            .as_deref()
            .and_then(|i| i.link_hits.as_deref())
            .unwrap_or(&[])
    }

    /// Shared `Arc` of line-relative link spans, if this line has any links.
    #[inline]
    pub fn link_hits_arc(&self) -> Option<&LineLinkHits> {
        self.inline.as_deref()?.link_hits.as_ref()
    }

    /// Resolve the link URL for a [`StyledSegment`] on this line.
    #[cfg(test)]
    #[inline]
    pub fn segment_link_url(&self, seg: &StyledSegment) -> Option<&str> {
        if !seg.is_link() {
            return None;
        }
        let hits = self.link_hits();
        if seg.link_index != u16::MAX {
            if let Some((_, url)) = hits.get(seg.link_index as usize) {
                return Some(url.as_ref());
            }
        }
        hits.iter()
            .find(|(r, _)| *r == seg.range)
            .map(|(_, url)| url.as_ref())
    }

    /// Atomic display substitutions on this line (e.g. HTML entities `&mdash;` -> `—`).
    #[inline]
    pub fn substitutions(&self) -> &[LineSubstitution] {
        self.inline.as_deref().map_or(&[], |i| &i.substitutions)
    }

    /// Document-absolute source ranges of the formulas on this line
    /// (`$x$` or `$$x$$`, dollar signs included), in order.
    pub fn math_spans(&self) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
        let base = self.line.source_start();
        self.styled_segments()
            .iter()
            .filter(|s| s.math())
            .map(move |s| s.source(base))
    }

    /// This line with each `(source range, replacement)` shown as one atomic
    /// unit, the way an HTML entity is: the editor puts a gap there and draws
    /// a rendered formula in it. Ranges that overlap hidden markup or another
    /// substitution are left as they are.
    pub fn with_display_gaps(
        &self,
        content: &str,
        gaps: &[(std::ops::Range<usize>, Box<str>)],
    ) -> ResolvedLine {
        let base = self.line.source_start();
        let Some(raw_line) = content.get(self.line.source()) else {
            return self.clone();
        };
        let mut scratch = [LineRange::new(0, 0); 1];
        let hidden: Vec<LineRange> = self.hidden_ranges_slice(&mut scratch).to_vec();
        let mut subs: Vec<LineSubstitution> = self.substitutions().to_vec();
        let mut added = false;
        for (range, replacement) in gaps {
            if range.start < base || range.end > self.line.source_end() || range.is_empty() {
                continue;
            }
            let rel = LineRange::from_rel((range.start - base)..(range.end - base));
            let overlaps = |r: &LineRange| r.start < rel.end && rel.start < r.end;
            if hidden.iter().any(overlaps) || subs.iter().any(|s| overlaps(&s.range)) {
                continue;
            }
            subs.push(LineSubstitution {
                range: rel,
                replacement: replacement.clone(),
            });
            added = true;
        }
        if !added {
            return self.clone();
        }
        subs.sort_by_key(|s| s.range.start);
        let display = build_display(raw_line, self.line.prefix_len as usize, &hidden, &subs);
        let mut inline = match self.inline.as_deref() {
            Some(inl) => inl.clone(),
            None => ResolvedInline {
                content_end: self.content_end(),
                prefix_hidden: self.prefix_hidden(),
                hidden_ranges: Box::default(),
                inline_pairs: Box::default(),
                display_text_owned: None,
                styled_segments: Box::default(),
                link_hits: None,
                substitutions: Box::default(),
            },
        };
        inline.display_text_owned = display;
        inline.substitutions = subs.into_boxed_slice();
        ResolvedLine {
            line: self.line,
            inline: Some(Arc::new(inline)),
        }
    }

    /// If `offset` sits strictly inside or at the right edge of a substitution
    /// span, return its document-absolute source byte range (for Left/Backspace).
    pub fn substitution_ending_or_containing(
        &self,
        offset: usize,
    ) -> Option<std::ops::Range<usize>> {
        let base = self.line.source_start();
        self.substitutions().iter().find_map(|s| {
            let r = s.range.to_abs(base);
            (offset > r.start && offset <= r.end).then_some(r)
        })
    }

    /// If `offset` sits at the left edge or strictly inside a substitution span,
    /// return its document-absolute source byte range (for Right/Delete).
    pub fn substitution_starting_or_containing(
        &self,
        offset: usize,
    ) -> Option<std::ops::Range<usize>> {
        let base = self.line.source_start();
        self.substitutions().iter().find_map(|s| {
            let r = s.range.to_abs(base);
            (offset >= r.start && offset < r.end).then_some(r)
        })
    }

    #[inline]
    pub(crate) fn display_text_owned(&self) -> Option<&str> {
        self.inline.as_deref()?.display_text_owned.as_deref()
    }

    /// The explicit offset map of a line with inline hidden markup or
    /// substitutions, rebuilt on demand. `None` means the O(1) prefix
    /// arithmetic (`prefix_end()..source_end()`) applies.
    pub(crate) fn offset_map_cached(&self) -> Option<RowOffsetMap> {
        self.display_text_owned()?;
        let mut scratch = [LineRange::new(0, 0); 1];
        Some(RowOffsetMap::from_hidden_ranges_with_subs(
            self.line.source_start(),
            self.line.source_end(),
            self.line.prefix_end(),
            self.line.source_start(),
            self.hidden_ranges_slice(&mut scratch),
            self.substitutions(),
        ))
    }

    /// Visible text in WYSIWYG mode (with hidden ranges stripped). Borrows
    /// zero-copy from `content` whenever the line has no inline hidden markup.
    #[inline]
    pub fn display_text<'a>(&'a self, content: &'a str) -> &'a str {
        if let Some(owned) = self.display_text_owned() {
            owned
        } else {
            let start = self.line.prefix_end().min(self.line.source_end());
            content.get(start..self.line.source_end()).unwrap_or("")
        }
    }

    /// Byte length of the visible WYSIWYG display text, in O(1) without
    /// borrowing the document text.
    #[inline]
    pub fn display_len(&self) -> usize {
        match self.display_text_owned() {
            Some(owned) => owned.len(),
            None => self
                .line
                .source_end()
                .saturating_sub(self.line.prefix_end()),
        }
    }

    #[inline]
    fn has_only_prefix_hidden(&self) -> bool {
        self.substitutions().is_empty()
            && match &self.inline {
                Some(inl) => {
                    inl.prefix_hidden || (inl.hidden_ranges.is_empty() && self.line.prefix_len == 0)
                }
                None => self.line.prefix_hidden() || self.line.prefix_len == 0,
            }
    }

    #[inline]
    fn visit_visible_segments(
        &self,
        mut f: impl FnMut(std::ops::Range<usize>, std::ops::Range<usize>, bool) -> bool,
    ) {
        let line_start = self.line.source_start();
        let line_end = self.line.source_end();
        let mut disp = 0usize;
        let mut cursor = line_start;
        let mut emitted = false;
        let mut scratch = [LineRange::new(0, 0); 1];
        let hidden = self.hidden_ranges_slice(&mut scratch);
        let subs = self.substitutions();
        let mut hi = 0usize;
        let mut si = 0usize;
        while hi < hidden.len() || si < subs.len() {
            let next_h = hidden.get(hi).map(|h| {
                let abs = h.to_abs(line_start);
                (
                    abs.start.clamp(line_start, line_end),
                    abs.end.clamp(line_start, line_end),
                )
            });
            let next_s = subs.get(si).map(|s| {
                let abs = s.range.to_abs(line_start);
                (abs.start, abs.end, s.replacement.len())
            });
            let take_sub = match (next_h, next_s) {
                (Some((hs, _)), Some((ss, _, _))) => ss < hs,
                (None, Some(_)) => true,
                _ => false,
            };
            if take_sub {
                let (ss, se, rlen) = next_s.unwrap();
                si += 1;
                if se <= cursor || ss < line_start || se > line_end {
                    continue;
                }
                if ss > cursor {
                    let start = disp;
                    disp += ss - cursor;
                    if !f(start..disp, cursor..ss, false) {
                        return;
                    }
                }
                let start = disp;
                disp += rlen;
                emitted = true;
                if !f(start..disp, ss..se, true) {
                    return;
                }
                cursor = cursor.max(se);
            } else {
                let (hs, he) = next_h.unwrap();
                hi += 1;
                if he <= cursor {
                    continue;
                }
                if hs > cursor {
                    let start = disp;
                    disp += hs - cursor;
                    emitted = true;
                    if !f(start..disp, cursor..hs, false) {
                        return;
                    }
                }
                cursor = cursor.max(he);
            }
        }
        if cursor < line_end {
            let start = disp;
            disp += line_end - cursor;
            emitted = true;
            let _ = f(start..disp, cursor..line_end, false);
        }
        if !emitted {
            let anchor = self.line.prefix_end().clamp(line_start, line_end);
            let _ = f(0..0, anchor..anchor, false);
        }
    }

    #[inline]
    pub fn source_to_display(&self, source_offset: usize) -> usize {
        if self.has_only_prefix_hidden() {
            let vis = self.line.prefix_end().min(self.line.source_end());
            return source_offset
                .saturating_sub(vis)
                .min(self.line.source_end().saturating_sub(vis));
        }
        let mut result = 0usize;
        self.visit_visible_segments(|d, s, atomic| {
            if source_offset < s.start {
                result = d.start;
                return false;
            }
            if source_offset <= s.end {
                result = if atomic {
                    if source_offset == s.end {
                        d.end
                    } else {
                        d.start
                    }
                } else {
                    d.start + (source_offset - s.start).min(d.len())
                };
                return false;
            }
            result = d.end;
            true
        });
        result
    }

    #[inline]
    pub fn display_to_source(&self, display_offset: usize) -> usize {
        if self.has_only_prefix_hidden() {
            let vis = self.line.prefix_end().min(self.line.source_end());
            return (vis + display_offset).min(self.line.source_end());
        }
        let mut result = self
            .line
            .prefix_end()
            .clamp(self.line.source_start(), self.line.source_end());
        self.visit_visible_segments(|d, s, atomic| {
            if display_offset < d.end {
                result = if atomic {
                    let into = display_offset.saturating_sub(d.start);
                    if into * 2 >= d.len() {
                        s.end
                    } else {
                        s.start
                    }
                } else {
                    let offset_in_seg = display_offset.saturating_sub(d.start).min(s.len());
                    s.start + offset_in_seg
                };
                return false;
            }
            result = s.end;
            true
        });
        result
    }

    #[inline]
    pub fn slice_bounds(&self, disp_range: std::ops::Range<usize>) -> (usize, usize) {
        if self.has_only_prefix_hidden() {
            return (
                self.display_to_source(disp_range.start),
                self.display_to_source(disp_range.end),
            );
        }
        let mut first = None;
        let mut last = None;
        self.visit_visible_segments(|d, s, atomic| {
            if d.end <= disp_range.start || d.start >= disp_range.end {
                return true;
            }
            let overlap_start = d.start.max(disp_range.start);
            let overlap_end = d.end.min(disp_range.end);
            if overlap_end > overlap_start
                || (d.start == d.end && d.start >= disp_range.start && d.start <= disp_range.end)
            {
                first.get_or_insert_with(|| {
                    RowOffsetMap::slice_source(overlap_start, &d, &s, atomic)
                });
                last = Some(RowOffsetMap::slice_source(overlap_end, &d, &s, atomic));
            }
            true
        });
        (
            first.unwrap_or_else(|| self.display_to_source(disp_range.start)),
            last.unwrap_or_else(|| self.display_to_source(disp_range.end)),
        )
    }

    /// The styled segments that show in `disp_range`, a visual row of the
    /// line, with where each one is in the whole line's display text.
    ///
    /// Finding that place walks the line from its start, so segments of other
    /// rows are first left out by their source range. Doing it for every
    /// segment in every row took seconds per frame on one 16 KB line.
    pub fn segments_in_row(
        &self,
        disp_range: std::ops::Range<usize>,
    ) -> impl Iterator<Item = (&StyledSegment, std::ops::Range<usize>)> {
        let segments = self.styled_segments();
        let (row_start, row_end) = if segments.is_empty() {
            (0, 0)
        } else {
            self.slice_bounds(disp_range.clone())
        };
        let line_start = self.source_start();
        segments.iter().filter_map(move |seg| {
            let source = seg.source(line_start);
            if source.end < row_start || source.start > row_end {
                return None;
            }
            let start = self.source_to_display(source.start);
            let end = self.source_to_display(source.end);
            (end > disp_range.start && start < disp_range.end).then_some((seg, start..end))
        })
    }

    pub fn slice_display(&self, disp_range: std::ops::Range<usize>) -> RowOffsetMap {
        if let Some(map) = self.offset_map_cached() {
            map.slice_display(disp_range)
        } else {
            let start = self.display_to_source(disp_range.start);
            let end = self.display_to_source(disp_range.end);
            RowOffsetMap::identity(start, end)
        }
    }

    /// Materialize an `Arc<RowOffsetMap>` (used only for visible shaped rows).
    pub fn to_offset_map(&self) -> Arc<RowOffsetMap> {
        if let Some(map) = self.offset_map_cached() {
            return Arc::new(map);
        }
        let vis = self.line.prefix_end().min(self.line.source_end());
        let len = self.line.source_end().saturating_sub(vis);
        Arc::new(RowOffsetMap {
            segments: RowSegments::One((0..len, vis..self.line.source_end(), false)),
            line_start: self.line.source_start(),
            line_end: self.line.source_end(),
            visible_start: vis,
        })
    }
}

/// Build `display_text_owned` only when `hidden` hides bytes beyond the
/// leading `0..prefix_len` prefix or when `subs` has display substitutions.
/// Otherwise it stays `None` (zero heap allocations).
pub(super) fn build_display(
    line: &str,
    prefix_len: usize,
    hidden: &[LineRange],
    subs: &[LineSubstitution],
) -> Option<Box<str>> {
    let only_prefix = subs.is_empty()
        && ((hidden.is_empty() && prefix_len == 0)
            || (hidden.len() == 1 && hidden[0].start == 0 && hidden[0].end as usize == prefix_len));
    if only_prefix {
        return None;
    }
    let line_end = line.len();
    if subs.is_empty() {
        let mut visible_bytes = 0usize;
        let mut cursor = 0usize;
        for &h in hidden {
            let h_start = (h.start as usize).min(line_end);
            let h_end = (h.end as usize).min(line_end);
            if h_start > cursor {
                visible_bytes += h_start - cursor;
            }
            cursor = cursor.max(h_end);
        }
        if cursor < line_end {
            visible_bytes += line_end - cursor;
        }
        let mut display = String::with_capacity(visible_bytes);
        let mut cursor = 0usize;
        for &h in hidden {
            let h_start = (h.start as usize).min(line_end);
            let h_end = (h.end as usize).min(line_end);
            if h_start > cursor {
                display.push_str(&line[cursor..h_start]);
            }
            cursor = cursor.max(h_end);
        }
        if cursor < line_end {
            display.push_str(&line[cursor..line_end]);
        }
        return Some(display.into_boxed_str());
    }

    let mut display = String::with_capacity(line_end);
    let mut cursor = 0usize;
    let mut hi = 0usize;
    let mut si = 0usize;
    while hi < hidden.len() || si < subs.len() {
        let next_h = hidden.get(hi).map(|h| {
            (
                (h.start as usize).min(line_end),
                (h.end as usize).min(line_end),
            )
        });
        let next_s = subs.get(si).map(|s| {
            (
                s.range.start as usize,
                s.range.end as usize,
                s.replacement.as_ref(),
            )
        });
        let take_sub = match (next_h, next_s) {
            (Some((hs, _)), Some((ss, _, _))) => ss < hs,
            (None, Some(_)) => true,
            _ => false,
        };
        if take_sub {
            let (ss, se, repl) = next_s.unwrap();
            si += 1;
            if se <= cursor || se > line_end {
                continue;
            }
            if ss > cursor {
                display.push_str(&line[cursor..ss]);
            }
            display.push_str(repl);
            cursor = cursor.max(se);
        } else {
            let (hs, he) = next_h.unwrap();
            hi += 1;
            if he <= cursor {
                continue;
            }
            if hs > cursor {
                display.push_str(&line[cursor..hs]);
            }
            cursor = cursor.max(he);
        }
    }
    if cursor < line_end {
        display.push_str(&line[cursor..line_end]);
    }
    Some(display.into_boxed_str())
}

/// Maximum number of lazily resolved lines kept in [`InlineCache`].
/// Strictly bounds WYSIWYG inline memory to ~50–100 KiB regardless of file size.
const INLINE_CACHE_MAX: usize = 512;

#[derive(Default)]
pub(crate) struct InlineCache {
    /// `line_idx -> (tick_and_flags, resolved)` where bit 0 of `tick_and_flags`
    /// is `1` if the entry was produced by a multi-line soft-break run and
    /// `tick_and_flags >> 1` is the LRU access tick.
    entries: crate::fxhash::FxHashMap<usize, (u64, Option<Arc<ResolvedInline>>)>,
    tick: u64,
    /// Verified unbroken soft-break continuation chain strictly longer than
    /// `MAX_SOFT_RUN_LINES`, letting sequential line resolution skip repeating
    /// the 64-line walk in O(1). Cleared on splice/clear.
    long_chain_hint: Option<std::ops::Range<usize>>,
    scratch: InlineScratch,
}

impl InlineCache {
    #[inline]
    fn pack_meta(tick: u64, from_soft_run: bool) -> u64 {
        (tick << 1) | u64::from(from_soft_run)
    }

    #[inline]
    fn get(&mut self, line_idx: usize) -> Option<Option<Arc<ResolvedInline>>> {
        let entry = self.entries.get_mut(&line_idx)?;
        self.tick = self.tick.wrapping_add(1);
        let from_soft_run = (entry.0 & 1) != 0;
        entry.0 = Self::pack_meta(self.tick, from_soft_run);
        Some(entry.1.clone())
    }

    fn insert(&mut self, line_idx: usize, val: Option<Arc<ResolvedInline>>, from_soft_run: bool) {
        if !self.entries.contains_key(&line_idx) && self.entries.len() >= INLINE_CACHE_MAX {
            self.evict_oldest_half();
        }
        self.tick = self.tick.wrapping_add(1);
        self.entries
            .insert(line_idx, (Self::pack_meta(self.tick, from_soft_run), val));
    }

    fn evict_oldest_half(&mut self) {
        let mut ticks: Vec<u64> = self.entries.values().map(|(m, _)| *m >> 1).collect();
        let mid = ticks.len() / 2;
        if mid == 0 {
            return;
        }
        let (_, median, _) = ticks.select_nth_unstable(mid);
        let cutoff = *median;
        self.entries.retain(|_, (m, _)| (*m >> 1) > cutoff);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.long_chain_hint = None;
    }

    /// Evict every entry in `hard_start..hard_end_old`, plus every soft-run
    /// entry in `soft_start..soft_end_old`, and shift surviving entries at
    /// `>= shift_from_old` by `line_delta`.
    fn apply_splice(
        &mut self,
        hard_start: usize,
        hard_end_old: usize,
        soft_start: usize,
        soft_end_old: usize,
        shift_from_old: usize,
        line_delta: isize,
    ) {
        self.long_chain_hint = None;
        if self.entries.is_empty() {
            return;
        }
        let should_evict = |k: usize, meta: u64| {
            (k >= hard_start && k < hard_end_old)
                || ((meta & 1) != 0 && k >= soft_start && k < soft_end_old)
        };
        if line_delta == 0 {
            self.entries.retain(|&k, (meta, _)| !should_evict(k, *meta));
            return;
        }
        let old = std::mem::take(&mut self.entries);
        self.entries.reserve(old.len());
        for (k, v) in old {
            if should_evict(k, v.0) {
                continue;
            }
            let new_k = if k >= shift_from_old {
                (k as isize + line_delta) as usize
            } else {
                k
            };
            self.entries.insert(new_k, v);
        }
    }

    #[cfg(all(test, feature = "heap-count"))]
    pub(crate) fn stats(&self) -> (usize, usize) {
        let resolved = self.entries.values().filter(|(_, v)| v.is_some()).count();
        (self.entries.len(), resolved)
    }
}

/// RAII guard holding at most one non-blocking borrow of [`InlineCache`] for
/// tight height-estimation loops over `ParsedDocument::lines`.
pub struct DisplayTextFastGuard<'a> {
    doc: &'a ParsedDocument,
    content: &'a str,
    cache: Option<std::sync::MutexGuard<'a, InlineCache>>,
}

impl DisplayTextFastGuard<'_> {
    /// The same texts, to share between threads while this guard is held.
    #[inline]
    pub fn texts(&self) -> DisplayTexts<'_> {
        DisplayTexts {
            doc: self.doc,
            content: self.content,
            cache: self.cache.as_deref(),
        }
    }
}

/// See [`DisplayTextFastGuard::texts`].
#[derive(Clone, Copy)]
pub struct DisplayTexts<'a> {
    doc: &'a ParsedDocument,
    content: &'a str,
    cache: Option<&'a InlineCache>,
}

impl<'a> DisplayTexts<'a> {
    /// Best zero-parse display text slice of line `idx`: uses cached inline
    /// `display_text_owned` if already cached, else borrows zero-copy from
    /// `content` without invoking `pulldown-cmark`.
    #[inline]
    pub fn display_text(&self, idx: usize) -> &'a str {
        let line = self.doc.lines[idx];
        if line.needs_inline_resolve_standalone() {
            if let Some(cache) = self.cache {
                if let Some((_, Some(inl))) = cache.entries.get(&idx) {
                    if let Some(owned) = inl.display_text_owned.as_deref() {
                        return owned;
                    }
                }
            }
        }
        let start = line.prefix_end().min(line.source_end());
        let end =
            (line.source_start() + line.heading_content_end() as usize).min(line.source_end());
        self.content.get(start..end).unwrap_or("")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedDocument {
    pub lines: Vec<ParsedLine>,
    /// Fenced code block ranges `(open_fence_line_range, close_fence_line_range)`.
    pub code_blocks: Vec<(LineRange, LineRange)>,
    /// Per-table metadata (alignments and full table source byte range).
    pub tables: Vec<TableMeta>,
    /// Per-row line-relative cell ranges for every [`LineKind::TableRow`].
    pub table_rows: TableRows,
    /// Bookkeeping for incremental updates; not part of equality.
    pub meta: ParseMeta,
}

/// What an incremental update and the caches built on a parse need, beyond
/// the parse itself. Two parses of the same text compare equal whatever
/// their meta.
pub struct ParseMeta {
    /// Parser state before every `CHECKPOINT_EVERY`-th line (and wherever
    /// an update resumed), to resume after an edit.
    pub(crate) checkpoints: Vec<(usize, ParseState)>,
    /// Changes whenever the lines change, so caches can tell parses apart.
    pub generation: u64,
    /// Changes when a link or footnote label starts or stops resolving.
    /// This can change the displayed text of lines outside the edit.
    pub(crate) reference_generation: u64,
    /// Number of [`LineKind::TableRow`] lines in the document.
    pub(crate) table_line_count: usize,
    /// Contiguous line-index spans `[start..end)` of each table in `lines`.
    pub(crate) table_ranges: Vec<std::ops::Range<usize>>,
    /// Sorted line indices of paragraph lines starting with `![` (image candidates).
    pub(crate) image_lines: Vec<u32>,
    /// The last incremental update: `(generation before it, first line,
    /// lines removed, lines inserted)`. Lets caches keyed by line index
    /// follow the edit instead of starting over.
    pub last_splice: Option<(u64, usize, usize, usize)>,
    /// Byte delta of the last incremental edit (`new_len - old_len`), used
    /// by caches that also store byte offsets (e.g. `outline_cache`).
    pub last_byte_delta: isize,
    /// Document-level link reference definitions (`[ref]: url`) and footnote
    /// definitions (`[^1]: note`) for WYSIWYG resolution & incremental updates.
    pub(crate) ref_index: RefIndex,
    /// Bounded on-demand inline parse cache (max [`INLINE_CACHE_MAX`] entries).
    pub(crate) inline_cache: std::sync::Mutex<InlineCache>,
    /// Fast lock-free hint: true once at least one entry is stored in `inline_cache`.
    pub(crate) inline_cache_nonempty: std::sync::atomic::AtomicBool,
    /// Conservative hint: true if any line in the document may contain `$`.
    pub has_dollar_lines: bool,
    /// Conservative hint: true if any opening code fence in the document may be a `math` fence.
    pub has_math_fences: bool,
}

impl Default for ParseMeta {
    fn default() -> Self {
        Self {
            checkpoints: Vec::new(),
            generation: 0,
            reference_generation: 0,
            table_line_count: 0,
            table_ranges: Vec::new(),
            image_lines: Vec::new(),
            last_splice: None,
            last_byte_delta: 0,
            ref_index: RefIndex::default(),
            inline_cache: std::sync::Mutex::new(InlineCache::default()),
            inline_cache_nonempty: std::sync::atomic::AtomicBool::new(false),
            has_dollar_lines: true,
            has_math_fences: true,
        }
    }
}

impl Clone for ParseMeta {
    fn clone(&self) -> Self {
        Self {
            checkpoints: self.checkpoints.clone(),
            generation: self.generation,
            reference_generation: self.reference_generation,
            table_line_count: self.table_line_count,
            table_ranges: self.table_ranges.clone(),
            image_lines: self.image_lines.clone(),
            last_splice: self.last_splice,
            last_byte_delta: self.last_byte_delta,
            ref_index: self.ref_index.clone(),
            inline_cache: std::sync::Mutex::new(InlineCache::default()),
            inline_cache_nonempty: std::sync::atomic::AtomicBool::new(false),
            has_dollar_lines: self.has_dollar_lines,
            has_math_fences: self.has_math_fences,
        }
    }
}

impl std::fmt::Debug for ParseMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParseMeta")
            .field("checkpoints_len", &self.checkpoints.len())
            .field("generation", &self.generation)
            .field("reference_generation", &self.reference_generation)
            .field("table_line_count", &self.table_line_count)
            .field("table_ranges", &self.table_ranges)
            .field("image_lines", &self.image_lines)
            .field("last_splice", &self.last_splice)
            .field("last_byte_delta", &self.last_byte_delta)
            .field("ref_index", &self.ref_index)
            .field("has_dollar_lines", &self.has_dollar_lines)
            .field("has_math_fences", &self.has_math_fences)
            .finish()
    }
}

impl PartialEq for ParseMeta {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for ParseMeta {}

impl ParsedDocument {
    /// Zero-allocation view of the table row metadata & line-relative cells for `line`.
    #[inline]
    pub fn table_row_ref(&self, line: &ParsedLine) -> Option<TableRowRef<'_>> {
        let LineKind::TableRow { row_index, .. } = line.kind() else {
            return None;
        };
        let (row, stored_cells, stored_raw_cells) = self.table_rows.get(row_index as usize)?;
        let meta = self.tables.get(row.table_index as usize)?;
        let line_len = table_index_u32(line.source_end() - line.source_start());
        Some(TableRowRef {
            line_start: line.source_start(),
            stored_cells,
            stored_raw_cells,
            cols: row.col_count as usize,
            missing: LineRange::new(line_len, line_len),
            alignments: &meta.alignments,
            table_source: meta.source.to_abs(0),
        })
    }

    /// Resolve line `idx` with its inline markup (lazily parsed and cached).
    /// Plain lines (blank, code, HR, frontmatter, plain prose outside a
    /// multi-line trigger run) take a lock-free, zero-allocation fast path.
    pub fn resolve_line(&self, idx: usize, content: &str) -> ResolvedLine {
        let line = self.lines[idx];
        let in_soft_chain = (idx > 0
            && rich::could_be_para_continuation(&self.lines[idx - 1], &line))
            || (idx + 1 < self.lines.len()
                && rich::could_be_para_continuation(&line, &self.lines[idx + 1]));

        if !in_soft_chain && !line.needs_inline_resolve_standalone() {
            return ResolvedLine { line, inline: None };
        }

        if self
            .meta
            .inline_cache_nonempty
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            let mut cache = self
                .meta
                .inline_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = cache.get(idx) {
                return ResolvedLine { line, inline: hit };
            }
            let soft_run = if in_soft_chain {
                rich::soft_run_for_line_cached(
                    &self.lines,
                    idx,
                    content,
                    &mut cache.long_chain_hint,
                )
            } else {
                None
            };
            if soft_run.is_none() && !line.needs_inline_resolve_standalone() {
                if in_soft_chain {
                    cache.insert(idx, None, false);
                }
                return ResolvedLine { line, inline: None };
            }
            return self.resolve_line_miss(idx, line, content, soft_run, &mut cache);
        }

        let mut cold_hint = None;
        let soft_run = if in_soft_chain {
            rich::soft_run_for_line_cached(&self.lines, idx, content, &mut cold_hint)
        } else {
            None
        };
        if soft_run.is_none() && !line.needs_inline_resolve_standalone() {
            return ResolvedLine { line, inline: None };
        }
        let mut cache = self
            .meta
            .inline_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if cold_hint.is_some() && cache.long_chain_hint.is_none() {
            cache.long_chain_hint = cold_hint;
        }
        if let Some(hit) = cache.get(idx) {
            return ResolvedLine { line, inline: hit };
        }
        self.resolve_line_miss(idx, line, content, soft_run, &mut cache)
    }

    fn resolve_line_miss(
        &self,
        idx: usize,
        line: ParsedLine,
        content: &str,
        soft_run: Option<std::ops::Range<usize>>,
        cache: &mut InlineCache,
    ) -> ResolvedLine {
        if let Some(run) = soft_run {
            if let Some(entries) = rich::resolve_multiline_run(
                &self.lines,
                run,
                content,
                &self.meta.ref_index,
                &mut cache.scratch,
            ) {
                let mut target = None;
                for (k, resolved) in entries {
                    if k == idx {
                        target = resolved.clone();
                    }
                    cache.insert(k, resolved, true);
                }
                self.meta
                    .inline_cache_nonempty
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                return ResolvedLine {
                    line,
                    inline: target,
                };
            }
        }
        let inline = if line.needs_inline_resolve_standalone() {
            resolve_single_line(self, idx, content, &mut cache.scratch)
        } else {
            None
        };
        cache.insert(idx, inline.clone(), false);
        self.meta
            .inline_cache_nonempty
            .store(true, std::sync::atomic::Ordering::Relaxed);
        ResolvedLine { line, inline }
    }

    /// Multi-line display formulas intersecting `lines`, plus lone display
    /// formulas in quotes so they use the same layout with quote bars.
    /// Only pair delimiters in one paragraph at one quote depth. The TeX
    /// excludes the quote markers on every line.
    pub fn display_math_blocks(
        &self,
        lines: std::ops::Range<usize>,
        content: &str,
    ) -> Vec<(std::ops::Range<usize>, String)> {
        if !self.meta.has_dollar_lines {
            return Vec::new();
        }
        /// How far a paragraph is followed up or down from `lines`.
        const MAX_REACH: usize = 256;
        let text = |idx: usize| {
            let line = &self.lines[idx];
            content
                .get(line.source_start() + line.prefix_len as usize..line.source_end())
                .unwrap_or("")
        };
        let end = lines.end.min(self.lines.len());
        let mut out = Vec::new();
        let mut idx = lines.start;
        while idx < end {
            let depth = self.lines[idx].quote_depth;
            let inner_depth = self.lines[idx].inner_quote_depth;
            let starts_item = |i: usize| {
                inner_depth > 0 && matches!(self.lines[i].kind(), LineKind::ListItem { .. })
            };
            let in_run = |i: usize| {
                let line = &self.lines[i];
                line.quote_depth == depth
                    && line.inner_quote_depth == inner_depth
                    && match line.kind() {
                        LineKind::Paragraph => depth == 0,
                        LineKind::Blockquote => !text(i).trim().is_empty(),
                        LineKind::ListItem { .. } => starts_item(i) && !text(i).trim().is_empty(),
                        _ => false,
                    }
            };
            if !in_run(idx) {
                idx += 1;
                continue;
            }
            // The whole paragraph, so `$$` lines pair as the exports pair them.
            let mut first = idx;
            while first > 0 && idx - first < MAX_REACH && !starts_item(first) && in_run(first - 1) {
                first -= 1;
            }
            let mut last = idx;
            while last + 1 < self.lines.len()
                && last - idx < MAX_REACH
                && !starts_item(last + 1)
                && in_run(last + 1)
            {
                last += 1;
            }
            let mut open: Option<usize> = None;
            #[allow(clippy::needless_range_loop)]
            for i in first..=last {
                if i >= end && open.is_none() {
                    break;
                }
                if !self.lines[i].has_inline_triggers() {
                    continue;
                }
                let t = text(i);
                let bytes = t.as_bytes();
                if memchr::memchr(b'$', bytes).is_none() {
                    continue;
                }
                if t.trim() == "$$" {
                    match open.take() {
                        None => open = Some(i),
                        Some(o) => {
                            if i > o + 1 && o < end && i >= lines.start {
                                let mut latex = text(o + 1).to_owned();
                                for j in o + 2..i {
                                    latex.push('\n');
                                    latex.push_str(text(j));
                                }
                                if !latex.trim().is_empty() {
                                    out.push((o..i + 1, latex));
                                }
                            }
                        }
                    }
                    continue;
                }
                // A whole `$$a$$` line is one closed formula, so a `$$` block
                // after it in the paragraph still pairs. Outside a quote the
                // line's own math span draws it; inside one it is a block here.
                if open.is_none() {
                    if let Some(latex) = super::math::lone_display_formula(t) {
                        if depth > 0 && i >= lines.start {
                            out.push((i..i + 1, latex.to_owned()));
                        }
                        continue;
                    }
                }
                let unescaped_dollar =
                    memchr::memchr_iter(b'$', bytes).any(|at| !is_escaped_at(bytes, at));
                if (open.is_some() && unescaped_dollar) || t.contains("$$") {
                    break;
                }
            }
            idx = last + 1;
        }
        out
    }

    /// Resolve the line containing byte `offset`.
    #[inline]
    pub fn resolve_line_at_offset(&self, offset: usize, content: &str) -> Option<ResolvedLine> {
        self.line_index_at(offset)
            .map(|i| self.resolve_line(i, content))
    }

    /// Borrow the cached inline entries once (non-blocking) for tight loops like
    /// `HeightEstimates::fill_stale`, avoiding a per-line mutex `try_lock`.
    #[inline]
    pub fn display_text_fast_guard<'a>(&'a self, content: &'a str) -> DisplayTextFastGuard<'a> {
        let cache = if self
            .meta
            .inline_cache_nonempty
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            self.meta.inline_cache.try_lock().ok()
        } else {
            None
        };
        DisplayTextFastGuard {
            doc: self,
            content,
            cache,
        }
    }

    #[cfg(all(test, feature = "heap-count"))]
    pub fn inline_cache_stats_for_bench(&self) -> (usize, usize) {
        self.meta
            .inline_cache
            .lock()
            .map(|c| c.stats())
            .unwrap_or((0, 0))
    }

    /// Checkpoint `(line_index, state)` at or before `first_line.saturating_sub(1)`
    /// suitable for reparsing a local window covering `first_line..=last_line`.
    pub(crate) fn local_window_checkpoint(&self, first_line: usize) -> (usize, ParseState) {
        let mut para_start = first_line.min(self.lines.len().saturating_sub(1));
        while para_start > 0
            && first_line - para_start <= rich::MAX_SOFT_RUN_LINES
            && rich::could_be_para_continuation(
                &self.lines[para_start - 1],
                &self.lines[para_start],
            )
        {
            para_start -= 1;
        }
        let target = para_start.saturating_sub(1);
        let below = self.meta.checkpoints.partition_point(|(l, _)| *l <= target);
        self.meta.checkpoints[..below]
            .iter()
            .rev()
            .find(|(l, state)| {
                state.table.is_none()
                    && state.frontmatter_close == u32::MAX
                    && (*l == 0
                        || first_line - *l > rich::MAX_SOFT_RUN_LINES + 1
                        || !rich::could_be_para_continuation(&self.lines[*l - 1], &self.lines[*l]))
            })
            .cloned()
            .unwrap_or_else(|| (0, ParseState::default()))
    }

    /// Byte offset of the latest checkpoint at or before `line_idx` whose
    /// parser state equals `ParseState::default()`, so slicing `content` from
    /// that offset parses identically to the full document.
    pub(crate) fn clean_slice_start(&self, line_idx: usize) -> usize {
        let mut para_start = line_idx.min(self.lines.len().saturating_sub(1));
        while para_start > 0
            && line_idx - para_start <= rich::MAX_SOFT_RUN_LINES
            && rich::could_be_para_continuation(
                &self.lines[para_start - 1],
                &self.lines[para_start],
            )
        {
            para_start -= 1;
        }
        let below = self
            .meta
            .checkpoints
            .partition_point(|(l, _)| *l <= para_start);
        let default_state = ParseState::default();
        self.meta.checkpoints[..below]
            .iter()
            .rev()
            .find(|(l, state)| {
                *state == default_state
                    && (*l == 0
                        || line_idx - *l > rich::MAX_SOFT_RUN_LINES + 1
                        || !rich::could_be_para_continuation(&self.lines[*l - 1], &self.lines[*l]))
            })
            .and_then(|(l, _)| self.lines.get(*l).map(|line| line.source_start()))
            .unwrap_or(0)
    }

    /// Last line index of the soft-break paragraph continuation chain starting at
    /// `last_line` (capped past `MAX_SOFT_RUN_LINES` so local verification/editing
    /// windows stay O(1) bounded in huge single-paragraph documents).
    pub(crate) fn soft_para_end(&self, last_line: usize) -> usize {
        let mut end = last_line.min(self.lines.len().saturating_sub(1));
        while end + 1 < self.lines.len()
            && end - last_line <= rich::MAX_SOFT_RUN_LINES
            && rich::could_be_para_continuation(&self.lines[end], &self.lines[end + 1])
        {
            end += 1;
        }
        end
    }

    /// Parse a local slice of markdown starting from a saved checkpoint `state`.
    /// Returned line offsets are relative to `window_text`.
    pub(crate) fn parse_window_from_state(
        window_text: &str,
        base_line: usize,
        mut state: ParseState,
        ref_index: &RefIndex,
    ) -> ParsedDocument {
        let mut raw = LineSource::all(window_text);
        let hint = crate::model::text_ops::count_line_endings(window_text.as_bytes()) + 1;
        let mut lines = Vec::with_capacity(hint);
        let mut tables = Vec::new();
        let mut table_rows = TableRows::default();
        parse_lines(
            &mut raw,
            base_line,
            &mut state,
            &mut lines,
            &mut tables,
            &mut table_rows,
            None,
            |_, _, _| Step::Parse,
        );
        ParsedDocument {
            lines,
            code_blocks: Vec::new(),
            tables,
            table_rows,
            meta: ParseMeta {
                ref_index: ref_index.clone(),
                ..ParseMeta::default()
            },
        }
    }

    /// Cross-line [`InlinePair`]s overlapping `line_range` with document-absolute
    /// byte offsets. Empty (and O(1)) outside multi-line soft-break paragraphs.
    pub(crate) fn multiline_inline_pairs_for_lines(
        &self,
        text: &str,
        line_range: std::ops::Range<usize>,
    ) -> Vec<InlinePair> {
        rich::multiline_inline_pairs_for_lines(&self.lines, text, line_range, &self.meta.ref_index)
    }

    /// Cross-line [`InlinePair`]s covering the line at `offset`.
    pub(crate) fn multiline_inline_pairs_at(&self, text: &str, offset: usize) -> Vec<InlinePair> {
        let Some(idx) = self.line_index_at(offset) else {
            return Vec::new();
        };
        rich::multiline_inline_pairs_for_lines(
            &self.lines,
            text,
            idx..idx + 1,
            &self.meta.ref_index,
        )
    }

    /// Every inline delimiter pair in the document, line by line. Only the
    /// tests want the flat view; the editor looks pairs up by line.
    #[cfg(test)]
    pub fn all_inline_pairs(&self, content: &str) -> Vec<InlinePair> {
        let mut out = Vec::new();
        for i in 0..self.lines.len() {
            out.extend(self.resolve_line(i, content).inline_pairs());
        }
        out
    }

    /// Index of the line whose source range contains `offset` (inclusive end,
    /// so a line's terminating newline maps to that line).
    pub fn line_index_at(&self, offset: usize) -> Option<usize> {
        if self.lines.is_empty() {
            return None;
        }
        let i = self.lines.partition_point(|l| l.source_start() <= offset);
        if i == 0 {
            return None;
        }
        let idx = i - 1;
        if offset <= self.lines[idx].source_end() {
            Some(idx)
        } else {
            None
        }
    }

    pub fn line_at_offset(&self, offset: usize) -> Option<&ParsedLine> {
        self.line_index_at(offset).map(|i| &self.lines[i])
    }

    /// Lines whose source overlaps half-open `range`. An empty range is the
    /// line that contains the caret. `pad` extra lines on each side are
    /// included so neighbor-span expansion still sees adjacent pairs.
    pub fn overlapping_line_span(
        &self,
        range: std::ops::Range<usize>,
        pad: usize,
    ) -> std::ops::Range<usize> {
        if self.lines.is_empty() {
            return 0..0;
        }
        let (first, last) = if range.end <= range.start {
            match self.line_index_at(range.start) {
                Some(i) => (i, i + 1),
                None => return 0..0,
            }
        } else {
            let first = self
                .lines
                .partition_point(|l| l.source_end() <= range.start);
            let last = self.lines.partition_point(|l| l.source_start() < range.end);
            (first, last.max(first))
        };
        first.saturating_sub(pad)..last.saturating_add(pad).min(self.lines.len())
    }

    pub fn lines_overlapping(&self, range: std::ops::Range<usize>) -> &[ParsedLine] {
        let span = self.overlapping_line_span(range, 0);
        &self.lines[span]
    }

    /// The text of `range` as the WYSIWYG view shows it: inline markers,
    /// block prefixes, fence lines and rules are dropped, and list items get
    /// a plain bullet back. Tables are copied as their Markdown source.
    pub fn visible_text(&self, content: &str, range: std::ops::Range<usize>) -> String {
        let mut out = String::new();
        // A line counts while the range touches its text or its line ending.
        let first = self.lines.partition_point(|l| l.source_end() < range.start);
        let last = self.lines.partition_point(|l| l.source_start() < range.end);
        for index in first..last.max(first) {
            let line = self.lines[index];
            let line_start = line.source_start();
            let line_end = line.source_end();
            let next_start = self
                .lines
                .get(index + 1)
                .map(|next| next.source_start())
                .unwrap_or(content.len());
            let clip_end = range.end.min(line_end);
            let clip = range.start.max(line_start).min(clip_end)..clip_end;
            let ending = &content
                [range.start.clamp(line_end, next_start)..range.end.clamp(line_end, next_start)];
            match line.kind() {
                LineKind::CodeFence { .. }
                | LineKind::HorizontalRule
                | LineKind::SetextUnderline => continue,
                LineKind::TableRow { .. } | LineKind::TableDelimiter => {
                    out.push_str(&content[clip]);
                }
                kind => {
                    if let LineKind::ListItem {
                        ordered,
                        number,
                        task,
                        indent_cols,
                        ..
                    } = kind
                    {
                        if clip.start <= line.prefix_end() {
                            out.push_str(&" ".repeat(indent_cols as usize));
                            match (task, ordered) {
                                (Some(true), _) => out.push_str("☑ "),
                                (Some(false), _) => out.push_str("☐ "),
                                (None, true) => out.push_str(&format!("{number}. ")),
                                (None, false) => out.push_str("• "),
                            }
                        }
                    }
                    let resolved = self.resolve_line(index, content);
                    let mut cursor = clip.start;
                    let mut scratch = [LineRange::new(0, 0); 1];
                    let hidden_slice = resolved.hidden_ranges_slice(&mut scratch);
                    let subs = resolved.substitutions();
                    let mut hi = 0usize;
                    let mut si = 0usize;
                    while hi < hidden_slice.len() || si < subs.len() {
                        let next_h = hidden_slice.get(hi).map(|h| h.to_abs(line_start));
                        let next_s = subs
                            .get(si)
                            .map(|s| (s.range.to_abs(line_start), s.replacement.as_ref()));
                        let take_sub = match (&next_h, &next_s) {
                            (Some(h), Some((s, _))) => s.start < h.start,
                            (None, Some(_)) => true,
                            _ => false,
                        };
                        if take_sub {
                            let (sub_range, repl) = next_s.unwrap();
                            si += 1;
                            if sub_range.end <= cursor
                                || sub_range.start >= clip.end
                                || sub_range.start < clip.start
                                || sub_range.end > clip.end
                            {
                                continue;
                            }
                            if sub_range.start > cursor {
                                out.push_str(&content[cursor..sub_range.start]);
                            }
                            out.push_str(repl);
                            cursor = cursor.max(sub_range.end);
                        } else {
                            let hidden = next_h.unwrap();
                            hi += 1;
                            if hidden.end <= cursor || hidden.start >= clip.end {
                                continue;
                            }
                            if hidden.start > cursor {
                                out.push_str(&content[cursor..hidden.start]);
                            }
                            cursor = cursor.max(hidden.end);
                        }
                    }
                    if cursor < clip.end {
                        out.push_str(&content[cursor..clip.end]);
                    }
                }
            }
            out.push_str(ending);
        }
        out
    }
}

pub(super) fn pack_hidden_ranges(
    prefix_len: u32,
    merged_hidden: &[LineRange],
) -> (bool, Box<[LineRange]>) {
    if prefix_len > 0
        && merged_hidden.len() == 1
        && merged_hidden[0].start == 0
        && merged_hidden[0].end == prefix_len
    {
        (true, Box::default())
    } else {
        (false, merged_hidden.into())
    }
}

pub(super) fn merge_line_ranges_into(
    ranges: &mut Vec<std::ops::Range<usize>>,
    out: &mut Vec<LineRange>,
) {
    ranges.retain(|r| r.end > r.start);
    ranges.sort_by_key(|r| (r.start, r.end));
    out.clear();
    for r in ranges.drain(..) {
        let lr = LineRange::from_rel(r);
        if let Some(last) = out.last_mut() {
            if lr.start <= last.end {
                last.end = last.end.max(lr.end);
                continue;
            }
        }
        out.push(lr);
    }
}

fn merge_ranges(mut ranges: Vec<std::ops::Range<usize>>) -> Vec<std::ops::Range<usize>> {
    ranges.retain(|r| r.end > r.start);
    ranges.sort_by_key(|r| (r.start, r.end));
    let mut merged: Vec<std::ops::Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(last) = merged.last_mut() {
            if r.start <= last.end {
                last.end = last.end.max(r.end);
                continue;
            }
        }
        merged.push(r);
    }
    merged
}

fn merge_ranges_into(src: &mut Vec<std::ops::Range<usize>>, out: &mut Vec<std::ops::Range<usize>>) {
    src.retain(|r| r.end > r.start);
    src.sort_by_key(|r| (r.start, r.end));
    out.clear();
    for r in src.drain(..) {
        if let Some(last) = out.last_mut() {
            if r.start <= last.end {
                last.end = last.end.max(r.end);
                continue;
            }
        }
        out.push(r);
    }
}

fn skip_link_destination(bytes: &[u8], open_paren: usize) -> Option<usize> {
    let len = bytes.len();
    let mut j = open_paren + 1;
    while j < len && bytes[j].is_ascii_whitespace() {
        j += 1;
    }
    if bytes.get(j) == Some(&b'<') {
        j += 1;
        while j < len {
            match bytes[j] {
                b'\\' if j + 1 < len => j += 2,
                b'>' => {
                    j += 1;
                    break;
                }
                b'<' | b'\n' | b'\r' => return None,
                _ => j += 1,
            }
        }
    }
    let mut depth = 1usize;
    let mut quote: Option<u8> = None;
    while j < len && depth > 0 {
        let b = bytes[j];
        if b == b'\\' && j + 1 < len {
            j += 2;
            continue;
        }
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            j += 1;
            continue;
        }
        match b {
            b'(' => {
                depth += 1;
                j += 1;
            }
            b')' => {
                depth -= 1;
                j += 1;
            }
            b'"' | b'\'' => {
                quote = Some(b);
                j += 1;
            }
            _ => j += 1,
        }
    }
    (depth == 0).then_some(j)
}

fn skip_autolink(bytes: &[u8], lt: usize) -> Option<usize> {
    let mut j = lt + 1;
    let mut has_scheme_or_at = false;
    while j < bytes.len() {
        match bytes[j] {
            b'>' => return has_scheme_or_at.then_some(j + 1),
            b'<' | b' ' | b'\t' | b'\n' | b'\r' => return None,
            b':' | b'@' => {
                has_scheme_or_at = true;
                j += 1;
            }
            _ => j += 1,
        }
    }
    None
}

fn paren_match_table(bytes: &[u8], from: usize) -> Vec<usize> {
    let mut matches = vec![0usize; bytes.len() - from];
    let mut stack: Vec<usize> = Vec::new();
    let mut i = from;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'(' => {
                stack.push(i);
                i += 1;
            }
            b')' => {
                if let Some(open) = stack.pop() {
                    matches[open - from] = i + 1;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    matches
}

pub(crate) fn prepare_for_pulldown(input: &str) -> std::borrow::Cow<'_, str> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    if memchr::memchr3(b'*', b'~', b'_', bytes).is_none() {
        return std::borrow::Cow::Borrowed(input);
    }
    let mut modified = None;
    let mut failed_tick_widths: u64 = 0;
    let mut failed_wide_ticks: Vec<usize> = Vec::new();
    let mut no_close_paren = false;
    let mut paren_matches: Option<(usize, Vec<usize>)> = None;

    let is_delim = |b: u8| b == b'*' || b == b'~' || b == b'_' || b == b'`';

    let mut i = 0;
    while i < len {
        if bytes[i] == b'\\' && i + 1 < len {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            let open = i;
            while i < len && bytes[i] == b'`' {
                i += 1;
            }
            let width = i - open;
            let already_failed = if width < 64 {
                (failed_tick_widths & (1u64 << width)) != 0
            } else {
                failed_wide_ticks.contains(&width)
            };
            if already_failed {
                continue;
            }
            let mut cursor = i;
            let mut closed_at = None;
            while let Some(rel) = memchr::memchr(b'`', &bytes[cursor..]) {
                let close = cursor + rel;
                cursor = close;
                while cursor < len && bytes[cursor] == b'`' {
                    cursor += 1;
                }
                if cursor - close == width {
                    closed_at = Some(cursor);
                    break;
                }
            }
            if let Some(end) = closed_at {
                i = end;
            } else if width < 64 {
                failed_tick_widths |= 1u64 << width;
            } else {
                failed_wide_ticks.push(width);
            }
            continue;
        }
        if bytes[i] == b']' && bytes.get(i + 1) == Some(&b'(') {
            if !no_close_paren {
                let table_end = paren_matches
                    .as_ref()
                    .and_then(|(base, table)| table.get(i + 1 - *base).copied())
                    .unwrap_or(0);
                if paren_matches.is_none() || table_end > 0 {
                    if let Some(after) = skip_link_destination(bytes, i + 1) {
                        i = after;
                        continue;
                    }
                }
                if table_end > 0 {
                    i = table_end;
                    continue;
                }
                if paren_matches.is_none() {
                    if memchr::memchr(b')', &bytes[i + 2..]).is_none() {
                        no_close_paren = true;
                    } else {
                        paren_matches = Some((i + 1, paren_match_table(bytes, i + 1)));
                    }
                }
            }
            i += 2;
            continue;
        }
        if bytes[i] == b'<' {
            if let Some(after) = skip_autolink(bytes, i) {
                i = after;
                continue;
            }
        }
        if bytes[i] == b'~' || bytes[i] == b'*' || bytes[i] == b'_' {
            let delim_byte = bytes[i];
            let start = i;
            while i < len && bytes[i] == delim_byte {
                i += 1;
            }
            let end = i;
            if delim_byte == b'~' && end - start < 2 {
                continue;
            }

            // Check opening delimiter preceded by alphanumeric and followed by code backtick (e.g. `a**`hi`**` or `a*`hi`*`)
            if start > 0 && end < len {
                let prev_ch = input[..start].chars().next_back().unwrap();
                let next_b = bytes[end];
                if prev_ch.is_alphanumeric() && next_b == b'`' {
                    let prev_len = prev_ch.len_utf8();
                    let buf = modified.get_or_insert_with(|| input.as_bytes().to_vec());
                    for b in &mut buf[start - prev_len..start] {
                        *b = b'.';
                    }
                }
            }

            // Check closing delimiter preceded by inner delimiter and followed by alphanumeric (e.g. `hi*~~y` or `hi`**y`)
            if start > 0 && end < len {
                let prev_b = bytes[start - 1];
                if is_delim(prev_b) {
                    let mut p = start;
                    while p > 0 && is_delim(bytes[p - 1]) {
                        p -= 1;
                    }
                    if p > 0 {
                        let prev_ch = input[..p].chars().next_back().unwrap();
                        let next_ch = input[end..].chars().next().unwrap();
                        if prev_ch.is_alphanumeric() && next_ch.is_alphanumeric() {
                            let ch_len = next_ch.len_utf8();
                            let buf = modified.get_or_insert_with(|| input.as_bytes().to_vec());
                            for b in &mut buf[end..end + ch_len] {
                                *b = b'.';
                            }
                        }
                    }
                }
            }
        } else {
            i += 1;
        }
    }

    match modified {
        Some(buf) => std::borrow::Cow::Owned(String::from_utf8(buf).unwrap()),
        None => std::borrow::Cow::Borrowed(input),
    }
}

struct InlineLink {
    start: usize,
    end: usize,
    inner_end: usize,
    url: Arc<str>,
    is_reference: bool,
}

#[derive(Default)]
pub(super) struct InlineScratch {
    pub(super) raw_hidden: Vec<std::ops::Range<usize>>,
    pub(super) inline_pairs: Vec<InlinePair>,
    pub(super) styled_segments: Vec<RawStyledSegment>,
    pub(super) substitutions: Vec<LineSubstitution>,
    pub(super) merged_hidden: Vec<LineRange>,
    table_hidden: Vec<std::ops::Range<usize>>,
    table_pairs: Vec<InlinePair>,
    table_segments: Vec<RawStyledSegment>,
    table_substitutions: Vec<LineSubstitution>,
    blocked_ranges: Vec<std::ops::Range<usize>>,
    bold_stack: Vec<usize>,
    italic_stack: Vec<usize>,
    strike_stack: Vec<Option<usize>>,
    underline_stack: Vec<usize>,
    link_stack: Vec<InlineLink>,
    image_stack: Vec<std::ops::Range<usize>>,
    escapes: Vec<usize>,
    rebuilt: Vec<RawStyledSegment>,
    code_inner_tmp: Vec<std::ops::Range<usize>>,
    code_inner: Vec<std::ops::Range<usize>>,
    /// Source ranges of formulas found on the line being parsed.
    math_spans: Vec<std::ops::Range<usize>>,
    prefixed_buf: String,
}

impl InlineScratch {
    fn clear_inline(&mut self) {
        self.raw_hidden.clear();
        self.inline_pairs.clear();
        self.styled_segments.clear();
        self.substitutions.clear();
        self.blocked_ranges.clear();
        self.bold_stack.clear();
        self.italic_stack.clear();
        self.strike_stack.clear();
        self.underline_stack.clear();
        self.link_stack.clear();
        self.image_stack.clear();
        self.escapes.clear();
        self.rebuilt.clear();
        self.code_inner_tmp.clear();
        self.code_inner.clear();
        self.math_spans.clear();
    }

    fn clear_table(&mut self) {
        self.table_hidden.clear();
        self.table_pairs.clear();
        self.table_segments.clear();
        self.table_substitutions.clear();
    }
}

#[cfg(test)]
pub(super) fn parse_inline_syntax(
    input: &str,
    base: usize,
    ref_index: &RefIndex,
    scratch: &mut InlineScratch,
) {
    parse_inline_syntax_inner(input, base, false, false, ref_index, scratch)
}

fn parse_inline_syntax_line(
    input: &str,
    base: usize,
    allow_hard_break: bool,
    ref_index: &RefIndex,
    scratch: &mut InlineScratch,
) {
    parse_inline_syntax_inner(input, base, false, allow_hard_break, ref_index, scratch)
}

fn parse_inline_syntax_cell(
    input: &str,
    base: usize,
    ref_index: &RefIndex,
    scratch: &mut InlineScratch,
) {
    parse_inline_syntax_inner(input, base, true, false, ref_index, scratch)
}

fn parse_inline_syntax_inner(
    input: &str,
    base: usize,
    in_table_cell: bool,
    allow_hard_break: bool,
    ref_index: &RefIndex,
    scratch: &mut InlineScratch,
) {
    scratch.clear_inline();
    if input.is_empty() {
        return;
    }
    // Block structure is decided before this point, so leading indentation
    // is only text. Pulldown would read four columns of it as indented code
    // and drop every inline format (`    <u>x</u>`, a lazy continuation line).
    let body = input.trim_start_matches([' ', '\t']);
    if body.len() < input.len() {
        let lead = input.len() - body.len();
        return parse_inline_syntax_inner(
            body,
            base + lead,
            in_table_cell,
            allow_hard_break,
            ref_index,
            scratch,
        );
    }
    if is_plain_inline(input) {
        return;
    }
    parse_inline_with_pulldown(
        input,
        base,
        in_table_cell,
        allow_hard_break,
        ref_index,
        scratch,
    )
}

/// Byte classification for fast inline-syntax pre-check:
/// 0 = plain byte, 1 = immediate trigger (`*`, `_`, `` ` ``, `[`, `<`, `\`, `$`),
/// 2 = `=`, 3 = `~`, 4 = `&`, 5 = `;`, 6 = `]` (cross-line link closer).
const INLINE_BYTE_CLASS: [u8; 256] = {
    let mut table = [0u8; 256];
    table[b'*' as usize] = 1;
    table[b'_' as usize] = 1;
    table[b'`' as usize] = 1;
    table[b'[' as usize] = 1;
    table[b'<' as usize] = 1;
    table[b'\\' as usize] = 1;
    table[b'$' as usize] = 1;
    table[b'=' as usize] = 2;
    table[b'~' as usize] = 3;
    table[b'&' as usize] = 4;
    table[b';' as usize] = 5;
    table[b']' as usize] = 6;
    table
};

/// Text pulldown-cmark and the highlight pass would return as one unstyled run:
/// no byte that can open inline syntax (`*`, `_`, `` ` ``, `[`, `<`, `\`),
/// no `~~` strikethrough delimiter, no `==` highlight delimiter, and no
/// `&...;` HTML entity candidate.
#[inline]
pub(crate) fn is_plain_inline(input: &str) -> bool {
    let bytes = input.as_bytes();
    let mut prev_eq = false;
    let mut prev_tilde = false;
    let mut saw_amp = false;
    let mut i = 0usize;
    while i < bytes.len() {
        if i + 8 <= bytes.len() {
            let or = INLINE_BYTE_CLASS[bytes[i] as usize]
                | INLINE_BYTE_CLASS[bytes[i + 1] as usize]
                | INLINE_BYTE_CLASS[bytes[i + 2] as usize]
                | INLINE_BYTE_CLASS[bytes[i + 3] as usize]
                | INLINE_BYTE_CLASS[bytes[i + 4] as usize]
                | INLINE_BYTE_CLASS[bytes[i + 5] as usize]
                | INLINE_BYTE_CLASS[bytes[i + 6] as usize]
                | INLINE_BYTE_CLASS[bytes[i + 7] as usize];
            if or == 0 {
                prev_eq = false;
                prev_tilde = false;
                i += 8;
                continue;
            }
        }
        let cls = INLINE_BYTE_CLASS[bytes[i] as usize];
        i += 1;
        if cls == 0 || cls == 6 {
            prev_eq = false;
            prev_tilde = false;
            continue;
        }
        match cls {
            1 => return false,
            2 => {
                if prev_eq {
                    return false;
                }
                prev_eq = true;
                prev_tilde = false;
            }
            3 => {
                if prev_tilde {
                    return false;
                }
                prev_tilde = true;
                prev_eq = false;
            }
            4 => {
                saw_amp = true;
                prev_eq = false;
                prev_tilde = false;
            }
            5 => {
                if saw_amp {
                    return false;
                }
                prev_eq = false;
                prev_tilde = false;
            }
            _ => unreachable!(),
        }
    }
    true
}

/// True when `input` contains any inline syntax trigger or cross-line link
/// closer (`]`) so the line may need lazy single-line or multi-line resolution.
#[inline]
fn has_inline_or_multiline_triggers(input: &str) -> bool {
    let bytes = input.as_bytes();
    let mut prev_eq = false;
    let mut prev_tilde = false;
    let mut saw_amp = false;
    let mut i = 0usize;
    while i < bytes.len() {
        if i + 8 <= bytes.len() {
            let or = INLINE_BYTE_CLASS[bytes[i] as usize]
                | INLINE_BYTE_CLASS[bytes[i + 1] as usize]
                | INLINE_BYTE_CLASS[bytes[i + 2] as usize]
                | INLINE_BYTE_CLASS[bytes[i + 3] as usize]
                | INLINE_BYTE_CLASS[bytes[i + 4] as usize]
                | INLINE_BYTE_CLASS[bytes[i + 5] as usize]
                | INLINE_BYTE_CLASS[bytes[i + 6] as usize]
                | INLINE_BYTE_CLASS[bytes[i + 7] as usize];
            if or == 0 {
                prev_eq = false;
                prev_tilde = false;
                i += 8;
                continue;
            }
        }
        let cls = INLINE_BYTE_CLASS[bytes[i] as usize];
        i += 1;
        if cls == 0 {
            prev_eq = false;
            prev_tilde = false;
            continue;
        }
        match cls {
            1 | 6 => return true,
            2 => {
                if prev_eq {
                    return true;
                }
                prev_eq = true;
                prev_tilde = false;
            }
            3 => {
                if prev_tilde {
                    return true;
                }
                prev_tilde = true;
                prev_eq = false;
            }
            4 => {
                saw_amp = true;
                prev_eq = false;
                prev_tilde = false;
            }
            5 => {
                if saw_amp {
                    return true;
                }
                prev_eq = false;
                prev_tilde = false;
            }
            _ => unreachable!(),
        }
    }
    false
}

/// Pulldown's collapsed reference range ends at the label's closing bracket.
fn link_end(input: &str, label_end: usize, link_type: pulldown_cmark::LinkType) -> usize {
    use pulldown_cmark::LinkType::{Collapsed, CollapsedUnknown};
    if matches!(link_type, Collapsed | CollapsedUnknown) && input[label_end..].starts_with("[]") {
        label_end + 2
    } else {
        label_end
    }
}

pub(super) fn parse_inline_with_pulldown(
    input: &str,
    base: usize,
    in_table_cell: bool,
    allow_hard_break: bool,
    ref_index: &RefIndex,
    scratch: &mut InlineScratch,
) {
    let prepared = prepare_for_pulldown(input);
    let (parse_input, offset_shift) = if in_table_cell {
        scratch.prefixed_buf.clear();
        scratch.prefixed_buf.push_str("x ");
        scratch.prefixed_buf.push_str(&prepared);
        (scratch.prefixed_buf.as_str(), 2usize)
    } else {
        (prepared.as_ref(), 0usize)
    };
    let mut options = pulldown_cmark::Options::empty();
    options.insert(pulldown_cmark::Options::ENABLE_STRIKETHROUGH);
    options.insert(pulldown_cmark::Options::ENABLE_MATH);
    // Use the same bracket precedence as export while borrowing the document's
    // reference definitions. A link inside a label takes precedence over an
    // enclosing reference, and brackets in HTML or code are treated atomically.
    let resolve_ref = |link: pulldown_cmark::BrokenLink<'_>| {
        // Leave definitions and an inline destination being typed in source form.
        if link.link_type == pulldown_cmark::LinkType::Shortcut
            && parse_input.as_bytes().get(link.span.start) == Some(&b'[')
            && matches!(parse_input.as_bytes().get(link.span.end), Some(b':' | b'('))
        {
            return None;
        }
        let url = ref_index.link(link.reference.as_ref())?;
        Some((pulldown_cmark::CowStr::Borrowed(url.as_ref()), "".into()))
    };
    let parser = pulldown_cmark::Parser::new_with_broken_link_callback(
        parse_input,
        options,
        (!ref_index.links.is_empty()).then_some(resolve_ref),
    )
    .into_offset_iter();

    let raw_hidden = &mut scratch.raw_hidden;
    let inline_pairs = &mut scratch.inline_pairs;
    let styled_segments = &mut scratch.styled_segments;
    let substitutions = &mut scratch.substitutions;
    let blocked_ranges = &mut scratch.blocked_ranges;
    let bold_stack = &mut scratch.bold_stack;
    let italic_stack = &mut scratch.italic_stack;
    let strike_stack = &mut scratch.strike_stack;
    let underline_stack = &mut scratch.underline_stack;
    let link_stack = &mut scratch.link_stack;
    let image_stack = &mut scratch.image_stack;

    for (event, raw_range) in parser {
        if raw_range.end <= offset_shift {
            continue;
        }
        let range = (raw_range.start.max(offset_shift) - offset_shift)
            ..(raw_range.end.max(offset_shift) - offset_shift);
        let abs_start = base + range.start;
        let abs_end = base + range.end;
        match event {
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Image { link_type, .. }) => {
                image_stack.push(abs_start..base + link_end(input, range.end, link_type));
            }
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::Image) => {
                if let Some(image) = image_stack.pop() {
                    let abs_end = image.end;
                    let open_start = image.start;
                    blocked_ranges.push(image);
                    if image_stack.is_empty() {
                        if let Some(last_link) = link_stack.last_mut() {
                            last_link.inner_end = last_link.inner_end.max(abs_end);
                        }
                        if !link_stack.is_empty() && abs_end > open_start {
                            styled_segments.push(RawStyledSegment {
                                source: open_start..abs_end,
                                bold: !bold_stack.is_empty(),
                                italic: !italic_stack.is_empty(),
                                underline: !underline_stack.is_empty(),
                                strike: strike_stack.iter().any(Option::is_some),
                                highlight: false,
                                code: false,
                                math: false,
                                link_url: link_stack.last().map(|link| Arc::clone(&link.url)),
                            });
                        }
                    }
                }
            }
            _ if !image_stack.is_empty() => {}
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Strong) => {
                bold_stack.push(abs_start);
            }
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::Strong) => {
                if let Some(last_link) = link_stack.last_mut() {
                    last_link.inner_end = last_link.inner_end.max(abs_end);
                }
                if let Some(open_start) = bold_stack.pop() {
                    let delim_len = 2.min((abs_end.saturating_sub(open_start)) / 2);
                    if delim_len > 0 {
                        let open_d = open_start..(open_start + delim_len);
                        let close_d = (abs_end - delim_len)..abs_end;
                        let inner = open_d.end..close_d.start;
                        raw_hidden.push(open_d.clone());
                        raw_hidden.push(close_d.clone());
                        inline_pairs.push(InlinePair::new(
                            InlineTagKind::Bold,
                            open_d,
                            inner,
                            close_d,
                        ));
                    }
                }
            }
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Emphasis) => {
                italic_stack.push(abs_start);
            }
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::Emphasis) => {
                if let Some(last_link) = link_stack.last_mut() {
                    last_link.inner_end = last_link.inner_end.max(abs_end);
                }
                if let Some(open_start) = italic_stack.pop() {
                    let delim_len = 1.min((abs_end.saturating_sub(open_start)) / 2);
                    if delim_len > 0 {
                        let open_d = open_start..(open_start + delim_len);
                        let close_d = (abs_end - delim_len)..abs_end;
                        let inner = open_d.end..close_d.start;
                        raw_hidden.push(open_d.clone());
                        raw_hidden.push(close_d.clone());
                        inline_pairs.push(InlinePair::new(
                            InlineTagKind::Italic,
                            open_d,
                            inner,
                            close_d,
                        ));
                    }
                }
            }
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Strikethrough) => {
                if is_double_tilde_strike(input, &range) {
                    strike_stack.push(Some(abs_start));
                } else {
                    strike_stack.push(None);
                    let tilde_end = (abs_start + 1).min(abs_end);
                    if let Some(last_link) = link_stack.last_mut() {
                        last_link.inner_end = last_link.inner_end.max(tilde_end);
                    }
                    if tilde_end > abs_start {
                        styled_segments.push(RawStyledSegment {
                            source: abs_start..tilde_end,
                            bold: !bold_stack.is_empty(),
                            italic: !italic_stack.is_empty(),
                            underline: !underline_stack.is_empty(),
                            strike: strike_stack.iter().any(Option::is_some),
                            highlight: false,
                            code: false,
                            math: false,
                            link_url: link_stack.last().map(|link| Arc::clone(&link.url)),
                        });
                    }
                }
            }
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::Strikethrough) => {
                if let Some(last_link) = link_stack.last_mut() {
                    last_link.inner_end = last_link.inner_end.max(abs_end);
                }
                match strike_stack.pop() {
                    Some(Some(open_start)) => {
                        let slice_len = abs_end.saturating_sub(open_start);
                        let delim_len = 2.min(slice_len / 2);
                        if delim_len > 0 {
                            let open_d = open_start..(open_start + delim_len);
                            let close_d = (abs_end - delim_len)..abs_end;
                            let inner = open_d.end..close_d.start;
                            raw_hidden.push(open_d.clone());
                            raw_hidden.push(close_d.clone());
                            inline_pairs.push(InlinePair::new(
                                InlineTagKind::Strike,
                                open_d,
                                inner,
                                close_d,
                            ));
                        }
                    }
                    Some(None) => {
                        let tilde_start = abs_end.saturating_sub(1).max(abs_start);
                        if abs_end > tilde_start {
                            styled_segments.push(RawStyledSegment {
                                source: tilde_start..abs_end,
                                bold: !bold_stack.is_empty(),
                                italic: !italic_stack.is_empty(),
                                underline: !underline_stack.is_empty(),
                                strike: strike_stack.iter().any(Option::is_some),
                                highlight: false,
                                code: false,
                                math: false,
                                link_url: link_stack.last().map(|link| Arc::clone(&link.url)),
                            });
                        }
                    }
                    None => {}
                }
            }
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Link {
                link_type,
                dest_url,
                id,
                ..
            }) => {
                use pulldown_cmark::LinkType::*;
                let from_callback = matches!(
                    link_type,
                    ReferenceUnknown | CollapsedUnknown | ShortcutUnknown
                );
                let url = if from_callback {
                    ref_index
                        .link(id.as_ref())
                        .cloned()
                        .unwrap_or_else(|| Arc::from(dest_url.as_ref()))
                } else {
                    Arc::from(dest_url.as_ref())
                };
                link_stack.push(InlineLink {
                    start: abs_start,
                    end: base + link_end(input, range.end, link_type),
                    inner_end: abs_start + 1,
                    url,
                    is_reference: from_callback
                        || matches!(link_type, Reference | Collapsed | Shortcut),
                });
            }
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::Link) => {
                if let Some(link) = link_stack.pop() {
                    let open_d = link.start..(link.start + 1).min(link.end);
                    let close_start = link.inner_end.clamp(open_d.end, link.end);
                    let close_d = close_start..link.end;
                    let inner = open_d.end..close_d.start;
                    raw_hidden.push(open_d.clone());
                    raw_hidden.push(close_d.clone());
                    inline_pairs.push(InlinePair::new(InlineTagKind::Link, open_d, inner, close_d));
                }
            }
            pulldown_cmark::Event::InlineHtml(h) | pulldown_cmark::Event::Html(h) => {
                blocked_ranges.push(abs_start..abs_end);
                let underline_open = h.eq_ignore_ascii_case("<u>");
                let underline_close = h.eq_ignore_ascii_case("</u>");
                if let Some(last_link) = link_stack.last_mut() {
                    last_link.inner_end = last_link.inner_end.max(abs_end);
                    if last_link.is_reference && !underline_open && !underline_close {
                        styled_segments.push(RawStyledSegment {
                            source: abs_start..abs_end,
                            bold: false,
                            italic: false,
                            underline: false,
                            strike: false,
                            highlight: false,
                            code: false,
                            math: false,
                            link_url: Some(Arc::clone(&last_link.url)),
                        });
                    }
                }
                if underline_open {
                    underline_stack.push(abs_start);
                } else if underline_close {
                    if let Some(open_start) = underline_stack.pop() {
                        let open_d = open_start..(open_start + 3).min(abs_start);
                        let close_d = abs_start..abs_end;
                        let inner = open_d.end..close_d.start;
                        raw_hidden.push(open_d.clone());
                        raw_hidden.push(close_d.clone());
                        inline_pairs.push(InlinePair::new(
                            InlineTagKind::Underline,
                            open_d,
                            inner,
                            close_d,
                        ));
                    }
                }
            }
            pulldown_cmark::Event::Code(_c) => {
                if let Some(last_link) = link_stack.last_mut() {
                    last_link.inner_end = last_link.inner_end.max(abs_end);
                }
                let raw_slice = &input[range.start..range.end];
                let ticks = raw_slice.bytes().take_while(|&b| b == b'`').count();
                let raw_inner_start = (range.start + ticks).min(range.end);
                let raw_inner_end = range.end.saturating_sub(ticks).max(raw_inner_start);
                let pad = usize::from(code_span_has_padding(
                    &input[raw_inner_start..raw_inner_end],
                ));
                let open_d = abs_start..(abs_start + ticks + pad).min(abs_end);
                let close_d = abs_end.saturating_sub(ticks + pad).max(open_d.end)..abs_end;
                let inner = open_d.end..close_d.start;
                raw_hidden.push(open_d.clone());
                raw_hidden.push(close_d.clone());
                inline_pairs.push(InlinePair::new(
                    InlineTagKind::Code,
                    open_d,
                    inner.clone(),
                    close_d,
                ));
                if inner.end > inner.start {
                    styled_segments.push(RawStyledSegment {
                        source: inner,
                        bold: !bold_stack.is_empty(),
                        italic: !italic_stack.is_empty(),
                        underline: !underline_stack.is_empty(),
                        strike: strike_stack.iter().any(Option::is_some),
                        highlight: false,
                        code: true,
                        math: false,
                        link_url: link_stack.last().map(|link| Arc::clone(&link.url)),
                    });
                }
            }
            pulldown_cmark::Event::Text(t) => {
                if let Some(last_link) = link_stack.last_mut() {
                    last_link.inner_end = last_link.inner_end.max(abs_end);
                }
                if abs_end > abs_start {
                    if let Some(raw_slice) = input.get(range.start..range.end) {
                        // An event that starts in the `x ` put before a table
                        // cell is longer than its slice without being an entity.
                        if raw_range.start >= offset_shift
                            && raw_slice.len() >= 4
                            && raw_slice.starts_with('&')
                            && raw_slice.ends_with(';')
                            && t.as_ref() != raw_slice
                            && !t.is_empty()
                            && !t.contains(['\n', '\r'])
                        {
                            substitutions.push(LineSubstitution {
                                range: LineRange::from_rel(abs_start..abs_end),
                                replacement: t.as_ref().into(),
                            });
                        }
                    }
                    styled_segments.push(RawStyledSegment {
                        source: abs_start..abs_end,
                        bold: !bold_stack.is_empty(),
                        italic: !italic_stack.is_empty(),
                        underline: !underline_stack.is_empty(),
                        strike: strike_stack.iter().any(Option::is_some),
                        highlight: false,
                        code: false,
                        math: false,
                        link_url: link_stack.last().map(|link| Arc::clone(&link.url)),
                    });
                }
            }
            math @ (pulldown_cmark::Event::InlineMath(_)
            | pulldown_cmark::Event::DisplayMath(_)) => {
                if let Some(last_link) = link_stack.last_mut() {
                    last_link.inner_end = last_link.inner_end.max(abs_end);
                }
                // `$5 and $10` style text: a closing `$` right before a digit
                // doesn't close a formula, so the pair stays plain text.
                let rejected = matches!(math, pulldown_cmark::Event::InlineMath(_))
                    && !crate::markdown::math::closes_inline_math(input.as_bytes().get(range.end));
                // A formula keeps its source visible (the editor draws it over
                // a gap once rendered), so nothing inside it is markup: no
                // emphasis from `_`, no hidden escape backslashes. A formula
                // that runs over a line break stays plain text.
                let one_line = input
                    .get(range.start..range.end)
                    .is_some_and(|raw| !raw.contains(['\n', '\r']));
                if (rejected || !one_line) && abs_end > abs_start {
                    // Plain text, but still inside any enclosing bold, italic,
                    // strike, underline or link, like a `Text` event.
                    styled_segments.push(RawStyledSegment {
                        source: abs_start..abs_end,
                        bold: !bold_stack.is_empty(),
                        italic: !italic_stack.is_empty(),
                        underline: !underline_stack.is_empty(),
                        strike: strike_stack.iter().any(Option::is_some),
                        highlight: false,
                        code: false,
                        math: false,
                        link_url: link_stack.last().map(|link| Arc::clone(&link.url)),
                    });
                    continue;
                }
                if abs_end > abs_start {
                    blocked_ranges.push(abs_start..abs_end);
                    scratch.math_spans.push(abs_start..abs_end);
                    styled_segments.push(RawStyledSegment {
                        source: abs_start..abs_end,
                        bold: false,
                        italic: false,
                        underline: false,
                        strike: false,
                        highlight: false,
                        code: false,
                        math: true,
                        link_url: link_stack.last().map(|link| Arc::clone(&link.url)),
                    });
                }
            }
            pulldown_cmark::Event::SoftBreak | pulldown_cmark::Event::HardBreak => {
                if let Some(last_link) = link_stack.last_mut() {
                    last_link.inner_end = last_link.inner_end.max(abs_end);
                }
            }
            _ => {}
        }
    }

    if let Some(&first_unclosed) = underline_stack.first() {
        for seg in styled_segments.iter_mut() {
            if seg.source.start >= first_unclosed {
                seg.underline = false;
            }
        }
    }

    if inline_pairs.len() > 1 {
        normalize_shared_run_pairs(inline_pairs, input, base);
    }
    let synthesized = synthesize_flanking_pairs(
        input,
        base,
        blocked_ranges,
        raw_hidden,
        inline_pairs,
        styled_segments,
    );
    if synthesized && inline_pairs.len() > 1 {
        normalize_shared_run_pairs(inline_pairs, input, base);
    }
    apply_footnote_references(
        input,
        base,
        ref_index,
        blocked_ranges,
        raw_hidden,
        inline_pairs,
        styled_segments,
    );

    // Backslash escapes: the parser consumes `\X` (X an ASCII punctuation
    // character) and shows only `X`, so the backslash is hidden in the
    // WYSIWYG display with the offset map carrying the caret across it.
    // Backslashes inside code spans stay visible, except `\|` inside GFM table
    // cells which unescapes to `|`.
    let bytes = input.as_bytes();
    if memchr::memchr(b'\\', bytes).is_some() {
        scratch.code_inner_tmp.extend(
            inline_pairs
                .iter()
                .filter(|p| p.kind == InlineTagKind::Code)
                .map(|p| p.inner.clone())
                .chain(scratch.math_spans.iter().cloned()),
        );
        merge_ranges_into(&mut scratch.code_inner_tmp, &mut scratch.code_inner);
        let code_inner = &scratch.code_inner;
        let escapes = &mut scratch.escapes;
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
                let abs = base + i;
                let in_code = index_in_ranges(code_inner, abs);
                if !in_code || (in_table_cell && bytes[i + 1] == b'|') {
                    raw_hidden.push(abs..abs + 1);
                    escapes.push(abs);
                }
                i += 2;
            } else if allow_hard_break
                && !in_table_cell
                && bytes[i] == b'\\'
                && i + 1 == bytes.len()
            {
                let abs = base + i;
                if !index_in_ranges(code_inner, abs) {
                    raw_hidden.push(abs..abs + 1);
                    escapes.push(abs);
                }
                i += 1;
            } else {
                i += 1;
            }
        }
        if !escapes.is_empty() {
            // The text segment covering an escape keeps the escaped character
            // only; the backslash is cut out of it.
            let rebuilt = &mut scratch.rebuilt;
            rebuilt.clear();
            for s in styled_segments.drain(..) {
                let first = escapes.partition_point(|&e| e < s.source.start);
                let inside = &escapes[first..];
                let count = inside.partition_point(|&e| e < s.source.end);
                if count == 0 {
                    rebuilt.push(s);
                    continue;
                }
                let mut cursor = s.source.start;
                for &e in &inside[..count] {
                    if e > cursor {
                        rebuilt.push(RawStyledSegment {
                            source: cursor..e,
                            ..s.clone()
                        });
                    }
                    cursor = e + 1;
                }
                if s.source.end > cursor {
                    rebuilt.push(RawStyledSegment {
                        source: cursor..s.source.end,
                        ..s
                    });
                }
            }
            std::mem::swap(styled_segments, rebuilt);
        }
    }

    finalize_pair_groups(inline_pairs);
    if styled_segments.iter().all(RawStyledSegment::is_plain) {
        styled_segments.clear();
    }
}

/// Up to this many pairs on a line, pair lookups scan the list directly:
/// for a handful of pairs that beats building an index.
const SMALL_PAIRS: usize = 16;

/// Fill `group_open_start` / `group_close_end` so stacked markers that share
/// an `inner` range (`***`, `~~**`, `<u>**`) are O(1) to look up later.
fn finalize_pair_groups(pairs: &mut [InlinePair]) {
    if pairs.len() <= SMALL_PAIRS {
        for i in 0..pairs.len() {
            let (mut open, mut close) = (pairs[i].open_delim.start, pairs[i].close_delim.end);
            if pairs[i].kind != InlineTagKind::Link {
                for p in pairs.iter() {
                    if p.kind != InlineTagKind::Link && p.inner == pairs[i].inner {
                        open = open.min(p.open_delim.start);
                        close = close.max(p.close_delim.end);
                    }
                }
            }
            pairs[i].group_open_start = open;
            pairs[i].group_close_end = close;
        }
        return;
    }
    let mut groups: crate::fxhash::FxHashMap<(usize, usize), (usize, usize)> =
        crate::fxhash::FxHashMap::with_capacity_and_hasher(
            pairs.len(),
            crate::fxhash::FxBuildHasher::default(),
        );
    for p in pairs.iter().filter(|p| p.kind != InlineTagKind::Link) {
        let group = groups
            .entry((p.inner.start, p.inner.end))
            .or_insert((p.open_delim.start, p.close_delim.end));
        group.0 = group.0.min(p.open_delim.start);
        group.1 = group.1.max(p.close_delim.end);
    }
    for p in pairs.iter_mut() {
        (p.group_open_start, p.group_close_end) = if p.kind == InlineTagKind::Link {
            (p.open_delim.start, p.close_delim.end)
        } else {
            groups[&(p.inner.start, p.inner.end)]
        };
    }
}

/// True when the delimiter byte at `pos` is backslash-escaped and therefore
/// not part of any delimiter run.
fn is_escaped_delim(input: &str, pos: usize) -> bool {
    is_escaped_at(input.as_bytes(), pos)
}

/// Fast zero-alloc check whether `run` is already covered by `extra_blocked`,
/// a `Code` span's inner range, or a parsed pair's `open_delim`/`close_delim`.
fn delim_covered_fast(
    run: &std::ops::Range<usize>,
    inline_pairs: &[InlinePair],
    extra_blocked: &[std::ops::Range<usize>],
) -> bool {
    if extra_blocked
        .iter()
        .any(|b| b.start < run.end && b.end > run.start)
    {
        return true;
    }
    for p in inline_pairs {
        if p.kind == InlineTagKind::Code && p.inner.start < run.end && p.inner.end > run.start {
            return true;
        }
        if (p.open_delim.start <= run.start && run.end <= p.open_delim.end)
            || (p.close_delim.start <= run.start && run.end <= p.close_delim.end)
        {
            return true;
        }
    }
    false
}

fn find_synth_delim(bytes: &[u8]) -> Option<usize> {
    match (
        memchr::memchr3(b'*', b'~', b'`', bytes),
        memchr::memchr2(b'=', b'_', bytes),
    ) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn is_synth_delim(byte: u8) -> bool {
    matches!(byte, b'*' | b'~' | b'`' | b'=' | b'_')
}

#[inline]
fn apply_inline_tag_kind(s: &mut RawStyledSegment, kind: InlineTagKind) {
    match kind {
        InlineTagKind::Bold => s.bold = true,
        InlineTagKind::Italic => s.italic = true,
        InlineTagKind::Underline => s.underline = true,
        InlineTagKind::Strike => s.strike = true,
        InlineTagKind::Highlight => s.highlight = true,
        InlineTagKind::Code => s.code = true,
        InlineTagKind::Link => {}
    }
}

#[inline]
fn push_merged_synth_segment(out: &mut Vec<RawStyledSegment>, s: RawStyledSegment) {
    if let Some(last) = out.last_mut() {
        if last.source.end == s.source.start
            && last.bold == s.bold
            && last.italic == s.italic
            && last.underline == s.underline
            && last.strike == s.strike
            && last.highlight == s.highlight
            && last.code == s.code
            && !last.math
            && !s.math
            && last.link_url == s.link_url
        {
            last.source.end = s.source.end;
            return;
        }
    }
    out.push(s);
}

#[inline]
fn plain_styled_with_kind(range: std::ops::Range<usize>, kind: InlineTagKind) -> RawStyledSegment {
    let mut seg = RawStyledSegment {
        source: range,
        bold: false,
        italic: false,
        underline: false,
        strike: false,
        highlight: false,
        code: false,
        math: false,
        link_url: None,
    };
    apply_inline_tag_kind(&mut seg, kind);
    seg
}

/// Apply sorted, pairwise-disjoint synthesized pairs `(p_start, inner_start,
/// inner_end, p_end, kind)` onto `styled_segments` in a single O(S + K) pass.
fn apply_disjoint_synth_pairs(
    styled_segments: &mut Vec<RawStyledSegment>,
    synth_pairs: &[(usize, usize, usize, usize, InlineTagKind)],
) {
    if !styled_segments.is_sorted_by_key(|s| s.source.start) {
        styled_segments.sort_by_key(|s| s.source.start);
    }
    let mut out = Vec::with_capacity(styled_segments.len() + synth_pairs.len() * 2);
    let mut pi = 0usize;
    let mut cur_pair_covered = false;

    for s in styled_segments.drain(..) {
        let mut s_cur = s.source.start;
        let s_end = s.source.end;
        while pi < synth_pairs.len() {
            let (p_start, inner_start, inner_end, p_end, kind) = synth_pairs[pi];
            if p_end <= s_cur {
                if !cur_pair_covered && inner_end > inner_start {
                    push_merged_synth_segment(
                        &mut out,
                        plain_styled_with_kind(inner_start..inner_end, kind),
                    );
                }
                pi += 1;
                cur_pair_covered = false;
                continue;
            }
            if p_start >= s_end {
                break;
            }
            if s_cur < p_start {
                push_merged_synth_segment(
                    &mut out,
                    RawStyledSegment {
                        source: s_cur..p_start,
                        ..s.clone()
                    },
                );
            }
            let mid_start = s_cur.max(inner_start);
            let mid_end = s_end.min(inner_end);
            if mid_end > mid_start {
                let mut mid = s.clone();
                mid.source = mid_start..mid_end;
                apply_inline_tag_kind(&mut mid, kind);
                push_merged_synth_segment(&mut out, mid);
                cur_pair_covered = true;
            }
            if s_end <= p_end {
                s_cur = s_end;
                break;
            } else {
                if !cur_pair_covered && inner_end > inner_start {
                    push_merged_synth_segment(
                        &mut out,
                        plain_styled_with_kind(inner_start..inner_end, kind),
                    );
                }
                s_cur = p_end;
                pi += 1;
                cur_pair_covered = false;
            }
        }
        if s_cur < s_end {
            push_merged_synth_segment(
                &mut out,
                RawStyledSegment {
                    source: s_cur..s_end,
                    ..s
                },
            );
        }
    }

    while pi < synth_pairs.len() {
        let (_, inner_start, inner_end, _, kind) = synth_pairs[pi];
        if !cur_pair_covered && inner_end > inner_start {
            push_merged_synth_segment(
                &mut out,
                plain_styled_with_kind(inner_start..inner_end, kind),
            );
        }
        pi += 1;
        cur_pair_covered = false;
    }

    *styled_segments = out;
}

/// Apply a single synthesized pair onto `styled_segments` when synthesized
/// pairs nest inside one another, touching only the overlapping slice.
fn apply_single_synth_pair(
    styled_segments: &mut Vec<RawStyledSegment>,
    p_start: usize,
    inner_start: usize,
    inner_end: usize,
    p_end: usize,
    kind: InlineTagKind,
) {
    if !styled_segments.is_sorted_by_key(|s| s.source.start) {
        styled_segments.sort_by_key(|s| s.source.start);
    }
    let lo = styled_segments
        .partition_point(|s| s.source.end <= p_start)
        .saturating_sub(1);
    let hi = (styled_segments.partition_point(|s| s.source.start < p_end) + 1)
        .min(styled_segments.len());
    let mut local_out = Vec::with_capacity(hi - lo + 3);
    let mut inner_covered = false;
    let mut inserted_uncovered = false;

    for s in styled_segments[lo..hi].iter() {
        let s_start = s.source.start;
        let s_end = s.source.end;
        if s_end <= p_start {
            push_merged_synth_segment(&mut local_out, s.clone());
            continue;
        }
        if s_start >= p_end {
            if !inner_covered && !inserted_uncovered && inner_end > inner_start {
                push_merged_synth_segment(
                    &mut local_out,
                    plain_styled_with_kind(inner_start..inner_end, kind),
                );
                inserted_uncovered = true;
            }
            push_merged_synth_segment(&mut local_out, s.clone());
            continue;
        }
        if s_start < p_start {
            push_merged_synth_segment(
                &mut local_out,
                RawStyledSegment {
                    source: s_start..p_start,
                    ..s.clone()
                },
            );
        }
        let mid_start = s_start.max(inner_start);
        let mid_end = s_end.min(inner_end);
        if mid_end > mid_start {
            let mut mid = s.clone();
            mid.source = mid_start..mid_end;
            apply_inline_tag_kind(&mut mid, kind);
            push_merged_synth_segment(&mut local_out, mid);
            inner_covered = true;
        }
        if s_end > p_end {
            if !inner_covered && !inserted_uncovered && inner_end > inner_start {
                push_merged_synth_segment(
                    &mut local_out,
                    plain_styled_with_kind(inner_start..inner_end, kind),
                );
                inserted_uncovered = true;
            }
            push_merged_synth_segment(
                &mut local_out,
                RawStyledSegment {
                    source: p_end..s_end,
                    ..s.clone()
                },
            );
        }
    }
    if !inner_covered && !inserted_uncovered && inner_end > inner_start {
        push_merged_synth_segment(
            &mut local_out,
            plain_styled_with_kind(inner_start..inner_end, kind),
        );
    }
    styled_segments.splice(lo..hi, local_out);
}

/// Delimiter runs that pulldown's emphasis matching rejected (or that pulldown
/// does not parse natively, like `==highlight==`) can still be what the user
/// typed. Two rules reject valid-looking pairs: the flanking punctuation
/// conditions (a closer after punctuation/symbol before a letter, or the
/// mirrored opener) and the "multiple of 3" odd-match rule for runs that can
/// both open and close. When runs were left unconsumed and a relaxed pairing
/// (whitespace flanking only, no odd-match rule) matches them, synthesize the
/// pair for the display: the document text stays exactly as typed, the markers
/// are hidden, and the styled segments carry the intended formatting.
/// Returns `true` if at least one pair was synthesized.
fn synthesize_flanking_pairs(
    input: &str,
    base: usize,
    extra_blocked: &[std::ops::Range<usize>],
    raw_hidden: &mut Vec<std::ops::Range<usize>>,
    inline_pairs: &mut Vec<InlinePair>,
    styled_segments: &mut Vec<RawStyledSegment>,
) -> bool {
    let bytes = input.as_bytes();
    // Most lines carry no delimiter at all: SIMD scan skips the rest.
    let Some(first_delim) = find_synth_delim(bytes) else {
        return false;
    };
    // After the first hit, walk each gap once. Running the two SIMD searches
    // again for every gap would scan the remaining suffix repeatedly when
    // it only contains delimiters from one of the two groups.
    // Zero-alloc pre-pass: if fewer than 2 delimiter runs are uncovered by
    // pulldown-cmark, synthesis cannot form a pair.
    let mut uncovered = 0usize;
    let mut scan = first_delim;
    while scan < bytes.len() {
        let b = bytes[scan];
        if is_synth_delim(b) && !is_escaped_delim(input, scan) {
            let start = scan;
            while scan < bytes.len() && bytes[scan] == b && !is_escaped_delim(input, scan) {
                scan += 1;
            }
            if b == b'=' && scan - start != 2 {
                continue;
            }
            if b == b'_' && scan - start > 2 {
                continue;
            }
            let abs_run = (base + start)..(base + scan);
            if !delim_covered_fast(&abs_run, inline_pairs, extra_blocked) {
                uncovered += 1;
                if uncovered >= 2 {
                    break;
                }
            }
        } else {
            match bytes[scan + 1..].iter().copied().position(is_synth_delim) {
                Some(rel) => scan = scan + 1 + rel,
                None => break,
            }
        }
    }
    if uncovered < 2 {
        return false;
    }

    // Runs of unescaped emphasis delimiters, in source order.
    let mut runs: Vec<(usize, usize, u8)> = Vec::new();
    let mut i = first_delim;
    while i < bytes.len() {
        let b = bytes[i];
        if is_synth_delim(b) && !is_escaped_delim(input, i) {
            let start = i;
            while i < bytes.len() && bytes[i] == b && !is_escaped_delim(input, i) {
                i += 1;
            }
            if b == b'=' && i - start != 2 {
                continue;
            }
            if b == b'_' && i - start > 2 {
                continue;
            }
            runs.push((start, i, b));
        } else if let Some(rel) = bytes[i + 1..].iter().copied().position(is_synth_delim) {
            i = i + 1 + rel;
        } else {
            break;
        }
    }
    if runs.len() < 2 {
        return false;
    }
    // A run is out of play when it overlaps a code span, HTML tag/comment,
    // inline image, or was consumed as the opener or closer of a parsed pair.
    let has_code_pair = inline_pairs.iter().any(|p| p.kind == InlineTagKind::Code);
    let blocked_spans = if !has_code_pair && extra_blocked.is_empty() {
        Vec::new()
    } else {
        let mut blocked_list: Vec<std::ops::Range<usize>> = inline_pairs
            .iter()
            .filter(|p| p.kind == InlineTagKind::Code)
            .map(|p| p.inner.clone())
            .collect();
        blocked_list.extend(extra_blocked.iter().cloned());
        merge_ranges(blocked_list)
    };
    let overlaps_blocked = |run: &std::ops::Range<usize>| {
        if blocked_spans.is_empty() {
            return false;
        }
        let after = blocked_spans.partition_point(|b| b.start < run.end);
        after > 0 && blocked_spans[after - 1].end > run.start
    };
    let delims = merge_ranges(
        inline_pairs
            .iter()
            .flat_map(|p| [p.open_delim.clone(), p.close_delim.clone()])
            .collect(),
    );
    let consumed = |run: std::ops::Range<usize>| {
        let after = delims.partition_point(|d| d.start <= run.start);
        after > 0 && run.end <= delims[after - 1].end
    };
    let mut blocked: Vec<bool> = runs
        .iter()
        .map(|&(s, e, _)| {
            let run = base + s..base + e;
            overlaps_blocked(&run) || consumed(run)
        })
        .collect();
    if blocked.iter().filter(|&&b| !b).count() < 2 {
        return false;
    }
    // Closer candidates by delimiter: emphasis keyed by exact run length,
    // backticks (any length) under length 0. Relaxed flanking: only the
    // whitespace conditions apply, so a closer cannot follow whitespace. The
    // punctuation conditions and the odd-match rule are exactly what
    // rejected these runs in the first place.
    let closer_slot = |ch: u8, len: usize| match (ch, len) {
        (b'*', 1) => Some(0),
        (b'*', 2) => Some(1),
        (b'~', 2) => Some(2),
        (b'`', _) => Some(3),
        (b'=', 2) => Some(4),
        (b'_', 1) => Some(5),
        (b'_', 2) => Some(6),
        _ => None,
    };
    let mut closers: [Vec<usize>; 7] = Default::default();
    for (k, &(s, e, ch)) in runs.iter().enumerate() {
        let prev_ch = input[..s].chars().next_back();
        let next_ch = input[e..].chars().next();
        if ch == b'=' {
            if !can_close_highlight(prev_ch, next_ch) {
                continue;
            }
        } else {
            if prev_ch.is_some_and(char::is_whitespace) {
                continue;
            }
            // Underscore emphasis is never intraword (`foo_bar_baz` stays plain).
            if ch == b'_' && next_ch.is_some_and(char::is_alphanumeric) {
                continue;
            }
        }
        if let Some(slot) = closer_slot(ch, e - s) {
            closers[slot].push(k);
        }
    }
    let mut used = vec![false; runs.len()];
    let mut max_pair_end = inline_pairs
        .iter()
        .map(|p| p.close_delim.end)
        .max()
        .unwrap_or(0);
    let mut synth_pairs: Vec<(usize, usize, usize, usize, InlineTagKind)> = Vec::new();
    let mut all_disjoint = true;
    for open_idx in 0..runs.len() {
        if used[open_idx] || blocked[open_idx] {
            continue;
        }
        let (o_start, o_end, ch) = runs[open_idx];
        let o_len = o_end - o_start;
        let prev_ch = input[..o_start].chars().next_back();
        let next_ch = input[o_end..].chars().next();
        if ch == b'=' {
            if !can_open_highlight(prev_ch, next_ch) {
                continue;
            }
        } else {
            // An opener must be followed by something (not whitespace).
            if next_ch.is_none_or(char::is_whitespace) {
                continue;
            }
            // Underscore emphasis is never intraword (`foo_bar_baz` stays plain).
            if ch == b'_' && prev_ch.is_some_and(char::is_alphanumeric) {
                continue;
            }
        }
        // Equal-length emphasis runs (`~~` only for strike, at most two);
        // code fences pair with a longer later run (the content's own
        // trailing backticks merged with the closer), taking its tail as the
        // closer. Single-backtick openers are not re-paired: unequal
        // single/double backticks in ordinary text stay literal.
        if ch == b'`' && o_len < 2 {
            continue;
        }
        let Some(slot) = closer_slot(ch, o_len) else {
            continue;
        };
        let candidates = &closers[slot];
        let from = candidates.partition_point(|&k| k <= open_idx);
        let found = candidates[from..].iter().copied().find(|&k| {
            let (c_start, c_end, _) = runs[k];
            if used[k] || blocked[k] || c_start == o_end || (ch == b'`' && c_end - c_start <= o_len)
            {
                return false;
            }
            let closer_start = if ch == b'`' && c_end - c_start > o_len {
                c_end - o_len
            } else {
                c_start
            };
            let cand_start = base + o_start;
            if cand_start >= max_pair_end {
                return true;
            }
            let cand_end = base + c_end;
            let cand_inner_start = base + o_end;
            let cand_inner_end = base + closer_start;
            !inline_pairs.iter().any(|p| {
                let disjoint = cand_end <= p.open_delim.start || cand_start >= p.close_delim.end;
                let inside_p = cand_start >= p.inner.start && cand_end <= p.inner.end;
                let encloses_p =
                    p.open_delim.start >= cand_inner_start && p.close_delim.end <= cand_inner_end;
                !(disjoint || inside_p || encloses_p)
            })
        });
        let Some(close_idx) = found else {
            continue;
        };
        let (c_start, c_end, _) = runs[close_idx];
        let closer_start = if ch == b'`' && c_end - c_start > o_end - o_start {
            c_end - (o_end - o_start)
        } else {
            c_start
        };
        let len = if ch == b'`' {
            o_end - o_start
        } else {
            c_end - c_start
        };
        let kind = if ch == b'`' {
            InlineTagKind::Code
        } else if ch == b'~' {
            InlineTagKind::Strike
        } else if ch == b'=' {
            InlineTagKind::Highlight
        } else if len == 2 {
            InlineTagKind::Bold
        } else {
            InlineTagKind::Italic
        };
        let p_start = base + o_start;
        let inner_start = base + o_end;
        let inner_end = base + closer_start;
        let p_end = base + c_end;
        let inner = inner_start..inner_end;
        used[open_idx] = true;
        used[close_idx] = true;
        raw_hidden.push(p_start..inner_start);
        raw_hidden.push(inner_end..p_end);
        inline_pairs.push(InlinePair::new(
            kind,
            p_start..inner_start,
            inner.clone(),
            inner_end..p_end,
        ));
        max_pair_end = max_pair_end.max(p_end);
        if let Some(&(_, _, _, prev_end, _)) = synth_pairs.last() {
            if prev_end > p_start {
                all_disjoint = false;
            }
        }
        synth_pairs.push((p_start, inner_start, inner_end, p_end, kind));
        if kind == InlineTagKind::Code {
            // Runs inside the new code span no longer open or close.
            let first = runs.partition_point(|r| base + r.0 < inner.start);
            let last = runs.partition_point(|r| base + r.0 < inner.end);
            for flag in &mut blocked[first..last] {
                *flag = true;
            }
        }
    }

    if synth_pairs.is_empty() {
        return false;
    }
    if all_disjoint {
        apply_disjoint_synth_pairs(styled_segments, &synth_pairs);
    } else {
        for &(p_start, inner_start, inner_end, p_end, kind) in &synth_pairs {
            apply_single_synth_pair(
                styled_segments,
                p_start,
                inner_start,
                inner_end,
                p_end,
                kind,
            );
        }
    }
    true
}

/// pulldown reports markers that share one delimiter run (`***x***`,
/// `**~~x~~**`) with overlapping event ranges, so the outer pair's `inner`
/// claims the inner pair's markers as its content. When a pair's inner is
/// exactly another pair wrapped in its delimiters, adopt the nested inner as
/// the real content range, so caret mapping, exits, and splits see the actual
/// text. Display and hidden ranges are unaffected.
fn normalize_shared_run_pairs(inline_pairs: &mut [InlinePair], input: &str, base: usize) {
    if inline_pairs.len() <= 1 {
        return;
    }
    // Reference links retain the full source label for WYSIWYG editing,
    // including any nested formatting. Their closing syntax always ends in `]`.
    let is_reference = |pair: &InlinePair| {
        pair.kind == InlineTagKind::Link
            && pair
                .close_delim
                .end
                .checked_sub(base + 1)
                .and_then(|at| input.as_bytes().get(at))
                == Some(&b']')
    };
    // Pairs by their outer extent, in index order; delims never change here.
    // Few pairs (the usual line) are scanned directly instead.
    let mut by_outer: crate::fxhash::FxHashMap<(usize, usize), Vec<usize>> =
        crate::fxhash::FxHashMap::default();
    if inline_pairs.len() > SMALL_PAIRS {
        by_outer.reserve(inline_pairs.len());
        for (j, p) in inline_pairs.iter().enumerate() {
            if is_reference(p) {
                continue;
            }
            by_outer
                .entry((p.open_delim.start, p.close_delim.end))
                .or_default()
                .push(j);
        }
    }
    loop {
        let mut changed = false;
        for i in 0..inline_pairs.len() {
            if is_reference(&inline_pairs[i]) {
                continue;
            }
            let inner = inline_pairs[i].inner.clone();
            let fits = |j: usize| {
                j != i
                    && inline_pairs[j].open_delim.start == inner.start
                    && inline_pairs[j].close_delim.end == inner.end
                    && inline_pairs[j].inner.start > inner.start
                    && inline_pairs[j].inner.end < inner.end
            };
            let nested = if inline_pairs.len() > SMALL_PAIRS {
                by_outer
                    .get(&(inner.start, inner.end))
                    .and_then(|candidates| candidates.iter().copied().find(|&j| fits(j)))
            } else {
                (0..inline_pairs.len()).find(|&j| fits(j) && !is_reference(&inline_pairs[j]))
            };
            if let Some(j) = nested {
                inline_pairs[i].inner = inline_pairs[j].inner.clone();
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

fn resolve_single_line(
    doc: &ParsedDocument,
    idx: usize,
    content: &str,
    scratch: &mut InlineScratch,
) -> Option<Arc<ResolvedInline>> {
    let line = doc.lines[idx];
    let raw_line = &content[line.source()];
    let ref_index = &doc.meta.ref_index;
    match line.kind() {
        LineKind::TableRow { row_index, .. } => {
            scratch.clear_table();
            for cell in doc.table_rows.cells_rel(row_index as usize) {
                let c_start_rel = cell.start as usize;
                let c_end_rel = cell.end as usize;
                if c_end_rel > c_start_rel {
                    parse_inline_syntax_cell(
                        &raw_line[c_start_rel..c_end_rel],
                        c_start_rel,
                        ref_index,
                        scratch,
                    );
                    scratch.table_hidden.append(&mut scratch.raw_hidden);
                    scratch.table_pairs.append(&mut scratch.inline_pairs);
                    scratch.table_segments.append(&mut scratch.styled_segments);
                    scratch
                        .table_substitutions
                        .append(&mut scratch.substitutions);
                }
            }
            merge_line_ranges_into(&mut scratch.table_hidden, &mut scratch.merged_hidden);
            ResolvedInline::build(
                raw_line.len() as u32,
                0,
                raw_line.len() as u32,
                &scratch.merged_hidden,
                &scratch.table_pairs,
                &mut scratch.table_segments,
                None,
                &mut scratch.table_substitutions,
            )
        }
        LineKind::Heading { .. } => {
            let prefix_len = line.prefix_len as usize;
            let content_end = line.heading_content_end() as usize;
            parse_inline_syntax_line(
                &raw_line[prefix_len..content_end],
                prefix_len,
                false,
                ref_index,
                scratch,
            );
            if prefix_len > 0 {
                scratch.raw_hidden.push(0..prefix_len);
            }
            if content_end < raw_line.len() {
                scratch.raw_hidden.push(content_end..raw_line.len());
            }
            merge_line_ranges_into(&mut scratch.raw_hidden, &mut scratch.merged_hidden);
            let display_text_owned = build_display(
                raw_line,
                prefix_len,
                &scratch.merged_hidden,
                &scratch.substitutions,
            );
            ResolvedInline::build(
                content_end as u32,
                line.prefix_len,
                raw_line.len() as u32,
                &scratch.merged_hidden,
                &scratch.inline_pairs,
                &mut scratch.styled_segments,
                display_text_owned,
                &mut scratch.substitutions,
            )
        }
        LineKind::Paragraph | LineKind::Blockquote | LineKind::ListItem { .. } => {
            let prefix_len = line.prefix_len as usize;
            let mut content_end = raw_line.len();
            let allow_hard_break = rich::allow_hard_break_at(&doc.lines, idx, content);
            parse_inline_syntax_line(
                &raw_line[prefix_len..content_end],
                prefix_len,
                allow_hard_break,
                ref_index,
                scratch,
            );
            if allow_hard_break
                && scratch
                    .raw_hidden
                    .iter()
                    .any(|r| r.start + 1 == raw_line.len() && r.end == raw_line.len())
            {
                content_end = raw_line.len() - 1;
            }
            if prefix_len > 0 {
                scratch.raw_hidden.push(0..prefix_len);
            }
            merge_line_ranges_into(&mut scratch.raw_hidden, &mut scratch.merged_hidden);
            let display_text_owned = build_display(
                raw_line,
                prefix_len,
                &scratch.merged_hidden,
                &scratch.substitutions,
            );
            ResolvedInline::build(
                content_end as u32,
                line.prefix_len,
                raw_line.len() as u32,
                &scratch.merged_hidden,
                &scratch.inline_pairs,
                &mut scratch.styled_segments,
                display_text_owned,
                &mut scratch.substitutions,
            )
        }
        _ => None,
    }
}

pub fn parse_document(markdown: &str) -> ParsedDocument {
    let mut raw_lines = LineSource::all(markdown);
    let hint = crate::model::text_ops::count_line_endings(markdown.as_bytes()) + 1;
    let mut lines = Vec::with_capacity(hint);
    let mut tables = Vec::new();
    let mut table_rows = TableRows::default();
    let mut state = ParseState::default();
    let mut checkpoints = Vec::with_capacity(hint / CHECKPOINT_EVERY + 1);
    let mut extras = ParseExtras::default();
    parse_lines(
        &mut raw_lines,
        0,
        &mut state,
        &mut lines,
        &mut tables,
        &mut table_rows,
        Some(&mut extras),
        |i, _, state| {
            if i % CHECKPOINT_EVERY == 0 {
                checkpoints.push((i, state.clone()));
            }
            Step::Parse
        },
    );

    let (
        mut code_blocks,
        mut table_ranges,
        mut image_lines,
        ref_index,
        has_dollar_lines,
        has_math_fences,
    ) = extras.finish(lines.len(), markdown.len());
    #[cfg(debug_assertions)]
    debug_check_side_tables(
        &lines,
        markdown,
        &code_blocks,
        &table_ranges,
        &image_lines,
        &ref_index,
    );
    let table_line_count = table_rows.len();

    lines.shrink_to_fit();
    checkpoints.shrink_to_fit();
    code_blocks.shrink_to_fit();
    tables.shrink_to_fit();
    table_rows.shrink_to_fit();
    table_ranges.shrink_to_fit();
    image_lines.shrink_to_fit();

    let generation = next_generation();
    ParsedDocument {
        lines,
        code_blocks,
        tables,
        table_rows,
        meta: ParseMeta {
            checkpoints,
            generation,
            reference_generation: generation,
            table_line_count,
            table_ranges,
            image_lines,
            last_splice: None,
            last_byte_delta: 0,
            ref_index,
            inline_cache: std::sync::Mutex::new(InlineCache::default()),
            inline_cache_nonempty: std::sync::atomic::AtomicBool::new(false),
            has_dollar_lines,
            has_math_fences,
        },
    }
}

fn table_ranges_of(lines: &[ParsedLine]) -> Vec<std::ops::Range<usize>> {
    let mut scan = TableRangeScan::default();
    for (i, line) in lines.iter().enumerate() {
        scan.on_line(i, line);
    }
    scan.finish(lines.len())
}

#[inline]
pub(super) fn is_image_candidate_line(line: &ParsedLine, text: &str) -> bool {
    text.get(line.source())
        .is_some_and(|line_text| is_image_line(line, line_text))
}

/// Whether `line` is a paragraph that opens with an image (`![`). `line_text`
/// is the line's text, from its first byte or from after its indent.
/// Shared by [`ParseExtras::on_line`] (full parse) and
/// [`is_image_candidate_line`] (incremental parse) so both apply one rule.
#[inline]
fn is_image_line(line: &ParsedLine, line_text: &str) -> bool {
    // `parse_lines` only gives paragraphs `quote_depth == 0` today; the check
    // keeps the rule explicit rather than relying on that.
    line.kind() == LineKind::Paragraph
        && line.quote_depth == 0
        && line.has_inline_triggers()
        && starts_image(line_text)
}

/// Whether `s` starts with `![` after any leading whitespace, with a byte
/// fast path for the common ASCII cases.
#[inline]
fn starts_image(s: &str) -> bool {
    match s.as_bytes() {
        [b'!', rest @ ..] => rest.first() == Some(&b'['),
        [b, ..] if (b'!'..0x80).contains(b) => false,
        [] => false,
        _ => s.trim_start().starts_with("!["),
    }
}

/// Shared empty parse for tabs that do not use Markdown structure.
pub fn empty_parsed_document() -> Arc<ParsedDocument> {
    static EMPTY: std::sync::OnceLock<Arc<ParsedDocument>> = std::sync::OnceLock::new();
    EMPTY
        .get_or_init(|| Arc::new(ParsedDocument::default()))
        .clone()
}

/// Where an edit sits and how far it moves what follows it: old positions at
/// or past `old_end` move by `delta` bytes, old lines at or past `old_line`
/// by `line_delta` lines.
#[derive(Clone, Copy)]
struct Shift {
    old_end: usize,
    delta: isize,
    old_line: usize,
    line_delta: isize,
}

impl Shift {
    #[inline]
    fn pos(self, p: usize) -> usize {
        if p >= self.old_end {
            (p as isize + self.delta) as usize
        } else {
            p
        }
    }

    #[inline]
    fn range(self, r: &mut std::ops::Range<usize>) {
        r.start = self.pos(r.start);
        r.end = self.pos(r.end);
    }

    #[inline]
    fn line_range(self, r: &mut LineRange) {
        r.start = self.pos(r.start as usize) as u32;
        r.end = self.pos(r.end as usize) as u32;
    }

    #[inline]
    fn line(self, l: usize) -> usize {
        if l >= self.old_line {
            (l as isize + self.line_delta) as usize
        } else {
            l
        }
    }

    /// Allocation-free equivalent of `self.state(old) == *now`.
    #[inline]
    fn state_eq(self, old: &ParseState, now: &ParseState) -> bool {
        if old.tracker != now.tracker
            || old.prev_ends_block != now.prev_ends_block
            || old.setext_underline != now.setext_underline
            || old.last_content_is_code != now.last_content_is_code
            || old.open_fence != now.open_fence
            || old.list_walk != now.list_walk
            || old.quote_list_walk != now.quote_list_walk
        {
            return false;
        }
        let fm_ok = if old.frontmatter_close == u32::MAX {
            now.frontmatter_close == u32::MAX
        } else {
            now.frontmatter_close != u32::MAX
                && self.line(old.frontmatter_close as usize) as u32 == now.frontmatter_close
        };
        if !fm_ok {
            return false;
        }
        match (&old.table, &now.table) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                self.line(a.first) == b.first
                    && self.line(a.last) == b.last
                    && self.line(a.delimiter) == b.delimiter
                    && self.pos(a.source.start) == b.source.start
                    && self.pos(a.source.end) == b.source.end
                    && a.alignments == b.alignments
            }
            _ => false,
        }
    }

    #[inline]
    fn state_in_place(self, state: &mut ParseState) {
        if let Some(table) = &mut state.table {
            table.first = self.line(table.first);
            table.last = self.line(table.last);
            table.delimiter = self.line(table.delimiter);
            self.range(&mut table.source);
        }
        if state.frontmatter_close != u32::MAX {
            state.frontmatter_close = self.line(state.frontmatter_close as usize) as u32;
        }
    }

    /// Move every line of `lines` (all after the edit). Because `ParsedLine`
    /// is 24 bytes `Copy` with no `line_index` and line-relative table/inline
    /// offsets, same-length edits touch zero lines and shifting is a tight
    /// branchless `u32` add loop.
    fn parsed_lines(self, lines: &mut [ParsedLine]) {
        // Spawning OS threads costs ~80–120 µs, which exceeds single-threaded
        // shifting on 100k-line files; only parallelize very large tails.
        const PER_THREAD: usize = 262_144;
        if self.delta == 0 || lines.is_empty() {
            return;
        }
        let delta_u32 = self.delta as u32;
        let all_past = lines[0].source_start() >= self.old_end;
        let apply_slice = |slice: &mut [ParsedLine]| {
            if all_past {
                for line in slice {
                    line.source_start = line.source_start.wrapping_add(delta_u32);
                    line.source_end = line.source_end.wrapping_add(delta_u32);
                }
            } else {
                for line in slice {
                    self.parsed_line(line);
                }
            }
        };
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(lines.len() / PER_THREAD);
        if threads < 2 {
            apply_slice(lines);
            return;
        }
        let chunk = lines.len().div_ceil(threads);
        std::thread::scope(|scope| {
            for part in lines.chunks_mut(chunk) {
                scope.spawn(move || apply_slice(part));
            }
        });
    }

    #[inline]
    fn parsed_line(self, line: &mut ParsedLine) {
        line.source_start = self.pos(line.source_start as usize) as u32;
        line.source_end = self.pos(line.source_end as usize) as u32;
    }
}

impl ParsedDocument {
    /// Bring this parse up to date after an edit that replaced the bytes
    /// `old` of the parsed text with `new_len` bytes, giving `text`.
    ///
    /// Parsing resumes from the last checkpoint before the edit (one line
    /// early, since a table header depends on the line under it, and outside
    /// any table, whose rows were found by looking ahead) and stops at the
    /// first old checkpoint after the edit where the parser state matches
    /// the old one moved by the edit. From there on the old lines are the
    /// right ones, moved in place. The result equals `parse_document(text)`.
    pub fn apply_edit(&mut self, text: &str, old: std::ops::Range<usize>, new_len: usize) {
        let checkpoints = &self.meta.checkpoints;
        if self.lines.is_empty() || checkpoints.first().is_none_or(|(l, _)| *l != 0) {
            *self = parse_document(text);
            return;
        }
        let delta = new_len as isize - (old.end - old.start) as isize;
        let new_edit_end = old.start + new_len;
        // Last line starting at or before the edit (an offset inside a CRLF
        // belongs to no line's range, so not `line_index_at`).
        let first = self
            .lines
            .partition_point(|l| l.source_start() <= old.start)
            .saturating_sub(1);
        let old_fm_close = self
            .lines
            .first()
            .is_some_and(|l| matches!(l.kind(), LineKind::Frontmatter { .. }))
            .then(|| {
                self.lines
                    .iter()
                    .take_while(|l| matches!(l.kind(), LineKind::Frontmatter { .. }))
                    .count()
                    .saturating_sub(1)
            });
        let new_fm_close = detect_frontmatter(text).map(|fm| fm.close_line);
        let force_restart_zero = old_fm_close != new_fm_close
            || old_fm_close.is_some_and(|c| first <= c + 1)
            || new_fm_close.is_some_and(|c| first <= c + 1);
        let (restart, restart_state) = if force_restart_zero {
            (0, ParseState::default())
        } else {
            // Walk back to the start of any enclosing soft-break paragraph so
            // multi-line inline spans reparse atomically. Spans never cross a
            // chain longer than `MAX_SOFT_RUN_LINES`, so lines further back
            // than that cannot change and the walk stops there.
            let mut para_start = first;
            while para_start > 0
                && first - para_start <= MAX_SOFT_RUN_LINES
                && could_be_para_continuation(&self.lines[para_start - 1], &self.lines[para_start])
            {
                para_start -= 1;
            }
            let target = para_start.saturating_sub(1);
            let below = checkpoints.partition_point(|(l, _)| *l <= target);
            checkpoints[..below]
                .iter()
                .rev()
                .find(|(l, state)| {
                    state.table.is_none()
                        && state.frontmatter_close == u32::MAX
                        && (*l == 0
                            || first - *l > MAX_SOFT_RUN_LINES + 1
                            || !could_be_para_continuation(&self.lines[*l - 1], &self.lines[*l]))
                })
                .cloned()
                .unwrap_or_else(|| (0, ParseState::default()))
        };
        let restart_byte = self.lines[restart].source_start();

        let old_lines = &self.lines;
        let mut new_lines = Vec::new();
        let mut new_tables_meta = Vec::new();
        let mut new_table_rows = TableRows::default();
        let mut new_checkpoints = Vec::new();
        let mut resync: Option<(usize, usize, usize, Shift, bool)> = None;
        // First try resyncing inside a long paragraph once the parse is more
        // than `MAX_SOFT_RUN_LINES` lines past the edit; if the line structure
        // just before that point changed, parse again without it.
        for allow_mid_para in [true, false] {
            new_lines.clear();
            new_tables_meta.clear();
            new_table_rows.clear();
            new_checkpoints.clear();
            resync = None;
            let mut raw = LineSource::from(text, restart_byte);
            let mut state = restart_state.clone();
            let mut after_edit: Option<usize> = None;
            let mut ckpt_cursor: Option<usize> = None;
            parse_lines(
                &mut raw,
                restart,
                &mut state,
                &mut new_lines,
                &mut new_tables_meta,
                &mut new_table_rows,
                None,
                |i, start, now| {
                    if start >= new_edit_end && i > restart {
                        let after = *after_edit.get_or_insert(i);
                        let old_start = (start as isize - delta) as usize;
                        let mut cix = match ckpt_cursor {
                            Some(c) => c,
                            None => checkpoints.partition_point(|&(l, _)| {
                                old_lines
                                    .get(l)
                                    .is_some_and(|ol| ol.source_start() < old_start)
                            }),
                        };
                        while cix < checkpoints.len()
                            && old_lines
                                .get(checkpoints[cix].0)
                                .is_some_and(|ol| ol.source_start() < old_start)
                        {
                            cix += 1;
                        }
                        ckpt_cursor = Some(cix);
                        if let Some(&(k, ref old_state)) = checkpoints.get(cix) {
                            if old_lines
                                .get(k)
                                .is_some_and(|l| l.source_start() == old_start)
                            {
                                let mid_para = k > 0
                                    && could_be_para_continuation(&old_lines[k - 1], &old_lines[k]);
                                let far_enough = allow_mid_para
                                    && i - after > MAX_SOFT_RUN_LINES + 1
                                    && k > MAX_SOFT_RUN_LINES + 1;
                                if !mid_para || far_enough {
                                    let shift = Shift {
                                        old_end: old.end,
                                        delta,
                                        old_line: k,
                                        line_delta: i as isize - k as isize,
                                    };
                                    if shift.state_eq(old_state, now) {
                                        resync = Some((i, k, cix, shift, now.table.is_some()));
                                        return Step::Stop;
                                    }
                                }
                            }
                        }
                    }
                    if (i - restart) % CHECKPOINT_EVERY == 0 {
                        new_checkpoints.push((i, now.clone()));
                    }
                    Step::Parse
                },
            );
            let Some((i, k, _, _, _)) = &resync else {
                break;
            };
            let (i, k) = (*i, *k);
            let mid_para = k > 0 && could_be_para_continuation(&old_lines[k - 1], &old_lines[k]);
            if !allow_mid_para || !mid_para {
                break;
            }
            // Lines after the resync point keep their old parse, which is only
            // right if the chain leading into them looks the same as before.
            let n = MAX_SOFT_RUN_LINES + 1;
            let same_shape = new_lines[i - restart - n..i - restart]
                .iter()
                .zip(&old_lines[k - n..k])
                .all(|(a, b)| {
                    a.kind() == b.kind()
                        && a.quote_depth == b.quote_depth
                        && a.prefix_len == b.prefix_len
                });
            if same_shape {
                break;
            }
        }

        let inserted = new_lines.len();
        let old_generation = self.meta.generation;
        let old_removed_end = match resync {
            Some((_, k, _, _, _)) => k,
            None => self.lines.len(),
        };
        let old_k_byte = match resync {
            Some((_, k, _, _, _)) => self.lines[k].source_start(),
            None => text.len(),
        };
        let old_open_block = open_code_block_at(&self.code_blocks, &self.lines, old_k_byte);

        // Compute dirty line bounds and pre-splice soft-break bounds only when
        // `InlineCache` has entries, trimming unchanged prefix/suffix lines
        // that were re-parsed solely to reach a resync checkpoint.
        let cache_nonempty = self
            .meta
            .inline_cache_nonempty
            .load(std::sync::atomic::Ordering::Relaxed);
        let (
            dirty_old_start,
            dirty_old_end,
            dirty_new_start,
            dirty_new_end,
            old_inv_start,
            old_inv_end,
        ) = if cache_nonempty {
            let old_slice = &self.lines[restart..old_removed_end];
            let mut common_prefix = 0;
            while common_prefix < old_slice.len()
                && common_prefix < new_lines.len()
                && line_unchanged_before_edit(
                    &old_slice[common_prefix],
                    &new_lines[common_prefix],
                    old.start,
                )
            {
                common_prefix += 1;
            }
            let mut common_suffix = 0;
            while common_prefix + common_suffix < old_slice.len()
                && common_prefix + common_suffix < new_lines.len()
                && line_unchanged_after_edit(
                    &old_slice[old_slice.len() - 1 - common_suffix],
                    &new_lines[new_lines.len() - 1 - common_suffix],
                    old.end,
                    delta,
                )
            {
                common_suffix += 1;
            }
            let d_old_start = restart + common_prefix;
            let d_old_end = old_removed_end - common_suffix;
            let d_new_start = restart + common_prefix;
            let d_new_end = restart + inserted - common_suffix;

            let mut o_inv_start = d_old_start.saturating_sub(1);
            while o_inv_start > 0
                && d_old_start - o_inv_start <= MAX_SOFT_RUN_LINES
                && could_be_para_continuation(
                    &self.lines[o_inv_start - 1],
                    &self.lines[o_inv_start],
                )
            {
                o_inv_start -= 1;
            }
            let mut o_inv_end = d_old_end;
            while o_inv_end < self.lines.len()
                && o_inv_end - d_old_end <= MAX_SOFT_RUN_LINES
                && o_inv_end > 0
                && could_be_para_continuation(&self.lines[o_inv_end - 1], &self.lines[o_inv_end])
            {
                o_inv_end += 1;
            }
            (
                d_old_start,
                d_old_end,
                d_new_start,
                d_new_end,
                o_inv_start,
                o_inv_end,
            )
        } else {
            (restart, old_removed_end, restart, restart + inserted, 0, 0)
        };

        // Locate tables/rows strictly before `restart` (O(log T)) before mutating `self.lines`.
        let prefix_table_count = self.meta.table_ranges.partition_point(|r| r.end <= restart);
        let prefix_row_count = if prefix_table_count == 0 {
            0
        } else {
            let prev_r = &self.meta.table_ranges[prefix_table_count - 1];
            (prev_r.start..prev_r.end)
                .rev()
                .find_map(|j| match self.lines[j].kind() {
                    LineKind::TableRow { row_index, .. } => Some(row_index as usize + 1),
                    _ => None,
                })
                .unwrap_or(0)
        };
        let old_table_end = match resync {
            Some((_, k, _, _, _)) => self.meta.table_ranges.partition_point(|r| r.start < k),
            None => self.tables.len(),
        };

        // Update checkpoints in place (zero split_off allocations or copies).
        let mut checkpoints = std::mem::take(&mut self.meta.checkpoints);
        let cut = checkpoints.partition_point(|(l, _)| *l < restart);

        let is_fence = |line: &ParsedLine| matches!(line.kind(), LineKind::CodeFence { .. });
        let is_table = |line: &ParsedLine| matches!(line.kind(), LineKind::TableRow { .. });
        let new_fences = new_lines.iter().any(is_fence);
        let new_tables = new_table_rows.len();
        if !self.meta.has_dollar_lines
            && new_lines.iter().any(|l| {
                l.has_inline_triggers()
                    && text
                        .get(l.source())
                        .is_some_and(|s| memchr::memchr(b'$', s.as_bytes()).is_some())
            })
        {
            self.meta.has_dollar_lines = true;
        }
        if !self.meta.has_math_fences
            && new_fences
            && new_lines.iter().any(|l| {
                matches!(l.kind(), LineKind::CodeFence { opening: true, .. })
                    && l.fence_language(text)
                        .is_some_and(super::math::is_math_fence)
            })
        {
            self.meta.has_math_fences = true;
        }

        // Offset local table/row indices in `new_table_rows` and `new_lines`
        // so they land cleanly after `prefix_table_count` / `prefix_row_count`.
        if new_tables > 0 {
            if prefix_table_count > 0 {
                new_table_rows.offset_table_indices(prefix_table_count as u32);
            }
            if prefix_row_count > 0 {
                let base_r = prefix_row_count as u32;
                for line in &mut new_lines {
                    if let LineKind::TableRow { row_index, .. } = line.kind() {
                        line.set_table_row_index(row_index + base_r);
                    }
                }
            }
        }

        let grows_by = new_lines.len().saturating_sub(old_removed_end - restart);
        if grows_by > self.lines.capacity() - self.lines.len() {
            let size = std::mem::size_of::<ParsedLine>();
            let room =
                crate::model::text_ops::lean_growth(self.lines.len() * size, grows_by * size);
            if let Some(room) = room {
                self.lines.reserve_exact(room.div_ceil(size));
            }
        }
        let (removed, old_tables, shift, resync_in_table) = match resync {
            Some((_, k, ix, shift, in_table)) => {
                let old_tables = self.lines[restart..k]
                    .iter()
                    .filter(|l| is_table(l))
                    .count();
                if k - restart == new_lines.len() {
                    self.lines[restart..k].copy_from_slice(&new_lines);
                } else {
                    self.lines.splice(restart..k, new_lines);
                }
                shift.parsed_lines(&mut self.lines[restart + inserted..]);
                let has_fm = self
                    .lines
                    .first()
                    .is_some_and(|l| matches!(l.kind(), LineKind::Frontmatter { .. }));
                let shift_states = !self.tables.is_empty() || has_fm;
                if shift.line_delta != 0 || (shift.delta != 0 && shift_states) {
                    for (line, state) in &mut checkpoints[ix..] {
                        if shift.line_delta != 0 {
                            *line = shift.line(*line);
                        }
                        if shift_states
                            && (state.table.is_some() || state.frontmatter_close != u32::MAX)
                        {
                            shift.state_in_place(state);
                        }
                    }
                }
                if ix - cut == new_checkpoints.len() {
                    for (dst, src) in checkpoints[cut..ix].iter_mut().zip(new_checkpoints) {
                        *dst = src;
                    }
                } else {
                    checkpoints.splice(cut..ix, new_checkpoints);
                }
                (k - restart, old_tables, shift, in_table)
            }
            None => {
                let removed = self.lines.len() - restart;
                let old_tables = self.lines[restart..].iter().filter(|l| is_table(l)).count();
                self.lines.truncate(restart);
                self.lines.extend(new_lines);
                checkpoints.truncate(cut);
                checkpoints.extend(new_checkpoints);
                let shift = Shift {
                    old_end: old.end,
                    delta,
                    old_line: 0,
                    line_delta: 0,
                };
                (removed, old_tables, shift, false)
            }
        };

        // Update `self.tables` and `self.table_rows`, plus `table_ranges`.
        let line_delta = inserted as isize - removed as isize;
        let table_line_count = self.meta.table_line_count - old_tables + new_tables;
        let table_ranges = if old_tables == 0 && new_tables == 0 {
            if delta != 0 {
                for meta in &mut self.tables[prefix_table_count..] {
                    shift.line_range(&mut meta.source);
                }
            }
            let mut tr = std::mem::take(&mut self.meta.table_ranges);
            if line_delta != 0 {
                let first_tr = tr.partition_point(|r| r.end <= restart);
                for r in &mut tr[first_tr..] {
                    r.start = (r.start as isize + line_delta) as usize;
                    r.end = (r.end as isize + line_delta) as usize;
                }
            }
            tr
        } else {
            let row_delta = new_tables as isize - old_tables as isize;
            let table_delta =
                new_tables_meta.len() as isize - (old_table_end - prefix_table_count) as isize;
            let old_row_end = prefix_row_count + old_tables;

            if resync.is_some() {
                if delta != 0 {
                    for meta in &mut self.tables[old_table_end..] {
                        shift.line_range(&mut meta.source);
                    }
                }
                self.tables
                    .splice(prefix_table_count..old_table_end, new_tables_meta);
                self.table_rows.splice_rows(
                    prefix_row_count,
                    old_row_end,
                    new_table_rows,
                    table_delta,
                );
            } else {
                self.tables.truncate(prefix_table_count);
                self.tables.extend(new_tables_meta);
                self.table_rows
                    .truncate_and_extend(prefix_row_count, new_table_rows);
            }

            let tr = if table_line_count == 0 {
                Vec::new()
            } else if resync.is_some() {
                let mut tr = std::mem::take(&mut self.meta.table_ranges);
                let mut local_ranges = table_ranges_of(&self.lines[restart..restart + inserted]);
                for r in &mut local_ranges {
                    r.start += restart;
                    r.end += restart;
                }
                if resync_in_table {
                    let old_straddle_end = tr[old_table_end - 1].end;
                    if let Some(last_r) = local_ranges.last_mut() {
                        last_r.end = (old_straddle_end as isize + line_delta) as usize;
                    }
                }
                if line_delta != 0 {
                    for r in &mut tr[old_table_end..] {
                        r.start = (r.start as isize + line_delta) as usize;
                        r.end = (r.end as isize + line_delta) as usize;
                    }
                }
                tr.splice(prefix_table_count..old_table_end, local_ranges);
                tr
            } else {
                let mut tr = std::mem::take(&mut self.meta.table_ranges);
                tr.truncate(prefix_table_count);
                let mut local_ranges = table_ranges_of(&self.lines[restart..]);
                for r in &mut local_ranges {
                    r.start += restart;
                    r.end += restart;
                }
                tr.extend(local_ranges);
                tr
            };

            if row_delta != 0 && resync.is_some() {
                let tail_start = restart + inserted;
                let first_tr = tr.partition_point(|r| r.end <= tail_start);
                for r in &tr[first_tr..] {
                    let from = r.start.max(tail_start);
                    for line in &mut self.lines[from..r.end] {
                        if let LineKind::TableRow { row_index, .. } = line.kind() {
                            line.set_table_row_index((row_index as isize + row_delta) as u32);
                        }
                    }
                }
            }
            tr
        };

        self.update_code_blocks(
            text.len(),
            restart..restart + inserted,
            restart_byte,
            resync
                .is_some()
                .then_some((old_k_byte, old_open_block, shift)),
        );

        let mut image_lines = std::mem::take(&mut self.meta.image_lines);
        let img_first = image_lines.partition_point(|&idx| (idx as usize) < restart);
        let img_end = image_lines.partition_point(|&idx| (idx as usize) < restart + removed);
        let new_images: Vec<u32> = self.lines[restart..restart + inserted]
            .iter()
            .enumerate()
            .filter(|(_, l)| is_image_candidate_line(l, text))
            .map(|(off, _)| (restart + off) as u32)
            .collect();
        if line_delta != 0 {
            for idx in &mut image_lines[img_end..] {
                *idx = (*idx as isize + line_delta) as u32;
            }
        }
        if img_first != img_end || !new_images.is_empty() {
            image_lines.splice(img_first..img_end, new_images);
        }

        // Incremental reference link & footnote index update + bounded InlineCache maintenance.
        let mut ref_index = std::mem::take(&mut self.meta.ref_index);
        let old_def_end = restart + removed + 1;
        let def_p_start = ref_index
            .def_lines
            .partition_point(|&idx| (idx as usize) < restart);
        let old_touched_def = ref_index
            .def_lines
            .get(def_p_start)
            .is_some_and(|&idx| (idx as usize) < old_def_end);
        let check_end = (restart + inserted + 1).min(self.lines.len());
        let new_touched_def = self.lines[restart..check_end]
            .iter()
            .any(|l| l.has_inline_triggers() && is_ref_def_candidate(&text[l.source()]));
        let mut clear_inline_cache = false;
        if old_touched_def || new_touched_def {
            // Update `def_lines` locally across `restart..restart + inserted`
            // plus any cascading link-ref lines immediately below whose
            // acceptance flips, then rebuild `links`/`footnotes` by scanning
            // ONLY `def_lines` (O(#defs) instead of O(all lines)).
            let mut ref_defs = rich::RefDefScan {
                prev_is_prose_para: restart > 0
                    && self.lines[restart - 1].kind() == LineKind::Paragraph
                    && self.lines[restart - 1].quote_depth == 0
                    && !(def_p_start > 0
                        && ref_index.def_lines[def_p_start - 1] as usize == restart - 1),
            };
            let mut new_local_defs: Vec<u32> = Vec::new();
            for (off, line) in self.lines[restart..restart + inserted].iter().enumerate() {
                if ref_defs.step(line, || &text[line.source()]).is_some() {
                    new_local_defs.push((restart + off) as u32);
                }
            }
            let mut old_p = ref_index
                .def_lines
                .partition_point(|&idx| (idx as usize) < restart + removed);
            let mut scan_idx = restart + inserted;
            while scan_idx < self.lines.len() {
                let old_idx = (scan_idx as isize - line_delta) as usize;
                let was_def = ref_index.def_lines.get(old_p) == Some(&(old_idx as u32));
                let line = &self.lines[scan_idx];
                let now_def = ref_defs.step(line, || &text[line.source()]).is_some();
                if now_def == was_def {
                    break;
                }
                if was_def {
                    old_p += 1;
                }
                if now_def {
                    new_local_defs.push(scan_idx as u32);
                }
                scan_idx += 1;
            }
            if line_delta != 0 {
                for idx in &mut ref_index.def_lines[old_p..] {
                    *idx = (*idx as isize + line_delta) as u32;
                }
            }
            let def_window_changed = def_p_start != old_p || !new_local_defs.is_empty();
            if def_window_changed {
                ref_index
                    .def_lines
                    .splice(def_p_start..old_p, new_local_defs);
                let (new_links, new_footnotes) =
                    rich::rebuild_ref_maps_from_def_lines(&self.lines, text, &ref_index.def_lines);
                if new_links != ref_index.links || new_footnotes != ref_index.footnotes {
                    // A URL edit changes link targets but leaves wrapping and
                    // table measurements valid if the same labels resolve.
                    if new_footnotes != ref_index.footnotes
                        || new_links.len() != ref_index.links.len()
                        || new_links
                            .keys()
                            .any(|key| !ref_index.links.contains_key(key))
                    {
                        self.meta.reference_generation = next_generation();
                    }
                    ref_index.links = new_links;
                    ref_index.footnotes = new_footnotes;
                    clear_inline_cache = true;
                }
            }
        } else if line_delta != 0 && !ref_index.def_lines.is_empty() {
            let p = ref_index
                .def_lines
                .partition_point(|&idx| (idx as usize) < restart + removed);
            for idx in &mut ref_index.def_lines[p..] {
                *idx = (*idx as isize + line_delta) as u32;
            }
        }

        if clear_inline_cache {
            // `&mut self`: no lock needed, and a poisoned cache is still
            // cleared rather than left holding stale lines.
            self.meta
                .inline_cache
                .get_mut()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            self.meta
                .inline_cache_nonempty
                .store(false, std::sync::atomic::Ordering::Relaxed);
        } else if cache_nonempty {
            let mut new_inv_start = dirty_new_start.saturating_sub(1);
            while new_inv_start > 0
                && dirty_new_start - new_inv_start <= MAX_SOFT_RUN_LINES
                && could_be_para_continuation(
                    &self.lines[new_inv_start - 1],
                    &self.lines[new_inv_start],
                )
            {
                new_inv_start -= 1;
            }
            let mut new_inv_end = dirty_new_end.min(self.lines.len());
            while new_inv_end < self.lines.len()
                && new_inv_end - dirty_new_end <= MAX_SOFT_RUN_LINES
                && new_inv_end > 0
                && could_be_para_continuation(
                    &self.lines[new_inv_end - 1],
                    &self.lines[new_inv_end],
                )
            {
                new_inv_end += 1;
            }
            let new_inv_end_old =
                (new_inv_end as isize - line_delta).max(dirty_old_end as isize) as usize;
            let inv_start = old_inv_start.min(new_inv_start);
            let inv_end_old = old_inv_end.max(new_inv_end_old);

            // If the edited window sits inside one unbroken soft-break chain
            // strictly longer than `MAX_SOFT_RUN_LINES`, no line in the chain
            // can participate in a multi-line soft-break run, so cached
            // standalone parses of untouched neighbors remain valid.
            let in_long_unbroken_chain = if self.lines.is_empty() {
                false
            } else {
                let hi = dirty_new_end.min(self.lines.len() - 1);
                let lo = dirty_new_start.saturating_sub(1).min(hi);
                let inner_connected = ((lo + 1)..=hi).all(|k| {
                    rich::is_soft_para_continuation(&self.lines[k - 1], &self.lines[k], text)
                });
                if inner_connected {
                    let mut c_start = lo;
                    let mut c_end = hi + 1;
                    while c_start > 0
                        && c_end - c_start <= MAX_SOFT_RUN_LINES
                        && rich::is_soft_para_continuation(
                            &self.lines[c_start - 1],
                            &self.lines[c_start],
                            text,
                        )
                    {
                        c_start -= 1;
                    }
                    while c_end < self.lines.len()
                        && c_end - c_start <= MAX_SOFT_RUN_LINES
                        && rich::is_soft_para_continuation(
                            &self.lines[c_end - 1],
                            &self.lines[c_end],
                            text,
                        )
                    {
                        c_end += 1;
                    }
                    c_end - c_start > MAX_SOFT_RUN_LINES
                } else {
                    false
                }
            };

            {
                let cache = self
                    .meta
                    .inline_cache
                    .get_mut()
                    .unwrap_or_else(|e| e.into_inner());
                if in_long_unbroken_chain {
                    let hard_start = dirty_old_start.saturating_sub(1);
                    cache.apply_splice(
                        hard_start,
                        dirty_old_end,
                        inv_start,
                        inv_end_old,
                        dirty_old_end,
                        line_delta,
                    );
                } else {
                    cache.apply_splice(inv_start, inv_end_old, 0, 0, dirty_old_end, line_delta);
                }
                if cache.entries.is_empty() {
                    self.meta
                        .inline_cache_nonempty
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }

        self.meta.checkpoints = checkpoints;
        self.meta.generation = next_generation();
        self.meta.table_line_count = table_line_count;
        self.meta.table_ranges = table_ranges;
        self.meta.image_lines = image_lines;
        self.meta.last_splice = Some((old_generation, restart, removed, inserted));
        self.meta.last_byte_delta = delta;
        self.meta.ref_index = ref_index;
    }

    /// Bring `code_blocks` up to date once `self.lines[window]` holds the
    /// re-parsed lines, the first at `restart_byte`. `resync` says where the
    /// unchanged lines after them started in the old text, the old block open
    /// there (see [`open_code_block_at`]) and how they moved; it is `None`
    /// when everything from the window on was parsed again.
    ///
    /// Only the re-parsed lines are scanned: blocks closed before them stay
    /// and blocks after them only move. The result equals
    /// `code_blocks_of(&self.lines, text_len)`.
    fn update_code_blocks(
        &mut self,
        text_len: usize,
        window: std::ops::Range<usize>,
        restart_byte: usize,
        resync: Option<(usize, Option<OpenCodeBlock>, Shift)>,
    ) {
        let lines = &self.lines;
        let settled = closed_code_blocks_before(&self.code_blocks, restart_byte);
        let mut scan = CodeBlockScan {
            blocks: Vec::new(),
            // Lines before the window are the ones the old blocks came from.
            open: open_code_block_at(&self.code_blocks, lines, restart_byte)
                .map(|block| (block.open, block.quote_depth)),
        };
        for j in window {
            scan.on_line(&lines[j], || {
                let end = lines
                    .get(j + 1)
                    .map_or(text_len, |next| next.source_start());
                LineRange::from_rel(lines[j].source_start()..end)
            });
        }

        let Some((old_tail_byte, old_open, shift)) = resync else {
            self.code_blocks.truncate(settled);
            self.code_blocks.extend(scan.finish(text_len));
            return;
        };
        let mut tail = closed_code_blocks_before(&self.code_blocks, old_tail_byte);
        match (scan.open.take(), old_open) {
            (None, None) => {}
            // Still inside a block: it closes where the old one did.
            (Some((open, depth)), Some(old)) if depth == old.quote_depth => {
                let mut close = old.close;
                shift.line_range(&mut close);
                scan.blocks.push((open, close));
                tail += 1;
            }
            // The parser states agree here, so this is not expected. Fences
            // would pair up differently from here on: start over.
            _ => {
                self.code_blocks = code_blocks_of(lines, text_len);
                return;
            }
        }
        if shift.delta != 0 {
            for (open, close) in &mut self.code_blocks[tail..] {
                shift.line_range(open);
                shift.line_range(close);
            }
        }
        self.code_blocks.splice(settled..tail, scan.blocks);
    }
}

#[inline]
fn line_same_inline_meta(old_line: &ParsedLine, new_line: &ParsedLine) -> bool {
    old_line.kind_tag != KIND_TABLE_ROW
        && old_line.prefix_len == new_line.prefix_len
        && old_line.kind_tag == new_line.kind_tag
        && old_line.quote_depth == new_line.quote_depth
        && old_line.inner_quote_depth == new_line.inner_quote_depth
        && old_line.flags == new_line.flags
        && old_line.kind_data == new_line.kind_data
}

#[inline]
fn line_unchanged_before_edit(
    old_line: &ParsedLine,
    new_line: &ParsedLine,
    old_edit_start: usize,
) -> bool {
    line_same_inline_meta(old_line, new_line)
        && (old_line.source_end as usize) < old_edit_start
        && old_line.source_start == new_line.source_start
        && old_line.source_end == new_line.source_end
}

#[inline]
fn line_unchanged_after_edit(
    old_line: &ParsedLine,
    new_line: &ParsedLine,
    old_edit_end: usize,
    byte_delta: isize,
) -> bool {
    line_same_inline_meta(old_line, new_line)
        && (old_line.source_start as usize) > old_edit_end
        && (old_line.source_start as isize + byte_delta) == new_line.source_start as isize
        && (old_line.source_end as isize + byte_delta) == new_line.source_end as isize
}

/// Lines between checkpoints of the parser state.
pub(crate) const CHECKPOINT_EVERY: usize = 64;

/// What `parse_lines` does with the next line.
pub(crate) enum Step {
    Parse,
    Stop,
}

/// Everything the parse of one line depends on besides the line itself and
/// the lines after it: lets a parse resume in the middle of a document.
/// Rare active-block fields are boxed so checkpoints cost 48 bytes and
/// zero heap allocations for code blocks and up to 3-level nested lists.
#[derive(Clone, Debug, PartialEq)]
pub struct ParseState {
    open_fence: Option<OpenFence>,
    table: Option<Box<DetectedTable>>,
    list_walk: ListWalk,
    /// Open list-item tracker inside a blockquote at the recorded quote depth,
    /// enabling multi-level nested lists inside blockquotes (`> - a` / `>   - b`).
    quote_list_walk: Option<Box<(u8, ListWalk)>>,
    /// Closing line index of an active YAML frontmatter block starting at line 0
    /// (`u32::MAX` = none).
    frontmatter_close: u32,
    tracker: InListOrQuoteTracker,
    /// The previous line ends a block (or there is none): indented code may
    /// start here.
    prev_ends_block: bool,
    /// The previous line was recognized as a Setext heading with this underline.
    setext_underline: bool,
    /// The last non-blank line is code, so an indented line continues it.
    last_content_is_code: bool,
}

const _: () = assert!(std::mem::size_of::<ParseState>() == 48);

impl Default for ParseState {
    fn default() -> Self {
        Self {
            open_fence: None,
            table: None,
            list_walk: ListWalk::default(),
            quote_list_walk: None,
            frontmatter_close: u32::MAX,
            tracker: InListOrQuoteTracker::default(),
            prev_ends_block: true,
            setext_underline: false,
            last_content_is_code: false,
        }
    }
}

fn next_generation() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Fenced code blocks `(opening line incl. ending, closing line incl.
/// ending)`; an unclosed fence runs to the end of the document.
fn code_blocks_of(lines: &[ParsedLine], text_len: usize) -> Vec<(LineRange, LineRange)> {
    let mut scan = CodeBlockScan::default();
    for (j, line) in lines.iter().enumerate() {
        scan.on_line(line, || {
            let end = lines
                .get(j + 1)
                .map_or(text_len, |next| next.source_start());
            LineRange::from_rel(line.source_start()..end)
        });
    }
    scan.finish(text_len)
}

/// A fenced code block that is open at some line, and where it closes.
#[derive(Clone, Copy)]
struct OpenCodeBlock {
    open: LineRange,
    close: LineRange,
    /// Blockquote depth of its opening line.
    quote_depth: u8,
}

/// How many of `blocks` a line starting before `byte` closed.
#[inline]
fn closed_code_blocks_before(blocks: &[(LineRange, LineRange)], byte: usize) -> usize {
    blocks.partition_point(|(_, close)| (close.start as usize) < byte)
}

/// The block that a [`CodeBlockScan`] has open when it reaches the line
/// starting at `byte`. `lines` must be the ones `blocks` came from, at least
/// up to that line.
fn open_code_block_at(
    blocks: &[(LineRange, LineRange)],
    lines: &[ParsedLine],
    byte: usize,
) -> Option<OpenCodeBlock> {
    let &(open, close) = blocks.get(closed_code_blocks_before(blocks, byte))?;
    if open.start as usize >= byte {
        return None;
    }
    let at = lines.partition_point(|l| l.source_start < open.start);
    Some(OpenCodeBlock {
        open,
        close,
        quote_depth: lines.get(at).map_or(0, |l| l.quote_depth),
    })
}

/// Pairs fenced code block opening and closing lines, one line at a time.
/// Shared by [`ParseExtras`] (full parse) and [`code_blocks_of`]
/// (incremental parse) so both apply one rule.
#[derive(Default)]
struct CodeBlockScan {
    blocks: Vec<(LineRange, LineRange)>,
    /// Open fence's line (incl. ending) and its blockquote depth.
    open: Option<(LineRange, u8)>,
}

impl CodeBlockScan {
    /// `with_ending` gives the line's source range including its line ending.
    #[inline]
    fn on_line(&mut self, line: &ParsedLine, with_ending: impl FnOnce() -> LineRange) {
        let kind = line.kind();
        if let Some((_, qdepth)) = self.open {
            let still_in_quoted_fence = qdepth > 0
                && line.quote_depth == qdepth
                && matches!(
                    kind,
                    LineKind::CodeLine | LineKind::CodeFence { opening: false, .. }
                );
            if qdepth > 0 && !still_in_quoted_fence {
                self.close_empty_at(line.source_start);
            }
        }
        if let LineKind::CodeFence { opening, .. } = kind {
            if opening {
                self.close_empty_at(line.source_start);
                self.open = Some((with_ending(), line.quote_depth));
            } else if let Some((open_range, _)) = self.open.take() {
                self.blocks.push((open_range, with_ending()));
            }
        }
    }

    /// Closes the open block, if any, with an empty closing range at `at`.
    #[inline]
    fn close_empty_at(&mut self, at: u32) {
        if let Some((open_range, _)) = self.open.take() {
            self.blocks.push((open_range, LineRange::new(at, at)));
        }
    }

    /// An unclosed fence runs to the end of the text.
    fn finish(mut self, text_len: usize) -> Vec<(LineRange, LineRange)> {
        self.close_empty_at(u32::try_from(text_len).unwrap_or(u32::MAX));
        self.blocks
    }
}

/// Groups consecutive table lines into line ranges, one line at a time.
/// Shared by [`ParseExtras`] (full parse) and [`table_ranges_of`]
/// (incremental parse) so both apply one rule.
#[derive(Default)]
struct TableRangeScan {
    ranges: Vec<std::ops::Range<usize>>,
    open_start: Option<usize>,
}

impl TableRangeScan {
    #[inline]
    fn on_line(&mut self, idx: usize, line: &ParsedLine) {
        let is_table = matches!(
            line.kind(),
            LineKind::TableRow { .. } | LineKind::TableDelimiter
        );
        match (self.open_start, is_table) {
            (None, true) => self.open_start = Some(idx),
            (Some(s), false) => {
                self.ranges.push(s..idx);
                self.open_start = None;
            }
            _ => {}
        }
    }

    fn finish(mut self, line_count: usize) -> Vec<std::ops::Range<usize>> {
        if let Some(s) = self.open_start.take() {
            self.ranges.push(s..line_count);
        }
        self.ranges
    }
}

/// Parse one or more leading blockquote `>` markers on `line`.
/// Returns `(depth, prefix_byte_len)` if the outermost `>` has at most
/// `max_first_indent` leading columns. Subsequent nested `>` markers allow up
/// to 3 columns of leading indent each.
pub fn strip_blockquote_markers(line: &str, max_first_indent: usize) -> Option<(u8, usize)> {
    let (indent_bytes, indent_cols) = split_indent(line);
    if indent_cols > max_first_indent {
        return None;
    }
    let after = &line[indent_bytes..];
    if !after.starts_with('>') {
        return None;
    }
    let space = usize::from(matches!(after.as_bytes().get(1), Some(b' ' | b'\t')));
    let mut pos = indent_bytes + 1 + space;
    let mut depth = 1u8;
    loop {
        let rest = &line[pos..];
        let (sub_bytes, sub_cols) = split_indent(rest);
        if sub_cols > 3 {
            break;
        }
        let sub_after = &rest[sub_bytes..];
        if !sub_after.starts_with('>') {
            break;
        }
        let sub_space = usize::from(matches!(sub_after.as_bytes().get(1), Some(b' ' | b'\t')));
        pos += sub_bytes + 1 + sub_space;
        depth = depth.saturating_add(1);
    }
    Some((depth, pos))
}

/// Strip up to `max_depth` leading blockquote `>` markers from `line` (each
/// allowing up to 3 columns of indent and one optional space/tab). Returns
/// `(stripped_depth, prefix_byte_len)` if at least one marker was stripped.
fn strip_exact_blockquote_markers(line: &str, max_depth: u8) -> Option<(u8, usize)> {
    if max_depth == 0 {
        return None;
    }
    let mut pos = 0usize;
    let mut depth = 0u8;
    while depth < max_depth {
        let rest = &line[pos..];
        let (sub_bytes, sub_cols) = split_indent(rest);
        if sub_cols > 3 {
            break;
        }
        let sub_after = &rest[sub_bytes..];
        if !sub_after.starts_with('>') {
            break;
        }
        let sub_space = usize::from(matches!(sub_after.as_bytes().get(1), Some(b' ' | b'\t')));
        pos += sub_bytes + 1 + sub_space;
        depth += 1;
    }
    (depth > 0).then_some((depth, pos))
}

/// Byte length of the outermost `>` marker (with up to 3 columns of indent and
/// optional trailing space/tab) on `line`.
pub fn strip_first_blockquote_marker_end(line: &str) -> Option<usize> {
    let (indent_bytes, indent_cols) = split_indent(line);
    if indent_cols > 3 {
        return None;
    }
    let after = &line[indent_bytes..];
    if !after.starts_with('>') {
        return None;
    }
    let space = usize::from(matches!(after.as_bytes().get(1), Some(b' ' | b'\t')));
    Some(indent_bytes + 1 + space)
}

/// Given a blockquote prefix slice (such as `"> > "` or `">   > "`), return
/// the byte offset of the start of its innermost `>` marker (including any
/// leading spaces/tabs before that `>`).
pub fn strip_last_blockquote_marker_start(prefix: &str) -> Option<usize> {
    let gt = prefix.rfind('>')?;
    let mut start = gt;
    while start > 0 && matches!(prefix.as_bytes()[start - 1], b' ' | b'\t') {
        start -= 1;
    }
    // If the whitespace right before `gt` belongs to the previous `>`'s single
    // separator space (e.g. `"> >"` where `gt == 2` and byte 1 is `' '`), keep
    // that separator space on the outer quote!
    if start > 0 && prefix.as_bytes()[start - 1] == b'>' && gt - start >= 1 {
        start += 1;
    }
    Some(start)
}

/// Line-relative trimmed language range for a non-strict (list/quote) code fence.
fn trimmed_fence_lang_range(line: &str, marker: u8) -> LineRange {
    let bytes = line.as_bytes();
    let trimmed = line.trim();
    let trim_start = trimmed.as_ptr() as usize - line.as_ptr() as usize;
    let mut info_start = trim_start;
    if marker == b'`' {
        info_start += 3;
    } else {
        while info_start < bytes.len() && bytes[info_start] == b'~' {
            info_start += 1;
        }
    }
    let trimmed_info = line[info_start..trim_start + trimmed.len()].trim();
    if trimmed_info.is_empty() {
        LineRange::new(0, 0)
    } else {
        let s = trimmed_info.as_ptr() as usize - line.as_ptr() as usize;
        LineRange::new(s as u32, (s + trimmed_info.len()) as u32)
    }
}

/// Single-pass side-table accumulator fused into [`parse_lines`] during full
/// [`parse_document`] runs, eliminating four post-parse linear passes over all
/// lines. Each table uses the same per-line rule as the incremental path
/// (`code_blocks_of`, `table_ranges_of`, `is_image_candidate_line`, and the
/// reference-definition scan in `apply_edit`); `parse_document` checks they
/// agree in debug builds.
#[derive(Default)]
struct ParseExtras {
    code_blocks: CodeBlockScan,
    table_ranges: TableRangeScan,
    image_lines: Vec<u32>,
    ref_index: RefIndex,
    ref_defs: rich::RefDefScan,
    has_dollar_lines: bool,
    has_math_fences: bool,
}

impl ParseExtras {
    #[inline]
    fn on_line(
        &mut self,
        idx: usize,
        line: &ParsedLine,
        sline: SourceLine<'_>,
        after_indent: &str,
    ) {
        self.code_blocks
            .on_line(line, || LineRange::from_rel(sline.start..sline.end));
        self.table_ranges.on_line(idx, line);
        if is_image_line(line, after_indent) {
            self.image_lines.push(idx as u32);
        }
        if !self.has_dollar_lines
            && line.has_inline_triggers()
            && memchr::memchr(b'$', sline.text.as_bytes()).is_some()
        {
            self.has_dollar_lines = true;
        }
        if !self.has_math_fences {
            if let LineKind::CodeFence {
                lang,
                opening: true,
            } = line.kind()
            {
                if lang.start < lang.end
                    && sline
                        .text
                        .get(lang.start as usize..lang.end as usize)
                        .is_some_and(super::math::is_math_fence)
                {
                    self.has_math_fences = true;
                }
            }
        }
        match self.ref_defs.step(line, || sline.text) {
            Some(rich::RefDef::Footnote(label)) => {
                self.ref_index.footnotes.insert(label);
                self.ref_index.def_lines.push(idx as u32);
            }
            Some(rich::RefDef::Link(label, url)) => {
                self.ref_index
                    .links
                    .entry(label)
                    .or_insert_with(|| Arc::from(url));
                self.ref_index.def_lines.push(idx as u32);
            }
            None => {}
        }
    }

    fn finish(mut self, line_count: usize, text_len: usize) -> FinishedExtras {
        self.ref_index.def_lines.shrink_to_fit();
        (
            self.code_blocks.finish(text_len),
            self.table_ranges.finish(line_count),
            self.image_lines,
            self.ref_index,
            self.has_dollar_lines,
            self.has_math_fences,
        )
    }
}

/// Debug-only check that the side tables built during a full parse match
/// what the incremental path's functions compute from the parsed lines, so
/// tests catch the two paths drifting apart.
#[cfg(debug_assertions)]
fn debug_check_side_tables(
    lines: &[ParsedLine],
    text: &str,
    code_blocks: &[(LineRange, LineRange)],
    table_ranges: &[std::ops::Range<usize>],
    image_lines: &[u32],
    ref_index: &RefIndex,
) {
    debug_assert_eq!(code_blocks, code_blocks_of(lines, text.len()));
    debug_assert_eq!(table_ranges, table_ranges_of(lines));
    let images: Vec<u32> = (0..lines.len())
        .filter(|&i| is_image_candidate_line(&lines[i], text))
        .map(|i| i as u32)
        .collect();
    debug_assert_eq!(image_lines, images);
    let mut ref_defs = rich::RefDefScan::default();
    let def_lines: Vec<u32> = (0..lines.len())
        .filter(|&i| {
            let line = &lines[i];
            ref_defs.step(line, || &text[line.source()]).is_some()
        })
        .map(|i| i as u32)
        .collect();
    debug_assert_eq!(ref_index.def_lines, def_lines);
    let (links, footnotes) = rich::rebuild_ref_maps_from_def_lines(lines, text, &def_lines);
    debug_assert_eq!(ref_index.links, links);
    debug_assert_eq!(ref_index.footnotes, footnotes);
}

type FinishedExtras = (
    Vec<(LineRange, LineRange)>,
    Vec<std::ops::Range<usize>>,
    Vec<u32>,
    RefIndex,
    bool,
    bool,
);

/// Fast equivalent of `line.trim().starts_with("```")` / `"~~~"` using the
/// pre-split indent slice and first non-space/tab byte.
#[inline]
fn trimmed_starts_with_triple(after_indent: &str, first_byte: Option<u8>, marker: u8) -> bool {
    match first_byte {
        Some(b) if b == marker => {
            let bytes = after_indent.as_bytes();
            bytes.len() >= 3 && bytes[1] == marker && bytes[2] == marker
        }
        Some(b) if !(b' '..0x80).contains(&b) => {
            let t = after_indent.trim_start().as_bytes();
            t.len() >= 3 && t[0] == marker && t[1] == marker && t[2] == marker
        }
        _ => false,
    }
}

/// Parse `raw_lines` (line `base` of the document first) onto `lines`,
/// recording table metadata/rows into `tables` and `table_rows`.
/// `on_line` sees each line's index, start byte and the state before it, and
/// can stop the parse there; the return value is then that line's position
/// in `raw_lines`.
#[allow(clippy::too_many_arguments)]
fn parse_lines(
    raw_lines: &mut LineSource<'_>,
    base: usize,
    state: &mut ParseState,
    lines: &mut Vec<ParsedLine>,
    tables: &mut Vec<TableMeta>,
    table_rows: &mut TableRows,
    mut extras: Option<&mut ParseExtras>,
    mut on_line: impl FnMut(usize, usize, &ParseState) -> Step,
) -> Option<usize> {
    debug_assert!(state.table.is_none());
    let mut local = 0usize;
    let mut header_cells_scratch: Vec<std::ops::Range<usize>> = Vec::new();
    let mut cell_ranges_scratch: Vec<std::ops::Range<usize>> = Vec::new();
    let mut has_pending_header_cells = false;
    while let Some(sline) = raw_lines.next_line() {
        let cur_local = local;
        local += 1;
        let i = base + cur_local;
        // A table that ended above this line is gone: the next table check
        // runs either way, and dropping it keeps states comparable.
        if state.table.as_ref().is_some_and(|t| i > t.last) {
            state.table = None;
        }
        match on_line(i, sline.start, &*state) {
            Step::Parse => {}
            Step::Stop => return Some(cur_local),
        }
        let ParseState {
            tracker: list_quote_tracker,
            open_fence,
            table,
            list_walk,
            quote_list_walk,
            frontmatter_close,
            prev_ends_block,
            setext_underline,
            last_content_is_code,
        } = &mut *state;
        let line = sline.text;
        let line_start = sline.start;
        let line_end = line_start + line.len();
        let line_source = line_start..line_end;
        let (indent_bytes, indent_cols) = split_indent(line);
        let after_indent = &line[indent_bytes..];
        let first_byte = after_indent.as_bytes().first().copied();
        let is_blank = match first_byte {
            None => true,
            Some(b) if b > b' ' && b < 0x80 => false,
            Some(_) => after_indent.trim().is_empty(),
        };
        macro_rules! push_line {
            ($line:expr) => {{
                let p = $line;
                let k = p.kind();
                if p.quote_depth > 0 {
                    list_quote_tracker.push(LineKind::Blockquote);
                } else {
                    *quote_list_walk = None;
                    list_quote_tracker.push(k);
                }
                *prev_ends_block = matches!(
                    k,
                    LineKind::Empty
                        | LineKind::Heading { .. }
                        | LineKind::SetextUnderline
                        | LineKind::HorizontalRule
                        | LineKind::Frontmatter { .. }
                        | LineKind::CodeLine
                        | LineKind::CodeFence { opening: false, .. }
                );
                if !matches!(k, LineKind::Empty) {
                    *last_content_is_code = matches!(k, LineKind::CodeLine);
                }
                if let Some(ex) = extras.as_deref_mut() {
                    ex.on_line(i, &p, sline, after_indent);
                }
                lines.push(p);
            }};
        }

        if std::mem::take(setext_underline) {
            list_walk.note_block_for(line, indent_cols, is_blank);
            push_line!(ParsedLine::new(
                line_source,
                line.len() as u32,
                0,
                0,
                true,
                false,
                LineKind::SetextUnderline,
                line.len() as u32,
            ));
            continue;
        }

        // YAML frontmatter at line 0 (`---\n...\n---`).
        if i == 0 && *frontmatter_close == u32::MAX {
            if let Some(fm) = detect_frontmatter(raw_lines.text) {
                *frontmatter_close = fm.close_line.min(u32::MAX as usize - 1) as u32;
                list_walk.note_block_for(line, indent_cols, is_blank);
                push_line!(ParsedLine::new(
                    line_source,
                    0,
                    0,
                    0,
                    false,
                    false,
                    LineKind::Frontmatter { delimiter: true },
                    line.len() as u32,
                ));
                continue;
            }
        } else if *frontmatter_close != u32::MAX {
            let close = *frontmatter_close as usize;
            if i <= close {
                let delimiter = i == close;
                if delimiter {
                    *frontmatter_close = u32::MAX;
                }
                list_walk.note_block_for(line, indent_cols, is_blank);
                push_line!(ParsedLine::new(
                    line_source,
                    0,
                    0,
                    0,
                    false,
                    false,
                    LineKind::Frontmatter { delimiter },
                    line.len() as u32,
                ));
                continue;
            }
            *frontmatter_close = u32::MAX;
        }

        // Top-level and quoted fences must match the opening marker and
        // length. Plain list fences keep the trimmed-marker rule.
        if let Some(fence) = *open_fence {
            let fence_qdepth = fence.quote_depth;
            if fence_qdepth > 0 {
                // The first quote marker must still be inside the same item.
                // Subsequent markers use the normal three-column allowance.
                let prefix = (fence.list_col()..=fence.list_col() + 3)
                    .contains(&indent_cols)
                    .then(|| strip_exact_blockquote_markers(after_indent, fence_qdepth))
                    .flatten()
                    .filter(|&(depth, _)| depth == fence_qdepth);
                if let Some((_, len)) = prefix {
                    list_walk.note_block_for(line, indent_cols, is_blank);
                    let q_len = indent_bytes + len;
                    let inner = &line[q_len..];
                    let in_list = fence.list_col() > 0;
                    let mut parsed = if is_closing_fence(inner, fence.marker(), fence.len(), 3) {
                        *open_fence = None;
                        fence_marker_line(
                            line_source,
                            line,
                            LineRange::new(0, 0),
                            false,
                            fence_qdepth,
                        )
                    } else {
                        let strip = q_len + prefix_through_column(inner, fence.indent());
                        code_content_line(line_source, line, strip, fence_qdepth)
                    };
                    if in_list {
                        parsed.inner_quote_depth = fence_qdepth;
                    }
                    push_line!(parsed);
                    continue;
                }
                // The enclosing blockquote ended before a closing fence; close
                // the quoted fence and parse this line normally.
                *open_fence = None;
                *last_content_is_code = false;
            } else {
                list_walk.note_block_for(line, indent_cols, is_blank);
                let closes = if fence.strict() {
                    first_byte == Some(fence.marker())
                        && indent_cols <= 3
                        && is_closing_fence(line, fence.marker(), fence.len(), 3)
                } else {
                    trimmed_starts_with_triple(after_indent, first_byte, fence.marker())
                };
                if closes {
                    *open_fence = None;
                    let parsed =
                        fence_marker_line(line_source, line, LineRange::new(0, 0), false, 0);
                    push_line!(parsed);
                } else {
                    let strip = if fence.strict() && fence.indent() > 0 {
                        prefix_through_column(line, fence.indent())
                    } else {
                        0
                    };
                    let parsed = code_content_line(line_source, line, strip, 0);
                    push_line!(parsed);
                }
                continue;
            }
        }
        let open_top = if !list_quote_tracker.is_in_list_or_quote()
            && indent_cols <= 3
            && matches!(first_byte, Some(b'`' | b'~'))
        {
            strict_fence_open_at(line, indent_bytes)
        } else {
            None
        };
        if let Some((marker, len, indent, lang)) = open_top {
            list_walk.note_block_for(line, indent_cols, is_blank);
            *open_fence = Some(OpenFence::new(true, marker, len, indent, 0, 0));
            let parsed = fence_marker_line(line_source, line, lang, true, 0);
            push_line!(parsed);
            continue;
        }
        // Indented code: four or more columns at document level. It cannot
        // interrupt a paragraph, so the line before must end a block (or be
        // indented code itself); after paragraph, list or quote text the line
        // is a lazy continuation. Inside a list item the indent belongs to
        // the item. The first four columns are hidden like a fence's indent.
        let after_block = *prev_ends_block;
        // `\t- foo` stays a list item, as `take_list` accepts it (red parity).
        let indented_code = after_block
            && indent_cols >= 4
            && !is_blank
            && list_walk.thematic_parent_col_for(indent_cols) == 0
            && !(single_tab_marker(line) && scan_list_marker_pre(line, indent_bytes).is_some());
        // Inside an indented code block (blank lines included, even after a
        // list or quote) a ```` line continues indented code instead of
        // falling through to the trimmed fence rules below.
        if indented_code && *last_content_is_code {
            list_walk.note_block_for(line, indent_cols, false);
            let strip = prefix_through_column(line, 4);
            let parsed = code_content_line(line_source, line, strip, 0);
            push_line!(parsed);
            continue;
        }

        if list_quote_tracker.is_in_list_or_quote() {
            if trimmed_starts_with_triple(after_indent, first_byte, b'`') {
                list_walk.note_block_for(line, indent_cols, is_blank);
                let lang = trimmed_fence_lang_range(line, b'`');
                *open_fence = Some(OpenFence::new(false, b'`', 3, 0, 0, 0));
                let parsed = fence_marker_line(line_source, line, lang, true, 0);
                push_line!(parsed);
                continue;
            }
            // A tilde fence in a list item or quote follows the same trimmed rule
            // as a backtick one there. At document level a tilde line indented
            // four columns is indented code, not a fence.
            if trimmed_starts_with_triple(after_indent, first_byte, b'~') {
                list_walk.note_block_for(line, indent_cols, is_blank);
                let lang = trimmed_fence_lang_range(line, b'~');
                *open_fence = Some(OpenFence::new(false, b'~', 3, 0, 0, 0));
                let parsed = fence_marker_line(line_source, line, lang, true, 0);
                push_line!(parsed);
                continue;
            }
        }

        if is_blank {
            list_walk.note_blank();
            push_line!(ParsedLine::new(
                line_source,
                0,
                0,
                0,
                false,
                false,
                LineKind::Empty,
                line.len() as u32,
            ));
            continue;
        }

        if indented_code {
            list_walk.note_block_for(line, indent_cols, false);
            let strip = prefix_through_column(line, 4);
            let parsed = code_content_line(line_source, line, strip, 0);
            push_line!(parsed);
            continue;
        }

        // Horizontal rule: exact `---`, `***`, or `___`, indent 0–3 past the
        // open list item (document level rejects four spaces and a tab).
        if matches!(first_byte, Some(b'-' | b'*' | b'_'))
            && exact_thematic_break_pre(
                after_indent,
                indent_cols,
                list_walk.thematic_parent_col_for(indent_cols),
            )
        {
            list_walk.note_block_for(line, indent_cols, false);
            push_line!(ParsedLine::new(
                line_source,
                line.len() as u32,
                0,
                0,
                !line.is_empty(),
                false,
                LineKind::HorizontalRule,
                line.len() as u32,
            ));
            continue;
        }

        // Table rows. Detection starts only on a line the fence walk did not
        // consume, and the block follows the delimiter row's column shape.
        if table.is_none() && indent_cols < 4 && memchr::memchr(b'|', line.as_bytes()).is_some() {
            let delim = raw_lines.peek_next();
            *table = table_block(
                sline,
                delim,
                raw_lines.text,
                cur_local,
                list_quote_tracker.is_in_list_or_quote(),
                &mut header_cells_scratch,
            )
            .map(|block| {
                has_pending_header_cells = true;
                let row_count = block.last - cur_local;
                let cols = block.alignments.len();
                // Every stored cell takes at least one byte of the table's text.
                let max_cells = row_count
                    .saturating_mul(cols)
                    .min(block.last_byte_end - sline.start);
                table_rows.reserve(row_count, max_cells * 2);
                let alignments: Arc<[TableColumnAlign]> = block.alignments.into();
                let source = sline.start..block.last_byte_end;
                tables.push(TableMeta {
                    alignments: Arc::clone(&alignments),
                    source: LineRange::from_rel(source.clone()),
                });
                Box::new(DetectedTable {
                    first: i,
                    last: base + block.last,
                    delimiter: base + block.delimiter,
                    source,
                    alignments,
                })
            });
        }
        if let Some(tbl) = table.as_ref().filter(|tbl| i >= tbl.first && i <= tbl.last) {
            list_walk.note_block_for(line, indent_cols, false);
            if i == tbl.delimiter {
                has_pending_header_cells = false;
                push_line!(ParsedLine::new(
                    line_source,
                    line.len() as u32,
                    0,
                    0,
                    !line.is_empty(),
                    false,
                    LineKind::TableDelimiter,
                    line.len() as u32,
                ));
                continue;
            } else {
                let is_header = i == tbl.first;
                let cols = tbl.alignments.len();
                let cells: &[std::ops::Range<usize>] = if is_header && has_pending_header_cells {
                    has_pending_header_cells = false;
                    &header_cells_scratch
                } else {
                    table_cell_ranges_into(line, &mut cell_ranges_scratch);
                    &cell_ranges_scratch
                };
                let line_len_u32 = line.len() as u32;
                let table_index = (tables.len() - 1) as u32;
                let cells = &cells[..cells.len().min(cols)];
                let stored = cells.len();
                let (row_index, ranges) = table_rows.push_row(table_index, cols, stored);
                let mut has_triggers = false;
                for (col, raw) in cells.iter().enumerate() {
                    let cell_slice = &line[raw.clone()];
                    let lead = usize::from(cell_slice.starts_with(' '));
                    let rem = &cell_slice[lead..];
                    let trail = usize::from(rem.ends_with(' '));
                    let c_start_rel = raw.start + lead;
                    let c_end_rel = raw.end - trail;
                    ranges[col] = LineRange::from_rel(c_start_rel..c_end_rel);
                    ranges[stored + col] = LineRange::from_rel(raw.clone());
                    if !has_triggers && c_end_rel > c_start_rel {
                        let inner_trimmed =
                            line[c_start_rel..c_end_rel].trim_start_matches([' ', '\t']);
                        if !inner_trimmed.is_empty() && !is_plain_inline(inner_trimmed) {
                            has_triggers = true;
                        }
                    }
                }
                push_line!(ParsedLine::new(
                    line_source,
                    0,
                    0,
                    0,
                    false,
                    has_triggers,
                    LineKind::TableRow {
                        is_header,
                        row_index,
                    },
                    line_len_u32,
                ));
                continue;
            }
        }

        if first_byte == Some(b'#') && indent_cols <= 3 {
            if let Some((level, content)) = atx_display_content_range_at(line, indent_bytes) {
                list_walk.note_block_for(line, indent_cols, false);
                let inner_trimmed =
                    line[content.start..content.end].trim_start_matches([' ', '\t']);
                let has_triggers = !inner_trimmed.is_empty() && !is_plain_inline(inner_trimmed);
                push_line!(ParsedLine::new(
                    line_source,
                    content.start as u32,
                    0,
                    0,
                    content.start > 0,
                    has_triggers,
                    LineKind::Heading { level },
                    content.end as u32,
                ));
                continue;
            }
        }

        // Determine block kind & prefix length
        let mut kind = LineKind::Paragraph;
        let mut prefix_len = 0usize;
        let mut quote_depth = 0u8;
        let mut inner_quote_depth = 0u8;
        let mut content_end = line.len();

        if let Some(item) =
            list_walk.take_list_pre(line, indent_bytes, indent_cols, first_byte, false)
        {
            *quote_list_walk = None;
            let checkbox_offset = item
                .task
                .as_ref()
                .and_then(|task| u16::try_from(task.checkbox_at).ok())
                .filter(|&off| off != u16::MAX)
                .unwrap_or(u16::MAX);
            kind = LineKind::ListItem {
                ordered: item.ordered,
                number: item.number.min(u32::MAX as usize) as u32,
                task: item.task.as_ref().map(|task| task.checked),
                indent_cols: indent_cols.min(u16::MAX as usize) as u16,
                checkbox_offset,
            };
            prefix_len = item.prefix_end();
            // Blockquote inside a list item (`- > quote`, `1. > quote`).
            if item.task.is_none() {
                if let Some((depth, q_len)) = strip_blockquote_markers(&line[prefix_len..], 3) {
                    quote_depth = depth;
                    inner_quote_depth = depth;
                    prefix_len += q_len;
                    list_walk.set_paragraph(false);
                    let list_col = column_at(line, item.marker_end);
                    if let Some((fence, parsed)) =
                        quoted_fence_open(sline, prefix_len, depth, list_col)
                    {
                        *open_fence = Some(fence);
                        push_line!(parsed);
                        continue;
                    }
                }
            }
        } else if let Some((depth, q_len)) = (first_byte == Some(b'>'))
            .then(|| list_walk.thematic_parent_col_for(indent_cols) + 3)
            .filter(|&max_indent| indent_cols <= max_indent)
            .and_then(|max_indent| strip_blockquote_markers(line, max_indent))
        {
            // If the marker check and the strip ever disagree, the line falls
            // through to the branches below instead of aborting the app.
            list_walk.note_block_for(line, indent_cols, false);
            quote_depth = depth;
            if quote_list_walk.as_deref().is_some_and(|(d, _)| *d != depth) {
                *quote_list_walk = None;
            }
            let inner = &line[q_len..];
            let list_col = list_walk.thematic_parent_col_for(indent_cols);
            if list_col > 0 {
                inner_quote_depth = depth;
            }
            if let Some((fence, parsed)) = quoted_fence_open(sline, q_len, depth, list_col) {
                *quote_list_walk = None;
                *open_fence = Some(fence);
                push_line!(parsed);
                continue;
            } else if let Some((level, content)) = atx_display_content_range(inner) {
                if let Some((_, qlw)) = quote_list_walk.as_deref_mut() {
                    qlw.note_block(inner);
                }
                kind = LineKind::Heading { level };
                prefix_len = q_len + content.start;
                content_end = q_len + content.end;
            } else if exact_thematic_break(
                inner,
                quote_list_walk
                    .as_deref()
                    .map_or(0, |(_, qlw)| qlw.thematic_parent_col(inner)),
            ) {
                if let Some((_, qlw)) = quote_list_walk.as_deref_mut() {
                    qlw.note_block(inner);
                }
                push_line!(ParsedLine::new(
                    line_source,
                    line.len() as u32,
                    quote_depth,
                    inner_quote_depth,
                    !line.is_empty(),
                    false,
                    LineKind::HorizontalRule,
                    line.len() as u32,
                ));
                continue;
            } else if inner.trim().is_empty() {
                if let Some((_, qlw)) = quote_list_walk.as_deref_mut() {
                    qlw.note_blank();
                }
                kind = LineKind::Blockquote;
                prefix_len = q_len;
            } else {
                let (_, qlw) = &mut **quote_list_walk
                    .get_or_insert_with(|| Box::new((depth, ListWalk::default())));
                if let Some(item) = qlw.take_list(inner) {
                    // These quote markers precede this nested list marker.
                    inner_quote_depth = 0;
                    let checkbox_offset = item
                        .task
                        .as_ref()
                        .and_then(|task| u16::try_from(q_len + task.checkbox_at).ok())
                        .filter(|&off| off != u16::MAX)
                        .unwrap_or(u16::MAX);
                    kind = LineKind::ListItem {
                        ordered: item.ordered,
                        number: item.number.min(u32::MAX as usize) as u32,
                        task: item.task.as_ref().map(|task| task.checked),
                        indent_cols: split_indent(inner).1.min(u16::MAX as usize) as u16,
                        checkbox_offset,
                    };
                    prefix_len = q_len + item.prefix_end();
                } else {
                    qlw.note_paragraph();
                    kind = LineKind::Blockquote;
                    prefix_len = q_len;
                }
            }
        } else {
            // A single paragraph line followed by an underline is a heading.
            // Fences, tables, lists, and quotes were handled above.
            let setext = if after_block
                && indent_cols <= 3
                && list_walk.thematic_parent_col_for(indent_cols) == 0
            {
                raw_lines
                    .peek_next()
                    .and_then(|next| setext_underline_level(next.text))
                    .filter(|_| {
                        !(first_byte == Some(b'<') && is_html_block_start(after_indent))
                            && !(first_byte == Some(b'[') && after_indent.contains("]:"))
                    })
            } else {
                None
            };
            if let Some(level) = setext {
                kind = LineKind::Heading { level };
                prefix_len = indent_bytes;
                *setext_underline = true;
                list_walk.note_block_for(line, indent_cols, false);
            } else {
                list_walk.note_paragraph();
            }
        }

        let body = &line[prefix_len..content_end];
        let has_triggers = match kind {
            LineKind::Heading { .. } => {
                let body_trimmed = body.trim_start_matches([' ', '\t']);
                !body_trimmed.is_empty() && !is_plain_inline(body_trimmed)
            }
            _ => !body.is_empty() && has_inline_or_multiline_triggers(body),
        };
        push_line!(ParsedLine::new(
            line_source,
            prefix_len as u32,
            quote_depth,
            inner_quote_depth,
            prefix_len > 0,
            has_triggers,
            kind,
            content_end as u32,
        ));
    }
    None
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod incremental_tests;

#[cfg(test)]
mod parallel_and_layout_tests {
    use super::*;

    #[test]
    fn parsed_line_size_stays_compact() {
        assert_eq!(std::mem::size_of::<ParsedLine>(), 24);
        assert_eq!(std::mem::size_of::<ParseState>(), 48);
    }

    #[test]
    fn lazy_inline_cache_handles_multiline_plain_middle_line_and_eviction() {
        let mut doc_text = String::from("**bold start\nplain middle line\nbold end**\n\n");
        for i in 0..700 {
            doc_text.push_str(&format!("Line {i} with **bold** and *italic*\n"));
        }
        let doc = parse_document(&doc_text);
        // Middle line has no trigger bytes of its own, yet receives bold style
        // from the enclosing 3-line soft-break span.
        assert!(!doc.lines[1].has_inline_triggers());
        let middle = doc.resolve_line(1, &doc_text);
        assert_eq!(middle.display_text(&doc_text), "plain middle line");
        assert!(middle.styled_segments().iter().any(|s| s.bold()));

        // Resolving > INLINE_CACHE_MAX lines keeps the cache strictly bounded.
        for i in 0..doc.lines.len() {
            let _ = doc.resolve_line(i, &doc_text);
        }
        let cached = doc.meta.inline_cache.lock().unwrap().entries.len();
        assert!(
            cached <= INLINE_CACHE_MAX,
            "inline cache exceeded cap: {cached} > {INLINE_CACHE_MAX}"
        );
        // Re-resolving line 1 after eviction yields identical results.
        assert_eq!(doc.resolve_line(1, &doc_text), middle);
    }
}
