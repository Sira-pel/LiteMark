//! Platform text input (IME) bridge for the editor.

use super::*;
use crate::markdown::{InlineTagKind, LineKind};

fn ordered_range(range: Range<usize>) -> Range<usize> {
    if range.start <= range.end {
        range
    } else {
        range.end..range.start
    }
}

fn pairing_key(text: &str, markdown: bool, has_selection: bool) -> Option<char> {
    let [byte] = text.as_bytes() else {
        return None;
    };
    let ch = char::from(*byte);
    match ch {
        '(' | '[' | '{' | '"' => Some(ch),
        ')' | ']' | '}' if !has_selection => Some(ch),
        '\'' | '`' if markdown => Some(ch),
        '*' | '_' | '~' if markdown && has_selection => Some(ch),
        _ => None,
    }
}

fn line_has_block_prefix(line: &crate::markdown::ParsedLine) -> bool {
    (line.quote_depth > 0
        || matches!(
            line.kind(),
            LineKind::Heading { .. }
                | LineKind::ListItem { .. }
                | LineKind::Blockquote
                | LineKind::CodeLine
        ))
        && line.prefix_end() > line.source_start()
}

fn widen_wysiwyg_wrap_range(
    parsed: &crate::markdown::ParsedDocument,
    content: &str,
    mut range: Range<usize>,
) -> Range<usize> {
    loop {
        let prev = range.clone();
        for idx in parsed.overlapping_line_span(range.clone(), 0) {
            let line = parsed.resolve_line(idx, content);
            if line_has_block_prefix(&line)
                && range.start >= line.source_start()
                && range.start < line.prefix_end()
                && range.end > line.prefix_end()
            {
                range.start = line.prefix_end();
            }
            for pair in line.inline_pairs() {
                let disjoint =
                    range.end <= pair.open_delim.start || range.start >= pair.close_delim.end;
                let inside_inner = range.start >= pair.inner.start && range.end <= pair.inner.end;
                let encloses =
                    range.start <= pair.open_delim.start && range.end >= pair.close_delim.end;
                if !(disjoint || inside_inner || encloses) {
                    range.start = range
                        .start
                        .min(pair.group_open_start.min(pair.open_delim.start));
                    range.end = range
                        .end
                        .max(pair.group_close_end.max(pair.close_delim.end));
                }
            }
        }
        if let Some(end_idx) = parsed.line_index_at(range.end) {
            if end_idx > 0 {
                let end_line = &parsed.lines[end_idx];
                let prev_end = parsed.lines[end_idx - 1].source_end();
                if line_has_block_prefix(end_line)
                    && range.start < end_line.source_start()
                    && range.end <= end_line.prefix_end()
                    && prev_end >= range.start
                {
                    range.end = prev_end;
                }
            }
        }
        if range == prev {
            break;
        }
    }
    range
}

impl EntityInputHandler for LiteMarkApp {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let tab = self.active_tab()?;
        let content = &tab.content;
        let mut range = ordered_range(tab.range_from_utf16(&range_utf16));
        range.start = range.start.min(content.len());
        range.end = range.end.min(content.len());
        if !content.is_char_boundary(range.start) || !content.is_char_boundary(range.end) {
            return None;
        }
        *adjusted_range = Some(tab.range_to_utf16(&range));
        Some(content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let tab = self.active_tab()?;
        Some(UTF16Selection {
            range: tab.range_to_utf16(&tab.selection_range()),
            reversed: tab.caret.reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let tab = self.active_tab()?;
        tab.marked_range
            .as_ref()
            .map(|range| tab.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab_mut() {
            tab.marked_range = None;
            if tab.ime_opened_line.take().is_some() {
                tab.seal_history();
            }
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !text.is_empty() && !self.pointer_hidden {
            self.pointer_hidden = true;
            cx.notify();
        }
        if self.table_drag.is_some() || self.table_drag_press_held {
            let (drag, insert) = clear_drag_for_key(self.table_drag.take(), "key", text);
            self.table_drag = drag;
            if insert.is_empty() || self.table_drag_press_held {
                window.refresh();
                cx.notify();
                return;
            }
        }
        if self.forward_keystroke_to_field(text, window, cx)
            || self.input_blocked()
            || self.active_tab().is_some_and(|tab| tab.deferred_load)
        {
            return;
        }
        if self.active_tab().is_some_and(|tab| tab.is_read_only()) {
            self.show_error("PDF files are read-only.");
            window.refresh();
            cx.notify();
            return;
        }
        let mut range = range_utf16
            .as_ref()
            .and_then(|range| {
                self.active_tab()
                    .map(|tab| ordered_range(tab.range_from_utf16(range)))
            })
            .or_else(|| {
                self.active_tab()
                    .and_then(|tab| tab.marked_range.clone().map(ordered_range))
            })
            .or_else(|| self.active_tab().map(|tab| tab.selection_range()))
            .unwrap_or(0..0);
        let composing = self
            .active_tab()
            .is_some_and(|tab| tab.marked_range.is_some());
        let mode = self.effective_view_mode();
        if composing || (text == "\n" && range_utf16.is_some()) {
            // Platform replacements already specify the text and destination.
            // Key-driven pairing, list continuation, and block insertion would
            // alter an IME result or replace a different selection.
            if let Some(tab) = self.active_tab_mut() {
                let opened_line = tab.ime_opened_line.take();
                if !text.is_empty() {
                    tab.pending_formats = ActiveFormats::default();
                }
                let replacement = if text == "\n" {
                    tab.line_break(range.start)
                } else {
                    text
                };
                let replacement = tab.escape_ime_text(&range, replacement, &mut None, mode);
                // A changed composition that wasn't escaped in place may
                // still need the WYSIWYG selection rules at its boundaries.
                let applied = composing
                    && mode == ViewMode::Wysiwyg
                    && !range.is_empty()
                    && !text.is_empty()
                    && !text.contains(['\r', '\n'])
                    && replacement.as_ref() == text
                    && tab.content.get(range.clone()) != Some(text)
                    && tab.replace_wysiwyg_selection(range.clone(), text);
                if !applied {
                    tab.edit(range, &replacement);
                }
                if composing {
                    if text.is_empty() {
                        tab.ime_opened_line = opened_line;
                        tab.cancel_picture_ime_line();
                    }
                    tab.seal_history();
                }
            }
            self.refresh_find();
            window.refresh();
            cx.notify();
            return;
        }

        // 1. In WYSIWYG mode, preserve block prefixes when typing at start of line
        if mode == ViewMode::Wysiwyg && range.is_empty() && text != "\n" {
            let cursor = range.start;
            if let Some(tab) = self.active_tab_mut() {
                if tab.file_type.supports_markdown_features() {
                    let parsed = tab.parsed();
                    if let Some(pline) = parsed.line_at_offset(cursor) {
                        if (pline.quote_depth > 0
                            || matches!(
                                pline.kind(),
                                LineKind::Heading { .. }
                                    | LineKind::ListItem { .. }
                                    | LineKind::Blockquote
                            ))
                            && cursor < pline.prefix_end()
                        {
                            let target = pline.prefix_end();
                            range = target..target;
                        }
                    }
                }
            }
        }

        // 2. Handle Enter / Newline
        if text == "\n" {
            if let Some(tab) = self.active_tab_mut() {
                tab.smart_newline(false);
            }
            self.refresh_find();
            window.refresh();
            cx.notify();
            return;
        }

        // 2b. If WYSIWYG pending inline formats are armed, wrap newly typed text directly
        let has_pending = self
            .active_tab()
            .is_some_and(|tab| tab.has_pending_inline_formats());
        if mode == ViewMode::Wysiwyg && range.is_empty() && has_pending {
            if let Some(tab) = self.active_tab_mut() {
                tab.insert_text_in_mode(range, text, mode);
            }
            self.refresh_find();
            window.refresh();
            cx.notify();
            return;
        }

        // 3. Selection auto-wrapping or typing auto-pairing
        let markdown_tab = self
            .active_tab()
            .is_none_or(|tab| tab.file_type.supports_markdown_features());
        let pair_key = pairing_key(text, markdown_tab, !range.is_empty()).filter(|_| {
            // Picture and block-marker text goes on a line of its own. A
            // padded table cell needs to be materialized before inserting text.
            self.active_tab_mut().is_some_and(|tab| {
                tab.pending_table_col.is_none()
                    && (mode != ViewMode::Wysiwyg
                        || !(tab.range_on_picture(&range) || tab.range_on_block_marker(&range)))
            })
        });
        if let Some(ch) = pair_key {
            let is_wysiwyg = mode == ViewMode::Wysiwyg && markdown_tab;
            if !range.is_empty() {
                let closing = match ch {
                    '\'' | '`' if markdown_tab => Some(ch),
                    '*' | '_' | '~' if markdown_tab => Some(ch),
                    _ => code_pair_close(ch),
                };
                if let Some(close_ch) = closing {
                    if let Some(tab) = self.active_tab_mut() {
                        let wrap_range = if is_wysiwyg {
                            let parsed = tab.parsed();
                            if ch == '`'
                                && parsed.overlapping_line_span(range.clone(), 0).any(|idx| {
                                    parsed
                                        .resolve_line(idx, &tab.content)
                                        .inline_pairs()
                                        .any(|p| {
                                            p.kind == InlineTagKind::Code
                                                && range.start >= p.open_delim.start
                                                && range.end <= p.close_delim.end
                                        })
                                })
                            {
                                return;
                            }
                            widen_wysiwyg_wrap_range(&parsed, &tab.content, range.clone())
                        } else {
                            range.clone()
                        };
                        if let Some(selected) = tab.content.get(wrap_range.clone()) {
                            let selected_len = selected.len();
                            let wrapped = format!("{ch}{selected}{close_ch}");
                            tab.edit(wrap_range.clone(), &wrapped);
                            tab.caret.range =
                                (wrap_range.start + 1)..(wrap_range.start + 1 + selected_len);
                            tab.caret.reversed = false;
                            tab.refresh_cursor();
                        }
                    }
                    self.refresh_find();
                    window.refresh();
                    cx.notify();
                    return;
                }
            } else {
                let cursor = range.start;
                let (
                    suppress_overtype,
                    suppress_autopair,
                    starts_with_ch,
                    ends_with_double_tick,
                    prev_is_alnum,
                ) = if let Some(tab) = self.active_tab_mut() {
                    let (overtype_blocked, autopair_blocked) = if is_wysiwyg {
                        let parsed = tab.parsed();
                        parsed.resolve_line_at_offset(cursor, &tab.content).map_or(
                            (false, false),
                            |line| {
                                let in_hidden_interior = line
                                    .hidden_ranges_abs()
                                    .any(|h| cursor > h.start && cursor < h.end);
                                let at_link_or_multi_code_closer = line.inline_pairs().any(|p| {
                                    (p.kind == InlineTagKind::Link
                                        || (p.kind == InlineTagKind::Code
                                            && p.close_delim.len() > 1))
                                        && cursor >= p.close_delim.start
                                        && cursor < p.close_delim.end
                                });
                                let at_any_link_or_code_closer = line.inline_pairs().any(|p| {
                                    matches!(p.kind, InlineTagKind::Link | InlineTagKind::Code)
                                        && cursor >= p.close_delim.start
                                        && cursor < p.close_delim.end
                                });
                                let in_code_span = line.inline_pairs().any(|p| {
                                    p.kind == InlineTagKind::Code
                                        && cursor >= p.inner.start
                                        && cursor <= p.inner.end
                                });
                                (
                                    in_hidden_interior || at_link_or_multi_code_closer,
                                    in_hidden_interior
                                        || at_any_link_or_code_closer
                                        || (ch == '`' && in_code_span),
                                )
                            },
                        )
                    } else {
                        (false, false)
                    };
                    let starts =
                        cursor < tab.content.len() && tab.content[cursor..].starts_with(ch);
                    let double_tick = tab.content[..cursor].ends_with("``");
                    let alnum = cursor > 0
                        && tab.content[..cursor]
                            .chars()
                            .next_back()
                            .is_some_and(|c| c.is_alphanumeric());
                    (
                        overtype_blocked,
                        autopair_blocked,
                        starts,
                        double_tick,
                        alnum,
                    )
                } else {
                    (false, false, false, false, false)
                };
                // Over-typing closing bracket or quote
                let over_types = matches!(ch, ')' | ']' | '}' | '"')
                    || (markdown_tab && matches!(ch, '\'' | '`'));
                if over_types && !suppress_overtype && starts_with_ch {
                    if let Some(tab) = self.active_tab_mut() {
                        tab.caret.move_to(cursor + ch.len_utf8());
                        tab.refresh_cursor();
                    }
                    window.refresh();
                    cx.notify();
                    return;
                }

                // Auto-closing brackets and backticks
                let auto_pair = if suppress_autopair {
                    None
                } else {
                    match ch {
                        '(' => Some("()"),
                        '[' => Some("[]"),
                        '{' => Some("{}"),
                        // A third backtick starts a fence: no closer.
                        '`' if markdown_tab && !ends_with_double_tick => Some("``"),
                        '"' => {
                            if !prev_is_alnum {
                                Some("\"\"")
                            } else {
                                None
                            }
                        }
                        _ => None,
                    }
                };

                if let Some(pair) = auto_pair {
                    if let Some(tab) = self.active_tab_mut() {
                        tab.edit(range, pair);
                        tab.caret.move_to(cursor + ch.len_utf8());
                        tab.refresh_cursor();
                    }
                    self.refresh_find();
                    if ch == '[' {
                        // A second `[` opens the note picker for a link.
                        self.maybe_start_note_link(cx);
                    }
                    window.refresh();
                    cx.notify();
                    return;
                }
            }
        }

        if let Some(tab) = self.active_tab_mut() {
            tab.insert_text_in_mode(range, text, mode);
        }
        self.refresh_find();
        if text == "[" {
            self.maybe_start_note_link(cx);
        }
        window.refresh();
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.table_drag.is_some() || self.table_drag_press_held {
            let _ = swallow_table_drag_input(&mut self.table_drag, self.table_drag_press_held);
            window.refresh();
            cx.notify();
            return;
        }
        if self.forward_keystroke_to_field(new_text, window, cx)
            || self.input_blocked()
            || self.active_tab().is_some_and(|tab| tab.deferred_load)
        {
            return;
        }
        if self.active_tab().is_some_and(|tab| tab.is_read_only()) {
            self.show_error("PDF files are read-only.");
            cx.notify();
            window.refresh();
            return;
        }
        let range = range_utf16
            .as_ref()
            .and_then(|range| {
                self.active_tab()
                    .map(|tab| ordered_range(tab.range_from_utf16(range)))
            })
            .or_else(|| {
                self.active_tab()
                    .and_then(|tab| tab.marked_range.clone().map(ordered_range))
            })
            .or_else(|| self.active_tab().map(|tab| tab.selection_range()))
            .unwrap_or(0..0);
        let mode = self.effective_view_mode();
        // Composing at a picture starts on a line of its own.
        let range = if mode == ViewMode::Wysiwyg && !new_text.is_empty() {
            self.active_tab_mut()
                .filter(|tab| tab.marked_range.is_none())
                .and_then(|tab| tab.picture_open_line(&range))
                .unwrap_or(range)
        } else {
            range
        };
        let mut padded_ime_range: Option<Range<usize>> = None;
        if mode == ViewMode::Wysiwyg && !new_text.is_empty() {
            if let Some(tab) = self.active_tab_mut() {
                if let Some(target_col) = tab.pending_table_col.take() {
                    if range.is_empty() && tab.file_type.supports_markdown_features() {
                        let row_start = tab
                            .parsed()
                            .line_at_offset(range.start)
                            .filter(|l| {
                                matches!(l.kind(), LineKind::TableRow { .. })
                                    && range.start == l.source_end()
                            })
                            .map(|l| l.source_start());
                        if let Some(row_start) = row_start {
                            padded_ime_range =
                                tab.insert_into_padded_table_cell(row_start, target_col, new_text);
                        }
                    }
                }
            }
        }
        if let Some(text_range) = padded_ime_range {
            if let Some(tab) = self.active_tab_mut() {
                tab.marked_range = Some(text_range.clone());
                if let Some(selected) = new_selected_range {
                    let relative = ordered_range(range_from_utf16(new_text, &selected));
                    let sel_start = (text_range.start + relative.start).min(tab.content.len());
                    let sel_end = (text_range.start + relative.end).min(tab.content.len());
                    tab.caret.range = sel_start..sel_end;
                    tab.caret.reversed = false;
                    tab.refresh_cursor();
                }
            }
        } else {
            let start = range.start;
            if let Some(tab) = self.active_tab_mut() {
                let mut relative = new_selected_range
                    .map(|selected| ordered_range(range_from_utf16(new_text, &selected)));
                let preedit = tab.escape_ime_text(&range, new_text, &mut relative, mode);
                let opened_line = tab.ime_opened_line.take();
                tab.edit(range, &preedit);
                tab.ime_opened_line = opened_line;
                if new_text.is_empty() {
                    tab.cancel_picture_ime_line();
                    tab.marked_range = None;
                } else {
                    let end = (start + preedit.len()).min(tab.content.len());
                    tab.marked_range = Some(start..end);
                }
                if let Some(relative) = relative {
                    let sel_start = (start + relative.start).min(tab.content.len());
                    let sel_end = (start + relative.end).min(tab.content.len());
                    tab.caret.range = sel_start..sel_end;
                    tab.caret.reversed = false;
                    tab.refresh_cursor();
                }
            }
        }
        self.refresh_find();
        window.refresh();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = ordered_range(self.active_tab()?.range_from_utf16(&range_utf16));
        let paint = self.editor_paint.borrow();
        // Rows are in source order: binary-search the last one starting at or
        // before the range (none when the range precedes every row).
        let after = paint
            .rows
            .partition_point(|row| row.byte_start() <= range.start);
        let row = paint.rows.get(after.checked_sub(1)?)?;
        if !row.cells.is_empty() {
            if let Some(cell) = row
                .cells
                .iter()
                .find(|c| c.raw_range.start <= range.start && range.start <= c.raw_range.end)
            {
                if let Some(line) = cell
                    .lines
                    .iter()
                    .find(|l| {
                        range.start >= l.offset_map.line_start
                            && range.start <= l.offset_map.line_end
                    })
                    .or_else(|| cell.lines.first())
                {
                    let local_start = line.offset_map.source_to_display(range.start);
                    let local_end = line.offset_map.source_to_display(range.end);
                    let x0 = line.shaped.x_for_index(local_start);
                    let x1 = line.shaped.x_for_index(local_end);
                    return Some(Bounds::from_corners(
                        point(line.text_origin.x + x0, line.text_origin.y),
                        point(
                            line.text_origin.x + x1.max(x0),
                            line.text_origin.y + line.line_height,
                        ),
                    ));
                }
                return Some(Bounds::from_corners(
                    cell.text_origin,
                    point(cell.text_origin.x, cell.text_origin.y + row.line_height),
                ));
            }
        }
        let local_start = row.source_to_display(range.start);
        let local_end = row.source_to_display(range.end);
        let x0 = row.shaped.x_for_index(local_start);
        let x1 = row.shaped.x_for_index(local_end);
        Some(Bounds::from_corners(
            point(row.origin.x + x0, row.origin.y),
            point(row.origin.x + x1.max(x0), row.origin.y + row.line_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let parsed = self.wysiwyg_parsed();
        let content = self.active_tab().map(DocumentTab::tab_text);
        let utf8 = {
            let paint = self.editor_paint.borrow();
            index_for_position_in(&paint, parsed.as_deref(), content, point)?
        };
        Some(self.active_tab().map_or(0, |tab| tab.offset_to_utf16(utf8)))
    }
}
