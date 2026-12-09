//! List and task markers, and the list walk that decides which markers are accepted.

use super::*;

/// Largest ordered-list number: CommonMark allows at most nine digits.
pub const MAX_LIST_NUMBER: usize = 999_999_999;

/// One list marker, shared by the parser and the editing helpers.
///
/// Ordered markers are 1–9 digits and then `.` or `)`. Padding after `.`, `)`,
/// or a bullet is 1–4 columns (tabs use a stop of 4). Five or more columns
/// keep one column in the marker and leave the rest as content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListMarker {
    pub indent_bytes: usize,
    pub ordered: bool,
    pub number: usize,
    pub punct: u8,
    /// Byte offset where the marker and its padding end.
    pub marker_end: usize,
    pub task: Option<TaskMarker>,
}

/// GFM task marker. `checkbox_at` is the `[`. `end` is after the required
/// whitespace and any further run of tab, VT, FF, or space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskMarker {
    pub checked: bool,
    pub checkbox_at: usize,
    pub end: usize,
}

impl ListMarker {
    pub fn prefix_end(&self) -> usize {
        self.task
            .as_ref()
            .map(|task| task.end)
            .unwrap_or(self.marker_end)
    }

    /// The next Enter continuation, including its leading newline.
    pub fn continuation(&self, indent: &str) -> String {
        let punct = self.punct as char;
        if self.task.is_some() {
            if self.ordered {
                format!("\n{indent}{}{punct} [ ] ", self.number + 1)
            } else {
                format!("\n{indent}{punct} [ ] ")
            }
        } else if self.ordered {
            format!("\n{indent}{}{punct} ", self.number + 1)
        } else {
            format!("\n{indent}{punct} ")
        }
    }
}

pub fn scan_list_marker(line: &str) -> Option<ListMarker> {
    let (indent_bytes, _) = split_indent(line);
    scan_list_marker_pre(line, indent_bytes)
}

#[inline]
pub(super) fn scan_list_marker_pre(line: &str, indent_bytes: usize) -> Option<ListMarker> {
    let bytes = line.as_bytes();
    if indent_bytes >= bytes.len() {
        return None;
    }
    let first = bytes[indent_bytes];
    if !matches!(first, b'-' | b'+' | b'*' | b'0'..=b'9') {
        return None;
    }
    let mut col = ColScan::new(bytes);
    if indent_bytes > 0 {
        col.skip_indent(indent_bytes);
    }
    let (ordered, number, punct) = if matches!(first, b'-' | b'+' | b'*') {
        col.ix += 1;
        if col.scan_space(1) || col.is_at_eol() {
            (false, 0, first)
        } else {
            return None;
        }
    } else {
        parse_ordered_marker(&mut col)?
    };
    let marker_end = finish_list_padding(&mut col);
    let task = task_marker_at(bytes, marker_end);
    Some(ListMarker {
        indent_bytes,
        ordered,
        number,
        punct,
        marker_end,
        task,
    })
}

pub(super) fn parse_ordered_marker(col: &mut ColScan<'_>) -> Option<(bool, usize, u8)> {
    let bytes = col.bytes;
    let start = col.ix;
    let mut ix = start + 1;
    let mut value = u64::from(bytes[start] - b'0');
    while ix < bytes.len() && ix - start < 10 {
        let byte = bytes[ix];
        ix += 1;
        if byte.is_ascii_digit() {
            value = value * 10 + u64::from(byte - b'0');
        } else if byte == b'.' || byte == b')' {
            col.ix = ix;
            if col.scan_space(1) || col.is_at_eol() {
                return Some((true, value as usize, byte));
            }
            return None;
        } else {
            return None;
        }
    }
    None
}

/// Consume 0–3 extra padding columns after the required separator.
/// Four extra columns (five total) stay with the content.
pub(super) fn finish_list_padding(col: &mut ColScan<'_>) -> usize {
    let saved = *col;
    if rest_is_blank(&col.bytes[col.ix..]) {
        return col.ix;
    }
    let post_indent = col.scan_space_upto(4);
    if post_indent < 4 {
        col.ix
    } else {
        *col = saved;
        col.ix
    }
}

pub(super) fn task_marker_at(bytes: &[u8], at: usize) -> Option<TaskMarker> {
    if bytes.get(at) != Some(&b'[') {
        return None;
    }
    let checked = match bytes.get(at + 1) {
        Some(&byte) if is_ascii_whitespace_no_nl(byte) => false,
        Some(b'x') | Some(b'X') => true,
        _ => return None,
    };
    if bytes.get(at + 2) != Some(&b']') {
        return None;
    }
    let after = at + 3;
    let follows = bytes
        .get(after)
        .copied()
        .is_some_and(is_ascii_whitespace_no_nl);
    if !follows {
        return None;
    }
    let mut end = after + 1;
    while end < bytes.len() && is_ascii_whitespace_no_nl(bytes[end]) {
        end += 1;
    }
    Some(TaskMarker {
        checked,
        checkbox_at: at,
        end,
    })
}

/// Columns of leading spaces and tabs. A tab advances to the next stop of 4.
pub(super) fn leading_column(line: &str) -> usize {
    let mut column = 0usize;
    for byte in line.bytes() {
        match byte {
            b' ' => column += 1,
            b'\t' => column += 4 - (column % 4),
            _ => break,
        }
    }
    column
}

pub(super) fn column_at(line: &str, byte_index: usize) -> usize {
    let mut column = 0usize;
    for (index, byte) in line.bytes().enumerate() {
        if index >= byte_index {
            break;
        }
        if byte == b'\t' {
            column += 4 - (column % 4);
        } else {
            column += 1;
        }
    }
    column
}

pub(super) fn line_is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// Open list items, so a marker can be refused when it would interrupt a
/// paragraph or when it starts at column 4 or later outside a parent item.
/// Outside any open list (`nested == None`), costs 16 bytes and zero heap
/// allocations so checkpoints stay allocation-free.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ListWalk {
    /// Paragraph-open flag for the document/container root (index 0).
    root_para: bool,
    /// Stack of open list items as `(content_col, para_open)`. Always `None`
    /// when empty so `PartialEq` stays canonical across checkpoints, and boxed
    /// so `ListWalk` stays 16 bytes instead of 32.
    #[allow(clippy::box_collection)]
    nested: Option<Box<Vec<(u32, bool)>>>,
}

const _: () = assert!(std::mem::size_of::<ListWalk>() == 16);

pub(super) fn marker_is_empty(line: &str, item: &ListMarker) -> bool {
    item.task.is_none() && rest_is_blank(&line.as_bytes()[item.marker_end..])
}

/// Red keeps a marker after exactly one tab (`\t- foo`) as a list. Four
/// spaces, and a space followed by a tab, stay text.
pub(super) fn single_tab_marker(line: &str) -> bool {
    let bytes = line.as_bytes();
    bytes.first() == Some(&b'\t')
        && bytes
            .get(1)
            .is_some_and(|byte| *byte != b' ' && *byte != b'\t')
}

/// A line the block parser records as a heading, rule, fence, quote, or table
/// rather than as paragraph text. Those lines close a list item.
///
/// Headings and thematic breaks use the same classifiers as the line loop.
/// `parent_col` is the list content column, or 0 at document level.
pub(super) fn is_structural_line(line: &str, parent_col: usize) -> bool {
    if atx_heading(line).is_some() || exact_thematic_break(line, parent_col) {
        return true;
    }
    let trimmed = line.trim();
    if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
        return true;
    }
    let (indent_bytes, indent_cols) = split_indent(line);
    // Indent counts from the list item's content column, not the margin.
    if indent_cols.saturating_sub(parent_col) <= 3 && line[indent_bytes..].starts_with('>') {
        return true;
    }
    trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.len() >= 2
}

impl ListWalk {
    #[inline]
    pub(super) fn in_paragraph(&self) -> bool {
        self.nested
            .as_deref()
            .and_then(|v| v.last().map(|&(_, para)| para))
            .unwrap_or(self.root_para)
    }

    #[inline]
    pub(super) fn set_paragraph(&mut self, open: bool) {
        if let Some(last) = self.nested.as_deref_mut().and_then(|v| v.last_mut()) {
            last.1 = open;
        } else {
            self.root_para = open;
        }
    }

    /// A dedented line stays in the item when it is paragraph continuation
    /// text (a lazy continuation). A marker that would start a list in the
    /// parent container closes the item instead.
    pub(super) fn continues_lazily(&self, line: &str) -> bool {
        if !self.in_paragraph() {
            return false;
        }
        if is_structural_line(line, self.thematic_parent_col(line)) {
            return false;
        }
        let Some(item) = scan_list_marker(line) else {
            return true;
        };
        let marker_col = leading_column(line);
        let depth = self.nested.as_deref().map_or(0, Vec::len);
        let parent_depth = depth.saturating_sub(1);
        let nested = parent_depth > 0;
        if marker_col > 3 && !nested && !single_tab_marker(line) {
            return true;
        }
        let parent_para = if parent_depth == 0 {
            self.root_para
        } else {
            self.nested
                .as_deref()
                .and_then(|v| v.get(parent_depth - 1))
                .is_some_and(|&(_, para)| para)
        };
        let empty = marker_is_empty(line, &item);
        parent_para && (empty || (item.ordered && item.number != 1))
    }

    #[inline]
    pub(super) fn prepare(&mut self, line: &str) {
        if self.nested.is_none() || line_is_blank(line) {
            return;
        }
        let column = leading_column(line);
        self.prepare_for(line, column, false);
    }

    #[inline]
    pub(super) fn prepare_for(&mut self, line: &str, column: usize, is_blank: bool) {
        if self.nested.is_none() || is_blank {
            return;
        }
        while self
            .nested
            .as_deref()
            .and_then(|v| v.last())
            .is_some_and(|&(content, _)| column < content as usize)
        {
            if self.continues_lazily(line) {
                return;
            }
            if let Some(stack) = self.nested.as_deref_mut() {
                stack.pop();
                if stack.is_empty() {
                    self.nested = None;
                }
            }
        }
    }

    /// A list marker this line is allowed to be, or nothing.
    ///
    /// CommonMark list items, rule 1 exception: an empty marker cannot
    /// interrupt a paragraph, and an ordered marker interrupts only when its
    /// start number is 1. That includes a paragraph inside a parent item
    /// (examples 285, 304, 367). A blank line ends that paragraph, so the
    /// same marker can then open a nested list. A lazy continuation stays in
    /// the item, and a marker after it can start a new list (example 283,
    /// including a CRLF empty item). Rule 4: a marker at column 4 or later is
    /// indented code unless it sits in a parent item (examples 1, 2, 107, and
    /// the nested marker in 296).
    pub(super) fn take_list(&mut self, line: &str) -> Option<ListMarker> {
        let (indent_bytes, indent_cols) = split_indent(line);
        let first_byte = line.as_bytes().get(indent_bytes).copied();
        let is_blank = first_byte.is_none()
            || (first_byte.is_some_and(|b| !(b' '..0x80).contains(&b)) && line_is_blank(line));
        self.take_list_pre(line, indent_bytes, indent_cols, first_byte, is_blank)
    }

    #[inline]
    pub(super) fn take_list_pre(
        &mut self,
        line: &str,
        indent_bytes: usize,
        indent_cols: usize,
        first_byte: Option<u8>,
        is_blank: bool,
    ) -> Option<ListMarker> {
        if self.nested.is_some() {
            self.prepare_for(line, indent_cols, is_blank);
        }
        if !matches!(first_byte, Some(b'-' | b'+' | b'*' | b'0'..=b'9')) {
            return None;
        }
        let item = scan_list_marker_pre(line, indent_bytes)?;
        let nested = self.nested.is_some();
        if indent_cols > 3 && !nested && !single_tab_marker(line) {
            return None;
        }
        let empty = marker_is_empty(line, &item);
        if self.in_paragraph() && (empty || (item.ordered && item.number != 1)) {
            return None;
        }
        let has_text = !rest_is_blank(&line.as_bytes()[item.prefix_end()..]);
        self.set_paragraph(false);
        let col = column_at(line, item.marker_end).min(u32::MAX as usize) as u32;
        self.nested
            .get_or_insert_with(|| Box::new(Vec::with_capacity(2)))
            .push((col, has_text));
        Some(item)
    }

    #[inline]
    pub(super) fn note_block(&mut self, line: &str) {
        self.prepare(line);
        self.set_paragraph(false);
    }

    #[inline]
    pub(super) fn note_block_for(&mut self, line: &str, column: usize, is_blank: bool) {
        if self.nested.is_some() {
            self.prepare_for(line, column, is_blank);
            self.set_paragraph(false);
        } else {
            self.root_para = false;
        }
    }

    #[inline]
    pub(super) fn note_blank(&mut self) {
        self.set_paragraph(false);
    }

    #[inline]
    pub(super) fn note_paragraph(&mut self) {
        self.set_paragraph(true);
    }

    /// Content column of the deepest open item this line is indented into.
    /// Document level is 0, so four leading spaces stay indented text.
    #[inline]
    pub(super) fn thematic_parent_col(&self, line: &str) -> usize {
        if self.nested.is_none() {
            return 0;
        }
        self.thematic_parent_col_for(leading_column(line))
    }

    #[inline]
    pub(super) fn thematic_parent_col_for(&self, column: usize) -> usize {
        let Some(stack) = self.nested.as_deref() else {
            return 0;
        };
        stack
            .iter()
            .rev()
            .find_map(|&(content, _)| (column >= content as usize).then_some(content as usize))
            .unwrap_or(0)
    }
}

/// The list marker `parse_document` keeps for the line that begins at
/// `line_start`, read from `doc`, the parse of `markdown`, so callers that
/// already hold the parse do not pay for another one.
pub fn accepted_list_marker_in(
    doc: &ParsedDocument,
    markdown: &str,
    line_start: usize,
) -> Option<ListMarker> {
    // `lines` is in source order, so binary search instead of a linear
    // `find`: callers run this once per selected line, and a scan from the
    // top made Select All + list/quote/heading toggles O(n²).
    let ix = doc
        .lines
        .partition_point(|line| line.source_start() < line_start);
    let line = doc
        .lines
        .get(ix)
        .filter(|line| line.source_start() == line_start)?;
    if !matches!(line.kind(), LineKind::ListItem { .. }) {
        return None;
    }
    scan_list_marker(&markdown[line.source()])
}

/// Wysiwyg checkbox click. An unchecked box (space, tab, VT, or FF) becomes
/// `[x]`. A ticked box becomes `[ ]`.
pub fn checkbox_click_replacement(current: &str) -> &'static str {
    let bytes = current.as_bytes();
    if bytes.len() == 3 && bytes[0] == b'[' && bytes[2] == b']' {
        if is_ascii_whitespace_no_nl(bytes[1]) {
            return "[x]";
        }
        if bytes[1] == b'x' || bytes[1] == b'X' {
            return "[ ]";
        }
    }
    "[ ]"
}
