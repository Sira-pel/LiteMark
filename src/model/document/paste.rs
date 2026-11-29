//! Pasting text into a note.

use super::*;
use crate::model::clipboard::clipboard_http_url;

/// Characters that start or end inline Markdown. Pasted text with any of them
/// goes in verbatim, as it always did, so a Markdown copy keeps its markers.
const MARKER_CHARS: [char; 9] = ['*', '~', '`', '<', '_', '[', ']', '\\', '='];

/// Pasted text made safe for one table cell: line breaks become one space
/// and a `|` that is not already escaped is escaped, so the row keeps its
/// cells.
fn sanitize_table_cell_paste(text: &str) -> String {
    let text = text.trim_end_matches(['\r', '\n']);
    let mut out = String::with_capacity(text.len());
    let mut escaped = false;
    let mut in_break = false;
    for c in text.chars() {
        if c == '\r' || c == '\n' {
            if !in_break {
                out.push(' ');
                in_break = true;
            }
            escaped = false;
            continue;
        }
        in_break = false;
        if c == '|' && !escaped {
            out.push_str("\\|");
        } else {
            out.push(c);
        }
        escaped = c == '\\' && !escaped;
    }
    out
}

impl DocumentTab {
    /// `text` with its line breaks changed to the note's own at `at`
    /// (CRLF notes stay CRLF, LF notes stay LF).
    pub fn paste_with_note_breaks(&self, text: &str, at: usize) -> String {
        if !text.contains(['\r', '\n']) {
            return text.to_string();
        }
        let nl = self.line_break(at);
        let mut out = String::with_capacity(text.len());
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    out.push_str(nl);
                }
                '\n' => out.push_str(nl),
                _ => out.push(c),
            }
        }
        out
    }

    /// Whether `range` lies inside one table row (not its delimiter row).
    fn range_in_table_row(&mut self, range: &Range<usize>) -> bool {
        let parsed = self.parsed();
        parsed.line_at_offset(range.start).is_some_and(|line| {
            matches!(line.kind, LineKind::TableRow { .. }) && range.end <= line.source.end
        })
    }

    /// Turn the selected single line of text into a link to `url`. False
    /// (nothing changed) when the selection cannot become a new link: empty,
    /// several lines, blank, part of a link already, or across table cells.
    fn link_selection_to_url(&mut self, range: &Range<usize>, url: String) -> bool {
        let Some(selected) = self.content.get(range.clone()) else {
            return false;
        };
        if range.is_empty() || selected.trim().is_empty() || selected.contains(['\r', '\n']) {
            return false;
        }
        let multi_cell = selected.contains('|');
        {
            let parsed = self.parsed();
            let in_link = nearby_pair_refs(&parsed, range.clone()).iter().any(|p| {
                p.kind == InlineTagKind::Link
                    && p.open_delim.start < range.end
                    && p.close_delim.end > range.start
            });
            let in_row = parsed
                .line_at_offset(range.start)
                .is_some_and(|line| matches!(line.kind, LineKind::TableRow { .. }));
            if in_link || (in_row && multi_cell) {
                return false;
            }
        }
        let len_before = self.content.len();
        self.link_url_hint = Some(url);
        self.apply_format_in_mode("link", ViewMode::Wysiwyg);
        self.link_url_hint = None;
        self.content.len() != len_before
    }

    /// Paste `text` over `range`. Raw view and non-Markdown files only get
    /// their line breaks matched to the note. WYSIWYG also keeps a table row
    /// intact when pasting into a cell and rewrites the styled spans around
    /// a partly selected range so no marker is left unbalanced.
    pub fn paste_text_in_mode(&mut self, range: Range<usize>, text: &str, mode: ViewMode) {
        if self.is_read_only() {
            return;
        }
        let text = self.paste_with_note_breaks(text, range.start);
        if mode != ViewMode::Wysiwyg || !self.file_type.supports_markdown_features() {
            self.edit(range, &text);
            return;
        }
        if let Some(url) = clipboard_http_url(&text) {
            if self.link_selection_to_url(&range, url) {
                return;
            }
        }
        if self.range_in_table_row(&range) {
            let cell_text = sanitize_table_cell_paste(&text);
            if range.is_empty() && self.pending_table_col.is_some() {
                // The caret is in a padded cell the row does not have yet.
                self.insert_text_in_mode(range, &cell_text, mode);
            } else {
                self.edit(range, &cell_text);
            }
            return;
        }
        if !range.is_empty() {
            if !text.contains(['\r', '\n']) && !text.contains(MARKER_CHARS) {
                if self.replace_wysiwyg_selection(range.clone(), &text) {
                    return;
                }
            } else if self.replace_wysiwyg_selection_verbatim(range.clone(), &text) {
                return;
            }
        }
        self.edit(range, &text);
    }
}
