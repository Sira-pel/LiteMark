//! Text insertion and deletion in source and WYSIWYG modes.

use super::wysiwyg_edit::{escape_unescaped_brackets, is_bracket_link, pairs_for_wysiwyg_edit};
use super::*;

impl DocumentTab {
    pub fn has_pending_inline_formats(&self) -> bool {
        let pf = self.pending_formats;
        pf.bold || pf.italic || pf.underline || pf.strike || pf.highlight || pf.code
    }

    pub fn insert_text_in_mode(&mut self, range: Range<usize>, text: &str, mode: ViewMode) {
        if self.is_read_only() {
            return;
        }
        if mode == ViewMode::Wysiwyg && self.file_type.supports_markdown_features() {
            if let Some(target_col) = self.pending_table_col.take() {
                if range.is_empty() && text != "\n" {
                    let row_start = {
                        let parsed = self.parsed();
                        parsed
                            .line_at_offset(range.start)
                            .filter(|l| {
                                matches!(l.kind(), LineKind::TableRow { .. })
                                    && range.start == l.source_end()
                            })
                            .map(|l| l.source_start())
                    };
                    if let Some(line_start) = row_start {
                        let pf = self.pending_formats;
                        let formatted;
                        let payload =
                            if self.has_pending_inline_formats() && !text.trim().is_empty() {
                                let flags = FormatFlags {
                                    bold: pf.bold,
                                    italic: pf.italic,
                                    underline: pf.underline,
                                    strike: pf.strike,
                                    highlight: pf.highlight,
                                    code: pf.code,
                                };
                                let (open, close) = wrap_delimiters(&flags);
                                formatted = format!("{open}{text}{close}");
                                formatted.as_str()
                            } else {
                                text
                            };
                        if self
                            .insert_into_padded_table_cell(line_start, target_col, payload)
                            .is_some()
                        {
                            // Only a successful insert uses up the pending formats.
                            if payload.len() != text.len() {
                                self.pending_formats = ActiveFormats::default();
                            }
                            return;
                        }
                    }
                }
            }
        } else {
            self.pending_table_col = None;
        }
        if mode == ViewMode::Wysiwyg
            && self.file_type.supports_markdown_features()
            && self.picture_insert(range.clone(), text)
        {
            return;
        }
        if mode == ViewMode::Wysiwyg
            && self.file_type.supports_markdown_features()
            && self.block_marker_insert(range.clone(), text)
        {
            return;
        }
        if mode == ViewMode::Wysiwyg
            && self.file_type.supports_markdown_features()
            && !range.is_empty()
            && !text.is_empty()
            && text != "\n"
            && self.replace_wysiwyg_selection(range.clone(), text)
        {
            return;
        }
        if text.trim().is_empty() {
            if mode == ViewMode::Wysiwyg
                && self.file_type.supports_markdown_features()
                && range.is_empty()
                && !text.is_empty()
            {
                let close_hit = {
                    let parsed = self.parsed();
                    // A Markdown closer cannot sit right after whitespace, so whitespace
                    // typed at the end of a `*`/`**`/`~~` span goes after the whole
                    // closing run; the span's formats stay armed for what is typed
                    // next. Extra whitespace keeps stacking outside the closer.
                    let line_pairs = line_pair_refs(&parsed, &self.content, range.start);
                    let pair = line_pairs
                        .iter()
                        .rev()
                        .find(|p| {
                            matches!(
                                p.kind,
                                InlineTagKind::Bold
                                    | InlineTagKind::Italic
                                    | InlineTagKind::Strike
                                    | InlineTagKind::Highlight
                                    | InlineTagKind::Underline
                                    | InlineTagKind::Code
                            ) && range.start == p.close_delim.start
                                && !line_pairs.iter().any(|o| {
                                    o.kind != InlineTagKind::Link
                                        && o.inner.start <= p.inner.start
                                        && o.inner.end >= p.inner.end
                                        && o.inner != p.inner
                                })
                        })
                        .cloned();
                    pair.map(|pair| {
                        let pending = if self.has_pending_inline_formats() {
                            self.pending_formats
                        } else {
                            pending_formats_at(&parsed, &self.content, range.start)
                        };
                        let at = span_close_end(&parsed, &pair);
                        (at, pending)
                    })
                };
                if let Some((at, pending)) = close_hit {
                    self.edit(at..at, text);
                    self.pending_formats = pending;
                    self.caret
                        .move_to(floor_boundary(&self.content, at + text.len()));
                    self.refresh_cursor();
                    return;
                }
            }
            let pf = self.pending_formats;
            self.edit_text_in_mode(range, text, mode);
            self.pending_formats = pf;
            return;
        }
        if mode == ViewMode::Wysiwyg
            && self.file_type.supports_markdown_features()
            && range.is_empty()
            && !text.is_empty()
            && text != "\n"
        {
            let pf = self.pending_formats;
            if self.has_pending_inline_formats() {
                let extended = {
                    let parsed = self.parsed();
                    // The armed formats extend a span ending right at the caret
                    // (with or without a trailing space) or continue a subset of its formats.
                    extend_or_splice_span(&self.content, &parsed, &pf, range.start, text)
                };
                if let Some((run_range, repl, caret)) = extended {
                    self.pending_formats = ActiveFormats::default();
                    self.edit_text_in_mode(run_range, &repl, mode);
                    self.caret.move_to(floor_boundary(&self.content, caret));
                    self.refresh_cursor();
                    return;
                }
            }
            if pf.bold || pf.italic || pf.underline || pf.strike || pf.highlight || pf.code {
                let flags = FormatFlags {
                    bold: pf.bold,
                    italic: pf.italic,
                    underline: pf.underline,
                    strike: pf.strike,
                    highlight: pf.highlight,
                    code: pf.code,
                };
                let lead_len = text.len() - text.trim_start().len();
                let trail_len = text.len() - text.trim_end().len();
                let lead_ws = &text[..lead_len];
                let trail_ws = &text[text.len() - trail_len..];
                let core = &text[lead_len..text.len() - trail_len];
                // The span's own delimiter characters inside the typed text
                // would end the span early; escape them so it stays intact.
                // Every armed marker needs escaping, not just the first one.
                let mut core_owned = core.to_string();
                if pf.strike {
                    core_owned = core_owned.replace('~', "\\~");
                }
                if pf.highlight {
                    core_owned = core_owned.replace('=', "\\=");
                }
                if pf.bold || pf.italic {
                    core_owned = core_owned.replace('*', "\\*");
                }
                let core = core_owned.as_str();

                let (open, close) = wrap_delimiters(&flags);
                let wrapped = format!("{}{}{}{}{}", lead_ws, open, core, close, trail_ws);
                let close_start = wrapped.len() - trail_ws.len() - close.len();
                let cursor_after = if trail_len > 0 {
                    range.start + wrapped.len()
                } else {
                    range.start + close_start
                };
                if trail_len == 0 {
                    self.pending_formats = ActiveFormats::default();
                }
                self.next_edit_opens_span_group = true;
                self.edit_text_in_mode(range, &wrapped, mode);
                self.caret
                    .move_to(floor_boundary(&self.content, cursor_after));
                self.refresh_cursor();
                return;
            }
        }
        // Typing a span's own delimiter characters inside it would end the
        // span early: escape them so the span stays intact. Backticks cannot
        // be escaped inside a code span, so the span is re-fenced with a
        // longer backtick run instead.
        let mut escaped: Option<String> = None;
        let mut refence_pair: Option<InlinePair> = None;
        let has_escapable_delim = text
            .as_bytes()
            .iter()
            .any(|&b| matches!(b, b'`' | b'*' | b'_' | b'~' | b'=' | b'[' | b']' | b'\\'));
        if mode == ViewMode::Wysiwyg
            && self.file_type.supports_markdown_features()
            && range.is_empty()
            && has_escapable_delim
        {
            let parsed = self.parsed();
            let pairs: Vec<_> =
                pairs_for_wysiwyg_edit(&self.content, &parsed, range.start).collect();
            let enclosing: Vec<_> = pairs
                .iter()
                .filter(|p| range.start >= p.inner.start && range.start <= p.inner.end)
                .collect();
            // The innermost span decides for code (its content is literal);
            // otherwise every enclosing span's own marker needs escaping.
            if let Some(code_pair) = enclosing.iter().find(|p| p.kind == InlineTagKind::Code) {
                if text.contains('`') {
                    refence_pair = Some((*code_pair).clone());
                }
            } else if !enclosing.is_empty() {
                let has =
                    |kinds: &[InlineTagKind]| enclosing.iter().any(|p| kinds.contains(&p.kind));
                let has_star_emph = enclosing.iter().any(|p| {
                    matches!(p.kind, InlineTagKind::Bold | InlineTagKind::Italic)
                        && self.content.as_bytes().get(p.open_delim.start) == Some(&b'*')
                });
                let has_under_emph = enclosing.iter().any(|p| {
                    matches!(p.kind, InlineTagKind::Bold | InlineTagKind::Italic)
                        && self.content.as_bytes().get(p.open_delim.start) == Some(&b'_')
                });
                let has_bracket_link = enclosing.iter().any(|p| is_bracket_link(&self.content, p));
                let mut out = text.to_string();
                if has_star_emph {
                    out = out.replace('*', "\\*");
                }
                if has_under_emph {
                    out = out.replace('_', "\\_");
                }
                if has(&[InlineTagKind::Strike]) {
                    out = out.replace('~', "\\~");
                }
                if has(&[InlineTagKind::Highlight]) {
                    out = out.replace('=', "\\=");
                }
                if has_bracket_link && out.contains(['[', ']', '\\']) {
                    out = escape_unescaped_brackets(&out);
                }
                if out != text {
                    escaped = Some(out);
                }
            }
        }
        if let Some(pair) = refence_pair {
            // The backtick is literal content: re-fence the span
            // with a longer run so it stays intact.
            self.refence_code_span(&pair, range.start, text);
            return;
        }
        let text = escaped.as_deref().unwrap_or(text);

        // A literally typed `<` must not start an HTML tag (`<u>a<b>c</u>`);
        // escape it so it renders as text. Skipped inside code spans, whose
        // content is literal.
        if mode == ViewMode::Wysiwyg
            && self.file_type.supports_markdown_features()
            && range.is_empty()
            && text.len() <= 4
            && text.chars().count() == 1
        {
            let is_lt = text == "<";
            let typed_tag_cont = !is_lt
                && text
                    .as_bytes()
                    .first()
                    .is_some_and(|&b| b.is_ascii_alphabetic() || b == b'/');
            let starts_tag = is_lt
                && self
                    .content
                    .as_bytes()
                    .get(range.start)
                    .is_some_and(|&b| b.is_ascii_alphabetic() || b == b'/');
            let prev_is_lt = typed_tag_cont
                && range.start > 0
                && self.content[..range.start].ends_with('<')
                && !crate::markdown::engine::is_escaped_at(
                    self.content.as_bytes(),
                    range.start - 1,
                );
            if starts_tag || prev_is_lt {
                let in_code = {
                    let parsed = self.parsed();
                    line_pair_refs(&parsed, &self.content, range.start)
                        .iter()
                        .any(|p| {
                            p.kind == InlineTagKind::Code
                                && range.start > p.inner.start
                                && range.start < p.inner.end
                        })
                };
                if !in_code {
                    if starts_tag {
                        let escaped = format!("\\{text}");
                        let start = range.start;
                        self.pending_formats = ActiveFormats::default();
                        self.edit_text_in_mode(start..start, &escaped, mode);
                        self.caret
                            .move_to(floor_boundary(&self.content, start + escaped.len()));
                        self.refresh_cursor();
                        return;
                    }
                    if prev_is_lt {
                        // The `<` right before the caret becomes `\<` and the
                        // typed character follows it, in one edit.
                        let lt = range.start - 1;
                        let repl = format!("\\<{text}");
                        let caret = lt + repl.len();
                        self.pending_formats = ActiveFormats::default();
                        self.edit_text_in_mode(lt..range.start, &repl, mode);
                        self.caret.move_to(floor_boundary(&self.content, caret));
                        self.refresh_cursor();
                        return;
                    }
                }
            }
        }
        self.pending_formats = ActiveFormats::default();
        if mode == ViewMode::Wysiwyg
            && self.file_type.supports_markdown_features()
            && !range.is_empty()
        {
            let text = self.escape_brackets_in_link_label(&range, text);
            self.edit_text_in_mode(range, &text, mode);
        } else {
            self.edit_text_in_mode(range, text, mode);
        }
    }

    /// Typing a backtick inside a code span cannot be escaped (backslash is
    /// literal inside code); re-fence the whole span with a longer backtick
    /// run so the span stays intact.
    pub(super) fn refence_code_span(&mut self, pair: &InlinePair, caret: usize, text: &str) {
        let inner_start = pair.inner.start;
        let inner_end = pair.inner.end;
        let mut new_inner = String::with_capacity(inner_end - inner_start + text.len());
        new_inner.push_str(&self.content[inner_start..caret]);
        new_inner.push_str(text);
        new_inner.push_str(&self.content[caret..inner_end]);
        let mut max_run = 0usize;
        let mut run = 0usize;
        for c in new_inner.chars() {
            if c == '`' {
                run += 1;
                max_run = max_run.max(run);
            } else {
                run = 0;
            }
        }
        let open_ticks = self.content[pair.open_delim.clone()]
            .bytes()
            .take_while(|&b| b == b'`')
            .count();
        let fence = "`".repeat(max_run.max(open_ticks.saturating_sub(1)) + 1);
        let needs_pad = new_inner.starts_with('`')
            || new_inner.ends_with('`')
            || (new_inner.starts_with(' ')
                && new_inner.ends_with(' ')
                && new_inner.bytes().any(|b| b != b' '));
        let (repl, pad) = if needs_pad {
            (format!("{fence} {new_inner} {fence}"), 1usize)
        } else {
            (format!("{fence}{new_inner}{fence}"), 0usize)
        };
        let caret_after =
            pair.open_delim.start + fence.len() + pad + (caret - inner_start) + text.len();
        self.edit_text_in_mode(
            pair.open_delim.start..pair.close_delim.end,
            &repl,
            ViewMode::Wysiwyg,
        );
        self.caret
            .move_to(floor_boundary(&self.content, caret_after));
        self.refresh_cursor();
    }

    pub fn smart_backspace_in_mode(&mut self, mode: ViewMode) -> bool {
        self.pending_formats = ActiveFormats::default();
        if mode == ViewMode::Raw || !self.file_type.supports_markdown_features() {
            return self.smart_backspace();
        }
        if self.is_read_only() {
            return false;
        }
        if self.picture_remove(false)
            || self.picture_guard_join_back()
            || self.block_marker_backspace()
        {
            return true;
        }
        if !self.selection_range().is_empty() {
            let range = self.selection_range();
            self.delete_wysiwyg_selection(range);
            return true;
        }
        let cursor = self.cursor_offset();
        if cursor == 0 {
            return false;
        }
        enum BackspaceAction {
            DeleteSpan {
                start: usize,
                end: usize,
            },
            DeleteLastGrapheme {
                prev_g: usize,
                prev_vis: usize,
                caret_after: usize,
            },
            Fallthrough,
        }
        let action = {
            let parsed = self.parsed();

            // Guard table pipe delimiters in WYSIWYG mode
            if let Some(pline) = parsed.line_at_offset(cursor) {
                if let Some(row) = parsed.table_row_ref(pline) {
                    let at_cell_start_or_pipe = row
                        .raw_cells()
                        .zip(row.cells())
                        .find(|(rc, _)| cursor >= rc.start && cursor <= rc.end)
                        .map(|(_, c)| cursor <= c.start)
                        .unwrap_or(true);
                    if at_cell_start_or_pipe {
                        return false;
                    }
                }
            }

            // 1. Check if cursor is inside or immediately after an InlinePair
            let mut found = BackspaceAction::Fallthrough;
            let pairs: Vec<_> = pairs_for_wysiwyg_edit(&self.content, &parsed, cursor).collect();
            for pair in pairs.iter().rev() {
                let group_end = span_close_end(&parsed, pair);
                let prev_vis = if cursor >= pair.inner.end && cursor <= group_end {
                    pair.inner.end
                } else {
                    cursor
                };
                if prev_vis > pair.inner.start && prev_vis <= pair.inner.end {
                    let prev_g = parsed
                        .resolve_line_at_offset(prev_vis, &self.content)
                        .and_then(|l| l.substitution_ending_or_containing(prev_vis))
                        .map_or_else(
                            || previous_grapheme(&self.content, prev_vis),
                            |sub| sub.start,
                        );
                    if prev_g <= pair.inner.start && prev_vis == pair.inner.end {
                        // Only 1 visible grapheme or entity inside this formatted span! Delete the whole span + delimiters!
                        let start = span_open_start(&parsed, pair);
                        found = BackspaceAction::DeleteSpan {
                            start,
                            end: group_end,
                        };
                        break;
                    } else if cursor >= pair.inner.end && cursor <= group_end {
                        // Cursor was right outside the closing run -> delete the last
                        // visible grapheme or entity inside `word`; never split a delimiter.
                        let deleted = prev_vis - prev_g;
                        found = BackspaceAction::DeleteLastGrapheme {
                            prev_g,
                            prev_vis,
                            caret_after: group_end - deleted,
                        };
                        break;
                    }
                }
            }
            if matches!(found, BackspaceAction::Fallthrough) {
                let prev_vis = skip_hidden_left(&parsed, &self.content, cursor);
                if let Some(sub) = parsed
                    .resolve_line_at_offset(prev_vis, &self.content)
                    .and_then(|l| l.substitution_ending_or_containing(prev_vis))
                {
                    found = BackspaceAction::DeleteSpan {
                        start: sub.start,
                        end: sub.end,
                    };
                }
            }
            found
        };

        match action {
            BackspaceAction::DeleteSpan { start, end } => {
                self.edit(start..end, "");
                self.caret.move_to(start);
                self.refresh_cursor();
                true
            }
            BackspaceAction::DeleteLastGrapheme {
                prev_g,
                prev_vis,
                caret_after,
            } => {
                let suffix_growth = self.edit_text_in_mode(prev_g..prev_vis, "", mode);
                self.caret
                    .move_to(floor_boundary(&self.content, caret_after + suffix_growth));
                self.refresh_cursor();
                true
            }
            BackspaceAction::Fallthrough => self.smart_backspace_impl(mode),
        }
    }

    pub fn delete_forward_in_mode(&mut self, mode: ViewMode) {
        if self.is_read_only() {
            return;
        }
        if mode == ViewMode::Wysiwyg
            && (self.picture_remove(true)
                || self.picture_guard_join()
                || self.block_marker_delete())
        {
            return;
        }
        if !self.selection_range().is_empty() {
            let range = self.selection_range();
            if mode == ViewMode::Wysiwyg {
                self.delete_wysiwyg_selection(range);
            } else {
                self.edit_removing(range);
            }
            return;
        }
        let cursor = self.cursor_offset();
        if cursor >= self.content.len() {
            return;
        }
        if mode == ViewMode::Wysiwyg && self.file_type.supports_markdown_features() {
            enum DeleteAction {
                Done,
                JoinLines {
                    range: Range<usize>,
                },
                DeleteSpan {
                    start: usize,
                    end: usize,
                },
                DeleteChar {
                    start: usize,
                    end: usize,
                    caret_after: usize,
                },
                Raw,
            }
            let action = {
                let parsed = self.parsed();
                if let Some(line_idx) = parsed.line_index_at(cursor) {
                    let pline = parsed.resolve_line(line_idx, &self.content);
                    if let Some(row) = parsed.table_row_ref(&pline) {
                        let at_cell_end_or_pipe = row
                            .raw_cells()
                            .zip(row.cells())
                            .find(|(rc, _)| cursor >= rc.start && cursor <= rc.end)
                            .map(|(_, c)| cursor >= c.end)
                            .unwrap_or(true);
                        if at_cell_end_or_pipe {
                            return;
                        }
                    }
                    let vend = visible_line_end(&pline, self.view_mode);
                    if cursor == vend
                        && (vend < pline.source_end()
                            || line_ending_len(&self.content, pline.source_end()) > 0)
                    {
                        let after = pline.source_end();
                        let break_len = line_ending_len(&self.content, after);
                        if break_len > 0 {
                            // The joined line's hidden marker would show as text.
                            let text_line = |k: LineKind| {
                                matches!(
                                    k,
                                    LineKind::Paragraph
                                        | LineKind::Heading { .. }
                                        | LineKind::Blockquote
                                        | LineKind::ListItem { .. }
                                )
                            };
                            let next_is_block = parsed.lines.get(line_idx + 1).is_some_and(|n| {
                                matches!(
                                    n.kind(),
                                    LineKind::Heading { .. }
                                        | LineKind::Blockquote
                                        | LineKind::ListItem { .. }
                                )
                            });
                            let own_text = pline.source_start()
                                + block_prefix_in_parsed(
                                    &parsed,
                                    &self.content,
                                    pline.source_start(),
                                );
                            let strip = if text_line(pline.kind())
                                && next_is_block
                                && own_text < cursor
                            {
                                block_prefix_in_parsed(&parsed, &self.content, after + break_len)
                            } else {
                                0
                            };
                            let join_start = if !matches!(pline.kind(), LineKind::Heading { .. })
                                && vend < pline.source_end()
                            {
                                vend
                            } else {
                                after
                            };
                            DeleteAction::JoinLines {
                                range: join_start..after + break_len + strip,
                            }
                        } else {
                            DeleteAction::Done
                        }
                    } else {
                        // Delete skips hidden delimiters like Backspace does, and
                        // drops a span whose last visible grapheme it removes
                        // instead of leaving lone markers behind.
                        let next_vis = next_visible_pos(&parsed, &self.content, cursor);
                        if next_vis >= self.content.len() {
                            return;
                        }
                        let (next_vis, next_end) = parsed
                            .resolve_line_at_offset(next_vis, &self.content)
                            .and_then(|l| l.substitution_starting_or_containing(next_vis))
                            .map_or_else(
                                || (next_vis, next_grapheme(&self.content, next_vis)),
                                |sub| (sub.start, sub.end),
                            );
                        let mut found = None;
                        for pair in line_pair_refs(&parsed, &self.content, next_vis)
                            .iter()
                            .rev()
                        {
                            if next_vis < pair.inner.start || next_vis >= pair.inner.end {
                                continue;
                            }
                            let only = next_vis <= pair.inner.start && next_end >= pair.inner.end;
                            if only {
                                found = Some(DeleteAction::DeleteSpan {
                                    start: span_open_start(&parsed, pair),
                                    end: span_close_end(&parsed, pair),
                                });
                            } else {
                                found = Some(DeleteAction::DeleteChar {
                                    start: next_vis,
                                    end: next_end,
                                    caret_after: cursor.min(next_vis),
                                });
                            }
                            break;
                        }
                        found.unwrap_or_else(|| DeleteAction::DeleteChar {
                            start: next_vis,
                            end: next_end,
                            caret_after: cursor.min(next_vis),
                        })
                    }
                } else {
                    DeleteAction::Raw
                }
            };

            match action {
                DeleteAction::Done => return,
                DeleteAction::JoinLines { range } => {
                    self.edit_removing(range);
                    return;
                }
                DeleteAction::DeleteSpan { start, end } => {
                    self.edit(start..end, "");
                    self.caret.move_to(floor_boundary(&self.content, start));
                    self.refresh_cursor();
                    return;
                }
                DeleteAction::DeleteChar {
                    start,
                    end,
                    caret_after,
                } => {
                    self.edit_text_in_mode(start..end, "", mode);
                    self.caret
                        .move_to(floor_boundary(&self.content, caret_after));
                    self.refresh_cursor();
                    return;
                }
                DeleteAction::Raw => {}
            }
        }
        let next = next_grapheme(&self.content, cursor);
        self.edit_text_in_mode(cursor..next, "", mode);
    }

    pub fn delete_word_left(&mut self) {
        if self.is_read_only() {
            return;
        }
        if self.picture_remove(false)
            || self.picture_guard_join_back()
            || self.block_marker_backspace()
        {
            return;
        }
        if !self.caret.range.is_empty() {
            let range = self.selection_range();
            self.delete_wysiwyg_selection(range);
        } else {
            let cursor = self.cursor_offset();
            match self.visible_word_step(cursor, false) {
                Some(super::word_nav::WordStep::Range(range)) => {
                    self.delete_visible_range(range);
                    return;
                }
                Some(super::word_nav::WordStep::Edge) => {
                    self.smart_backspace_in_mode(ViewMode::Wysiwyg);
                    return;
                }
                None => {}
            }
            let target = crate::model::text_ops::word_left(&self.content, cursor);
            if target < cursor {
                self.edit(target..cursor, "");
            }
        }
    }

    pub fn delete_word_right(&mut self) {
        if self.is_read_only() {
            return;
        }
        if self.picture_remove(true) || self.picture_guard_join() || self.block_marker_delete() {
            return;
        }
        if !self.caret.range.is_empty() {
            let range = self.selection_range();
            self.delete_wysiwyg_selection(range);
        } else {
            let cursor = self.cursor_offset();
            match self.visible_word_step(cursor, true) {
                Some(super::word_nav::WordStep::Range(range)) => {
                    self.delete_visible_range(range);
                    return;
                }
                Some(super::word_nav::WordStep::Edge) => {
                    // A heading's hidden closer is never deleted by a word step.
                    let parsed = self.parsed();
                    let before_closer = parsed
                        .resolve_line_at_offset(cursor, &self.content)
                        .is_some_and(|line| {
                            let vend = visible_line_end(&line, self.view_mode);
                            vend < line.source_end() && cursor <= vend
                        });
                    if !before_closer {
                        // At a line end: join the next line (guards apply),
                        // then take its first visible word, as in a raw view.
                        let ending = line_ending_len(&self.content, cursor);
                        let before_len = self.content.len();
                        self.delete_forward_in_mode(ViewMode::Wysiwyg);
                        if ending > 0
                            && self.content.len() + ending == before_len
                            && self.cursor_offset() == cursor
                        {
                            if let Some(super::word_nav::WordStep::Range(range)) =
                                self.visible_word_step(cursor, true)
                            {
                                self.delete_visible_range(range);
                            }
                        }
                    }
                    return;
                }
                None => {}
            }
            let mut target = crate::model::text_ops::word_right(&self.content, cursor);
            if self.view_mode == ViewMode::Wysiwyg && self.file_type.supports_markdown_features() {
                let parsed = self.parsed();
                if let Some(line) = parsed.resolve_line_at_offset(cursor, &self.content) {
                    let vend = visible_line_end(&line, self.view_mode);
                    if vend < line.source_end() && cursor <= vend && target > vend {
                        target = vend;
                    }
                }
            }
            if target > cursor {
                self.delete_wysiwyg_selection(cursor..target);
            }
        }
    }

    pub fn delete_to_line_start(&mut self) {
        if self.is_read_only() {
            return;
        }
        if !self.caret.range.is_empty() {
            let range = self.selection_range();
            self.delete_wysiwyg_selection(range);
        } else {
            let cursor = self.cursor_offset();
            let target = crate::model::text_ops::home_offset(&self.content, cursor);
            let end = if self.view_mode == ViewMode::Wysiwyg
                && self.file_type.supports_markdown_features()
            {
                let parsed = self.parsed();
                match parsed.resolve_line_at_offset(cursor, &self.content) {
                    Some(line) => {
                        let vend = visible_line_end(&line, self.view_mode);
                        if cursor == vend && vend < line.source_end() {
                            line.source_end()
                        } else {
                            cursor
                        }
                    }
                    None => cursor,
                }
            } else {
                cursor
            };
            if target < end {
                self.delete_wysiwyg_selection(target..end);
            }
        }
    }

    pub fn delete_to_line_end(&mut self) {
        if self.is_read_only() {
            return;
        }
        if !self.caret.range.is_empty() {
            let range = self.selection_range();
            self.delete_wysiwyg_selection(range);
        } else {
            let cursor = self.cursor_offset();
            let raw = crate::model::text_ops::line_end(&self.content, cursor);
            let target = if self.view_mode == ViewMode::Wysiwyg
                && self.file_type.supports_markdown_features()
            {
                let parsed = self.parsed();
                parsed
                    .resolve_line_at_offset(cursor, &self.content)
                    .map_or(raw, |line| {
                        let vend = visible_line_end(&line, self.view_mode);
                        if cursor < vend {
                            let end = line.source_end();
                            end + line_ending_len(&self.content, end).saturating_sub(1)
                        } else {
                            vend
                        }
                    })
            } else {
                raw
            };
            if target > cursor {
                self.delete_wysiwyg_selection(cursor..target);
            }
        }
    }
}

pub(super) fn cmd_selects_placeholder(cmd: &str) -> bool {
    matches!(
        cmd,
        "bold" | "italic" | "underline" | "strike" | "highlight" | "code" | "link"
    )
}

pub(super) fn placeholder_prefix_len(cmd: &str) -> usize {
    match cmd {
        "bold" => 2,
        "italic" | "code" => 1,
        "underline" => 3,
        "strike" | "highlight" => 2,
        "link" => 1,
        _ => 0,
    }
}

pub(super) fn placeholder_len(cmd: &str) -> usize {
    match cmd {
        "bold" => "bold text".len(),
        "italic" => "italic text".len(),
        "underline" => "underlined".len(),
        "strike" => "strikethrough".len(),
        "highlight" => "highlighted".len(),
        "code" => "code".len(),
        "link" => "link".len(),
        _ => 0,
    }
}
