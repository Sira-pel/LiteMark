//! Block syntax: code fences, thematic breaks, ATX headings and indentation columns.

use super::*;

use std::num::NonZeroU8;

/// Compact 8-byte `Copy` open-fence descriptor; `Option<OpenFence>` is also
/// 8 bytes via the `NonZeroU8` niche, eliminating all per-fence and
/// per-checkpoint heap allocations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OpenFence {
    /// Full run length: a closer must be at least this long, at any size.
    len: u32,
    list_col: u16,
    pub(super) quote_depth: u8,
    /// Bit 7: always set (the niche). Bit 6: `strict`. Bit 5: `~` (else
    /// `` ` ``). Bits 0..=4: indent, which a fence keeps within 0..=3.
    flags: NonZeroU8,
}

const _: () = assert!(std::mem::size_of::<OpenFence>() == 8);
const _: () = assert!(std::mem::size_of::<Option<OpenFence>>() == 8);

const FENCE_SET: u8 = 0x80;
const FENCE_STRICT: u8 = 0x40;
const FENCE_TILDE: u8 = 0x20;
const FENCE_INDENT: u8 = 0x1F;

impl OpenFence {
    #[inline]
    pub(super) fn new(
        strict: bool,
        marker: u8,
        len: usize,
        indent: usize,
        quote_depth: u8,
        list_col: usize,
    ) -> Self {
        debug_assert!(marker == b'`' || marker == b'~');
        debug_assert!(indent <= 3, "a fence opener is indented at most 3 columns");
        let mut flags = FENCE_SET | (indent.min(FENCE_INDENT as usize) as u8);
        if strict {
            flags |= FENCE_STRICT;
        }
        if marker == b'~' {
            flags |= FENCE_TILDE;
        }
        Self {
            len: len.min(u32::MAX as usize) as u32,
            list_col: list_col.min(u16::MAX as usize) as u16,
            quote_depth,
            flags: NonZeroU8::new(flags).expect("FENCE_SET is non-zero"),
        }
    }

    #[inline]
    pub(super) const fn strict(self) -> bool {
        (self.flags.get() & FENCE_STRICT) != 0
    }

    #[inline]
    pub(super) const fn marker(self) -> u8 {
        if (self.flags.get() & FENCE_TILDE) != 0 {
            b'~'
        } else {
            b'`'
        }
    }

    #[inline]
    pub(super) const fn len(self) -> usize {
        self.len as usize
    }

    #[inline]
    pub(super) const fn indent(self) -> usize {
        (self.flags.get() & FENCE_INDENT) as usize
    }

    #[inline]
    pub(super) const fn list_col(self) -> usize {
        self.list_col as usize
    }
}

/// Thematic break: the line trims to `---`, `***`, or `___`.
///
/// At document level (`parent_col == 0`) only columns 0–3 count. A tab is
/// column 4, so `\t---` stays a paragraph. This parser has no indented-code
/// kind, so `    ---\rnext\r` stays text after the bare-CR split. Inside a
/// list the same 0–3 columns are counted past the item's content column, and
/// a tab stops at the next multiple of 4, so `- item` followed by `\t---` is
/// a rule.
pub(crate) fn exact_thematic_break(line: &str, parent_col: usize) -> bool {
    let (start, column) = split_indent(line);
    exact_thematic_break_pre(&line[start..], column, parent_col)
}

#[inline]
pub(super) fn exact_thematic_break_pre(
    after_indent: &str,
    column: usize,
    parent_col: usize,
) -> bool {
    if !is_thematic_break(after_indent) {
        return false;
    }
    if column <= 3 {
        return true;
    }
    parent_col > 0 && column >= parent_col && column - parent_col <= 3
}

/// `(bytes, column)` of the first non-space, non-tab. Tabs advance to the next multiple of 4.
#[inline]
pub(crate) fn split_indent(line: &str) -> (usize, usize) {
    let bytes = line.as_bytes();
    let mut column = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b' ' => {
                column += 1;
                index += 1;
            }
            b'\t' => {
                column += 4 - (column % 4);
                index += 1;
            }
            _ => break,
        }
    }
    (index, column)
}

pub(super) fn prefix_through_column(line: &str, min_col: usize) -> usize {
    let bytes = line.as_bytes();
    let mut column = 0usize;
    let mut index = 0usize;
    while index < bytes.len() && column < min_col {
        match bytes[index] {
            b' ' => {
                column += 1;
                index += 1;
            }
            b'\t' => {
                column += 4 - (column % 4);
                index += 1;
            }
            _ => break,
        }
    }
    index
}

/// Leading spaces only. A tab in the indent is `None` so the caller keeps red's trim rule.
pub(super) fn leading_spaces(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() && bytes[index] == b' ' {
        index += 1;
    }
    if index < bytes.len() && bytes[index] == b'\t' {
        return None;
    }
    Some(index)
}

/// Top-level fence at column 0–3: a run of three or more backticks or tildes.
/// A backtick fence's info string may not contain a backtick; a tilde
/// fence's may contain anything (CommonMark examples 119–147).
/// Returns `(marker, run length, indent, line-relative language range)`.
pub(super) fn strict_fence_open(line: &str) -> Option<(u8, usize, usize, LineRange)> {
    let indent = leading_spaces(line)?;
    if indent > 3 {
        return None;
    }
    strict_fence_open_at(line, indent)
}

/// [`strict_fence_open`] when the caller already verified `indent <= 3` with no tabs
/// (any tab in the indent advances column to >= 4).
#[inline]
pub(super) fn strict_fence_open_at(
    line: &str,
    indent: usize,
) -> Option<(u8, usize, usize, LineRange)> {
    let bytes = line.as_bytes();
    let marker = *bytes.get(indent)?;
    if marker != b'`' && marker != b'~' {
        return None;
    }
    let mut end = indent;
    while end < bytes.len() && bytes[end] == marker {
        end += 1;
    }
    let len = end - indent;
    if len < 3 {
        return None;
    }
    if marker == b'`' && memchr::memchr(b'`', &bytes[end..]).is_some() {
        return None;
    }
    let mut info_start = end;
    while info_start < bytes.len() && matches!(bytes[info_start], b' ' | b'\t') {
        info_start += 1;
    }
    let mut info_end = bytes.len();
    while info_end > info_start && matches!(bytes[info_end - 1], b' ' | b'\t') {
        info_end -= 1;
    }
    let lang = if info_start < info_end {
        LineRange::new(info_start as u32, info_end as u32)
    } else {
        LineRange::new(0, 0)
    };
    Some((marker, len, indent, lang))
}

pub(super) fn is_closing_fence(line: &str, marker: u8, min_len: usize, max_indent: usize) -> bool {
    let (index, column) = split_indent(line);
    if index >= line.len() || column > max_indent {
        return false;
    }
    let bytes = line.as_bytes();
    if bytes[index] != marker {
        return false;
    }
    let mut end = index;
    while end < bytes.len() && bytes[end] == marker {
        end += 1;
    }
    if end - index < min_len {
        return false;
    }
    bytes[end..]
        .iter()
        .all(|byte| *byte == b' ' || *byte == b'\t')
}

/// A fence after a list item or blockquote keeps red's trimmed-``` rule.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum InListOrQuoteTracker {
    #[default]
    None,
    AfterListOrQuote,
    AfterListOrQuoteOther,
    AfterListOrQuoteBlank,
    AfterListOrQuoteBlankOther,
}

impl InListOrQuoteTracker {
    #[inline]
    pub(crate) fn is_in_list_or_quote(self) -> bool {
        self != Self::None
    }

    #[inline]
    pub(crate) fn push(&mut self, kind: LineKind) {
        *self = match (*self, kind) {
            (_, LineKind::ListItem { .. } | LineKind::Blockquote) => Self::AfterListOrQuote,
            (Self::AfterListOrQuote, LineKind::Empty) => Self::AfterListOrQuoteBlank,
            (Self::AfterListOrQuoteOther, LineKind::Empty) => Self::None,
            (Self::AfterListOrQuoteBlank, LineKind::Empty) => Self::AfterListOrQuoteBlank,
            (Self::AfterListOrQuoteBlankOther, LineKind::Empty) => Self::None,
            (Self::None, LineKind::Empty) => Self::None,
            (Self::AfterListOrQuote, _) => Self::AfterListOrQuoteOther,
            (Self::AfterListOrQuoteOther, _) => Self::AfterListOrQuoteOther,
            (Self::AfterListOrQuoteBlank, _) => Self::AfterListOrQuoteBlankOther,
            (Self::AfterListOrQuoteBlankOther, _) => Self::AfterListOrQuoteBlankOther,
            (Self::None, _) => Self::None,
        };
    }
}

#[cfg(test)]
pub(crate) fn in_list_or_quote(lines: &[ParsedLine]) -> bool {
    let mut saw_blank = false;
    for line in lines.iter().rev() {
        match line.kind() {
            LineKind::Empty => saw_blank = true,
            LineKind::ListItem { .. } | LineKind::Blockquote => return true,
            LineKind::Paragraph
            | LineKind::Heading { .. }
            | LineKind::CodeFence { .. }
            | LineKind::CodeLine
            | LineKind::HorizontalRule
            | LineKind::SetextUnderline
            | LineKind::Frontmatter { .. }
            | LineKind::TableDelimiter
            | LineKind::TableRow { .. } => {
                if saw_blank {
                    return false;
                }
            }
        }
    }
    false
}

pub(super) fn atx_heading(line: &str) -> Option<(u8, std::ops::Range<usize>)> {
    atx_heading_within(line, 3)
}

/// `max_indent` is a column, with tabs advancing to the next multiple of 4.
pub(super) fn atx_heading_within(
    line: &str,
    max_indent: usize,
) -> Option<(u8, std::ops::Range<usize>)> {
    let (index, column) = split_indent(line);
    if column > max_indent {
        return None;
    }
    atx_heading_at(line, index)
}

#[inline]
pub(super) fn atx_heading_at(line: &str, mut index: usize) -> Option<(u8, std::ops::Range<usize>)> {
    let bytes = line.as_bytes();
    if index >= bytes.len() || bytes[index] != b'#' {
        return None;
    }
    let mut level = 0u8;
    while index < bytes.len() && bytes[index] == b'#' {
        level += 1;
        if level > 6 {
            return None;
        }
        index += 1;
    }
    // A tab is whitespace after the opening hashes (CommonMark example 10).
    let separator = index < bytes.len() && (bytes[index] == b' ' || bytes[index] == b'\t');
    if level == 0 || (index < bytes.len() && !separator) {
        return None;
    }
    let mut content_start = index;
    if index < bytes.len() {
        content_start = index + 1;
    }
    let mut end = bytes.len();
    while end > content_start && (bytes[end - 1] == b' ' || bytes[end - 1] == b'\t') {
        end -= 1;
    }
    let hash_end = end;
    while end > content_start && bytes[end - 1] == b'#' {
        end -= 1;
    }
    // A closing run may consume the whole content (`### ###`). The space or tab
    // that precedes it can be the opening separator, so `end` is allowed to land on
    // `content_start` but not before it. A backslash does not escape a space,
    // so `# foo\ #` still strips the closer. A backslash immediately before
    // the hash (`### foo \###`) is not a separating space, and the hash stays.
    let preceded_by_space = end > 0 && (bytes[end - 1] == b' ' || bytes[end - 1] == b'\t');
    if end < hash_end && preceded_by_space {
        if end > content_start {
            end -= 1;
            while end > content_start && (bytes[end - 1] == b' ' || bytes[end - 1] == b'\t') {
                end -= 1;
            }
        }
    } else {
        end = bytes.len();
        while end > content_start && (bytes[end - 1] == b' ' || bytes[end - 1] == b'\t') {
            end -= 1;
        }
    }
    while content_start < end && (bytes[content_start] == b' ' || bytes[content_start] == b'\t') {
        content_start += 1;
    }
    Some((level, content_start..end))
}

/// ATX content, with the opening marks and a closing-hash run removed.
/// `# **foo** #` keeps the inner `**`.
pub(crate) fn atx_content_range(line: &str) -> Option<std::ops::Range<usize>> {
    atx_heading(line).map(|(_level, content)| content)
}

/// ATX content range for the WYSIWYG display: like `atx_content_range`, but
/// when the heading has no closing-hash run its trailing spaces stay in the
/// content, so typing at the end of a heading keeps them visible. A tail that
/// contains a non-space byte is a closing-hash run and stays hidden.
pub(crate) fn atx_display_content_range(line: &str) -> Option<(u8, std::ops::Range<usize>)> {
    let (index, column) = split_indent(line);
    if column > 3 {
        return None;
    }
    atx_display_content_range_at(line, index)
}

#[inline]
pub(super) fn atx_display_content_range_at(
    line: &str,
    indent_bytes: usize,
) -> Option<(u8, std::ops::Range<usize>)> {
    atx_heading_at(line, indent_bytes).map(|(level, content)| {
        let tail_is_space = line[content.end..].bytes().all(|b| b == b' ' || b == b'\t');
        if tail_is_space {
            (level, content.start..line.len())
        } else {
            (level, content)
        }
    })
}

/// A Setext underline is a run of `=` or `-` with up to three columns of
/// indentation. Leave a single `-` available for typing an empty bullet.
#[inline]
pub(crate) fn setext_underline_level(line: &str) -> Option<u8> {
    let bytes = line.as_bytes();
    let first = *bytes.first()?;
    if !matches!(first, b'=' | b'-' | b' ' | b'\t') {
        return None;
    }
    let (indent, columns) = if first == b' ' || first == b'\t' {
        split_indent(line)
    } else {
        (0, 0)
    };
    if columns > 3 {
        return None;
    }
    let mut end = bytes.len();
    while end > indent && matches!(bytes[end - 1], b' ' | b'\t') {
        end -= 1;
    }
    let underline = &bytes[indent..end];
    let marker = *underline.first()?;
    let level = match marker {
        b'=' => 1,
        b'-' if underline.len() >= 2 => 2,
        _ => return None,
    };
    underline
        .iter()
        .all(|&byte| byte == marker)
        .then_some(level)
}

/// Both `> ~~~` and `- > ~~~` open the same quoted fence. Keep the
/// language range relative to the full source line, including its prefix.
pub(super) fn quoted_fence_open(
    source: SourceLine<'_>,
    prefix: usize,
    depth: u8,
    list_col: usize,
) -> Option<(OpenFence, ParsedLine)> {
    let line = source.text;
    let (marker, len, indent, lang) = strict_fence_open(&line[prefix..])?;
    let lang = if lang.end > lang.start {
        LineRange::new(lang.start + prefix as u32, lang.end + prefix as u32)
    } else {
        LineRange::new(0, 0)
    };
    let mut parsed = fence_marker_line(
        source.start..source.start + line.len(),
        line,
        lang,
        true,
        depth,
    );
    if list_col > 0 {
        parsed.inner_quote_depth = depth;
    }
    let fence = OpenFence::new(true, marker, len, indent, depth, list_col);
    Some((fence, parsed))
}

pub(super) fn fence_marker_line(
    source: std::ops::Range<usize>,
    line: &str,
    lang: LineRange,
    opening: bool,
    quote_depth: u8,
) -> ParsedLine {
    ParsedLine::new(
        source,
        line.len() as u32,
        quote_depth,
        0,
        !line.is_empty(),
        false,
        LineKind::CodeFence { lang, opening },
        line.len() as u32,
    )
}

pub(super) fn code_content_line(
    source: std::ops::Range<usize>,
    line: &str,
    strip: usize,
    quote_depth: u8,
) -> ParsedLine {
    ParsedLine::new(
        source,
        strip as u32,
        quote_depth,
        0,
        strip > 0,
        false,
        LineKind::CodeLine,
        line.len() as u32,
    )
}

/// Tab, VT, FF, or space. Pulldown `is_ascii_whitespace_no_nl`.
pub(super) fn is_ascii_whitespace_no_nl(byte: u8) -> bool {
    byte == b'\t' || byte == 0x0b || byte == 0x0c || byte == b' '
}

/// Column scanner for list padding. Tabs expand to the next stop of 4,
/// counted from the byte after the previous tab (pulldown `scan_space_inner`).
#[derive(Clone, Copy)]
pub(super) struct ColScan<'a> {
    pub(super) bytes: &'a [u8],
    pub(super) ix: usize,
    pub(super) tab_start: usize,
    pub(super) spaces_remaining: usize,
}

impl<'a> ColScan<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            ix: 0,
            tab_start: 0,
            spaces_remaining: 0,
        }
    }

    pub(super) fn scan_space(&mut self, n_space: usize) -> bool {
        self.scan_space_inner(n_space) == 0
    }

    pub(super) fn scan_space_upto(&mut self, n_space: usize) -> usize {
        n_space - self.scan_space_inner(n_space)
    }

    pub(super) fn scan_space_inner(&mut self, mut n_space: usize) -> usize {
        let n_from_remaining = self.spaces_remaining.min(n_space);
        self.spaces_remaining -= n_from_remaining;
        n_space -= n_from_remaining;
        while n_space > 0 && self.ix < self.bytes.len() {
            match self.bytes[self.ix] {
                b' ' => {
                    self.ix += 1;
                    n_space -= 1;
                }
                b'\t' => {
                    let spaces = 4 - (self.ix - self.tab_start) % 4;
                    self.ix += 1;
                    self.tab_start = self.ix;
                    let n = spaces.min(n_space);
                    n_space -= n;
                    self.spaces_remaining = spaces - n;
                }
                _ => break,
            }
        }
        n_space
    }

    /// End of an editor line. A CR ends the marker only when it is the line
    /// ending (`2.\r` in a CRLF line). `1.\rfoo` keeps the CR in the text.
    pub(super) fn is_at_eol(&self) -> bool {
        match self.bytes.get(self.ix) {
            None => true,
            Some(&b'\n') => true,
            Some(&b'\r') => self.ix + 1 >= self.bytes.len() || self.bytes[self.ix + 1] == b'\n',
            Some(_) => false,
        }
    }

    pub(super) fn skip_indent(&mut self, indent: usize) {
        while self.ix < indent {
            if self.bytes.get(self.ix) == Some(&b'\t') {
                self.ix += 1;
                self.tab_start = self.ix;
                self.spaces_remaining = 0;
            } else {
                self.ix += 1;
            }
        }
    }
}

pub(super) fn rest_is_blank(bytes: &[u8]) -> bool {
    let mut index = 0;
    while index < bytes.len() && is_ascii_whitespace_no_nl(bytes[index]) {
        index += 1;
    }
    index == bytes.len() || bytes[index] == b'\n' || bytes[index] == b'\r'
}
