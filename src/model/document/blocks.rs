//! Block-level edits: indent and outdent, heading, list, quote and code block toggles.

use super::*;

impl DocumentTab {
    /// First and one-past-last byte of the lines a Tab or Shift+Tab touches. In
    /// code, a selection that ends exactly at the start of a line leaves that line out.
    pub(super) fn indent_target_lines(&self, range: &Range<usize>) -> (usize, usize) {
        let start_line = home_offset(&self.content, range.start);
        let mut end = range.end;
        if !self.file_type.supports_markdown_features()
            && range.end > range.start
            && home_offset(&self.content, range.end) == range.end
        {
            end -= line_ending_len_before(&self.content, range.end);
        }
        (start_line, line_end(&self.content, end).max(start_line))
    }

    /// For the list item at `line_start`: its indent, and the nearest
    /// preceding item at the same or a shallower level (`shallower` limits it
    /// to strictly shallower, the parent) as `(indent, marker width)`. `None`
    /// when the line is not a list item, or tabs make the widths unreliable.
    fn list_neighbor(
        &mut self,
        line_start: usize,
        shallower: bool,
    ) -> Option<(usize, Option<(usize, usize)>)> {
        if !self.file_type.supports_markdown_features() {
            return None;
        }
        let parsed = self.parsed();
        let has_tab = |at: usize, indent: usize| self.content[at..at + indent].contains('\t');
        let current = accepted_list_marker_in(&parsed, &self.content, line_start)?;
        if has_tab(line_start, current.indent_bytes) {
            return None;
        }
        let index = parsed.line_index_at(line_start)?;
        for line in parsed.lines[..index].iter().rev() {
            match line.kind() {
                LineKind::Empty => continue,
                LineKind::ListItem { .. } => {
                    let found =
                        accepted_list_marker_in(&parsed, &self.content, line.source_start())?;
                    if has_tab(line.source_start(), found.indent_bytes) {
                        return None;
                    }
                    let fits = if shallower {
                        found.indent_bytes < current.indent_bytes
                    } else {
                        found.indent_bytes <= current.indent_bytes
                    };
                    if fits {
                        let width = found.marker_end - found.indent_bytes;
                        return Some((current.indent_bytes, Some((found.indent_bytes, width))));
                    }
                }
                _ => break,
            }
        }
        Some((current.indent_bytes, None))
    }

    /// Spaces a Tab adds to the list item at `line_start`: enough to line it
    /// up under the text of the item it nests in (3 under `1. `, 2 under
    /// `- `). `None` falls back to the ordinary indent step.
    fn list_indent_pad(&mut self, line_start: usize) -> Option<String> {
        let (indent, found) = self.list_neighbor(line_start, false)?;
        let (found_indent, width) = found?;
        let nested = found_indent + width;
        (nested > indent).then(|| " ".repeat(nested - indent))
    }

    /// Spaces a Shift+Tab removes from the list item at `line_start`: back
    /// to the level of the item it nests in.
    fn list_outdent_width(&mut self, line_start: usize) -> Option<usize> {
        let (indent, found) = self.list_neighbor(line_start, true)?;
        let parent_indent = found.map_or(0, |(found_indent, _)| found_indent);
        (indent > parent_indent).then_some(indent - parent_indent)
    }

    /// The number a numbered item gets when Tab or Shift+Tab moves it to
    /// `target` indent: one more than the numbered item already at that level
    /// just above (a sub-list being continued, or the outer list on Shift+Tab),
    /// else 1. CommonMark only nests a numbered list that starts at 1; a
    /// nested `2.` would read as text of the item above.
    fn number_at_level(&mut self, line_start: usize, target: usize) -> usize {
        let parsed = self.parsed();
        let Some(index) = parsed.line_index_at(line_start) else {
            return 1;
        };
        for line in parsed.lines[..index].iter().rev() {
            match line.kind() {
                LineKind::Empty => continue,
                LineKind::ListItem { .. } => {
                    let Some(found) =
                        accepted_list_marker_in(&parsed, &self.content, line.source_start())
                    else {
                        return 1;
                    };
                    if found.indent_bytes > target {
                        continue;
                    }
                    if found.indent_bytes == target && found.ordered {
                        return found.number.saturating_add(1);
                    }
                    return 1;
                }
                _ => return 1,
            }
        }
        1
    }

    /// Renumber the numbered items among `lines` (the selected lines after a
    /// Tab or Shift+Tab, starting at `start_line` in the text before the
    /// edit) that were at `level` indent: they count up from `first`. Lines
    /// at other levels keep their numbers. Returns how much the first line
    /// grew or shrank, for the caret, the number the next item would get, and
    /// the delimiter of the items renumbered.
    fn renumber_moved_items(
        &mut self,
        start_line: usize,
        lines: &mut [String],
        level: usize,
        first: usize,
    ) -> (isize, usize, Option<u8>) {
        let parsed = self.parsed();
        let mut next = first;
        let mut first_delta = 0isize;
        let mut punct = None;
        let mut at = start_line;
        for (i, line) in lines.iter_mut().enumerate() {
            let original_len = self.content[at..]
                .find('\n')
                .unwrap_or(self.content.len() - at);
            let marker = accepted_list_marker_in(&parsed, &self.content, at);
            at += original_len + 1;
            let Some(marker) = marker else { continue };
            if !marker.ordered || marker.indent_bytes != level {
                continue;
            }
            let digits_at = line.len() - line.trim_start_matches(' ').len();
            let digits = line[digits_at..]
                .bytes()
                .take_while(u8::is_ascii_digit)
                .count();
            if digits == 0 {
                continue;
            }
            punct.get_or_insert(marker.punct);
            let number = next.to_string();
            next = next.saturating_add(1);
            let before = line.len();
            line.replace_range(digits_at..digits_at + digits, &number);
            if i == 0 {
                first_delta = line.len() as isize - before as isize;
            }
        }
        (first_delta, next, punct)
    }

    pub fn indent(&mut self) {
        if self.is_read_only() || self.range_on_picture(&self.selection_range()) {
            return;
        }
        let range = self.selection_range();
        let markdown = self.file_type.supports_markdown_features();
        let style = self.indent_style;
        if !markdown && range.is_empty() {
            // A lone caret inserts up to the next indent stop.
            let line_start = home_offset(&self.content, range.start);
            let text = match style {
                IndentStyle::Tabs => "\t".to_string(),
                IndentStyle::Spaces(_) => {
                    let width = style.width();
                    let mut col = 0;
                    for c in self.content[line_start..range.start].chars() {
                        col = if c == '\t' {
                            (col / TAB_DISPLAY_COLUMNS + 1) * TAB_DISPLAY_COLUMNS
                        } else {
                            col + 1
                        };
                    }
                    " ".repeat(width - col % width)
                }
            };
            self.edit(range, &text);
            self.refresh_cursor();
            return;
        }
        let (start_line, end_line) = self.indent_target_lines(&range);
        // A list item nests under the item above it, so the step is that
        // item's marker width; every selected line moves by the same amount.
        let list_pad = if markdown {
            self.list_indent_pad(start_line)
        } else {
            None
        };
        // Where the moved level's numbers restart, decided before the edit.
        let level = self.content[start_line..]
            .bytes()
            .take_while(|b| *b == b' ')
            .count();
        let numbering = list_pad
            .as_ref()
            .map(|pad| self.number_at_level(start_line, level + pad.len()));
        let list_moved = numbering.is_some();
        let unit = list_pad.unwrap_or_else(|| style.unit());
        let lines_str = self.content[start_line..end_line].to_string();
        let mut modified = Vec::new();
        let mut first_added: isize = 0;
        let last = lines_str.split('\n').count() - 1;
        for (i, line) in lines_str.split('\n').enumerate() {
            let blank = line.trim().is_empty();
            // An empty last line of a multi-line selection (the "line" after
            // the final newline when everything is selected) stays empty, so
            // the file doesn't gain trailing spaces.
            let empty_tail = i > 0 && i == last && line.is_empty();
            if (!markdown && blank) || empty_tail {
                modified.push(line.to_string());
                continue;
            }
            if i == 0 {
                first_added = unit.len() as isize;
            }
            modified.push(format!("{unit}{line}"));
        }
        if let Some(first) = numbering {
            let (delta, next, punct) =
                self.renumber_moved_items(start_line, &mut modified, level, first);
            // The caret only shifts with the number when it sits after it.
            if range.start > start_line + level {
                first_added += delta;
            }
            if let Some(punct) = punct {
                let new_level = level + unit.len();
                let block = start_line..end_line;
                let patches = self.moved_items_patches(block, new_level, punct, next);
                self.stage_tail_patches(patches);
            }
        }
        let replacement = modified.join("\n");
        // Both can be negative: `1000.` indented under a bullet becomes `1.`.
        let added_len = replacement.len() as isize - lines_str.len() as isize;
        // Only a changed number can pull the caret back into the indent.
        let text_start = if list_moved && range.start > start_line + level {
            start_line + level + unit.len()
        } else {
            start_line
        };
        self.edit(start_line..end_line, &replacement);
        let new_start = range
            .start
            .saturating_add_signed(first_added)
            .max(text_start);
        let new_start = floor_boundary(&self.content, new_start);
        if range.is_empty() {
            self.caret.move_to(new_start);
        } else {
            let new_end = floor_boundary(&self.content, range.end.saturating_add_signed(added_len));
            self.caret.range = new_start..new_end.max(new_start);
        }
        self.snap_caret_to_visible_line_end();
        self.refresh_cursor();
    }

    pub fn outdent(&mut self) {
        if self.is_read_only() || self.range_on_picture(&self.selection_range()) {
            return;
        }
        let range = self.selection_range();
        let (start_line, end_line) = self.indent_target_lines(&range);
        let list_width = self.list_outdent_width(start_line);
        let strip_spaces = match list_width {
            Some(width) => width,
            None => match self.indent_style {
                IndentStyle::Tabs => 4,
                IndentStyle::Spaces(n) => n.max(1),
            },
        };
        // A numbered item moved out continues the outer list's numbering.
        let level = self.content[start_line..]
            .bytes()
            .take_while(|b| *b == b' ')
            .count();
        let numbering =
            list_width.map(|width| self.number_at_level(start_line, level.saturating_sub(width)));

        let lines_str = self.content[start_line..end_line].to_string();
        let mut modified = Vec::new();
        let mut first_line_stripped = 0;
        // Indent removed from lines at or before the selection end, so the end
        // shifts only by what was removed in front of it.
        let mut removed_before_end = 0;
        let mut line_start_pos = start_line;
        for (i, line) in lines_str.split('\n').enumerate() {
            let strip = if line.starts_with('\t') {
                1
            } else {
                line.bytes()
                    .take(strip_spaces)
                    .take_while(|b| *b == b' ')
                    .count()
            };
            let stripped = &line[strip..];
            if i == 0 {
                first_line_stripped = strip;
            }
            removed_before_end += strip.min(range.end.saturating_sub(line_start_pos));
            line_start_pos += line.len() + 1;
            modified.push(stripped.to_string());
        }
        if let Some(first) = numbering {
            let (delta, next, punct) =
                self.renumber_moved_items(start_line, &mut modified, level, first);
            if let Some(punct) = punct {
                let new_level = level.saturating_sub(strip_spaces);
                let block = start_line..end_line;
                let patches = self.moved_items_patches(block, new_level, punct, next);
                self.stage_tail_patches(patches);
            }
            // Fold the number's change into the first line's shift, so a
            // caret after the number stays on the same text.
            if range.start > start_line + level {
                first_line_stripped = (first_line_stripped as isize - delta).max(0) as usize;
            }
            if range.end > start_line + level {
                removed_before_end = (removed_before_end as isize - delta).max(0) as usize;
            }
        }
        let replacement = modified.join("\n");
        self.edit(start_line..end_line, &replacement);
        if range.is_empty() {
            let new_cursor = range
                .start
                .saturating_sub(first_line_stripped)
                .max(start_line);
            self.caret.move_to(new_cursor);
        } else {
            let new_start = range
                .start
                .saturating_sub(first_line_stripped)
                .max(start_line);
            let new_end = range.end.saturating_sub(removed_before_end).max(new_start);
            let new_end = floor_boundary(&self.content, new_end).max(new_start);
            self.caret.range = new_start..new_end;
        }
        self.snap_caret_to_visible_line_end();
        self.refresh_cursor();
    }

    pub(super) fn toggle_block_lines(&mut self, target: BlockFormatTarget) {
        let range = self.selection_range();
        let start_line = home_offset(&self.content, range.start);
        let parsed = self.parsed();
        let end_line = line_end(&self.content, range.end);
        let end_line = parsed
            .line_index_at(end_line)
            .and_then(|i| parsed.lines.get(i + 1))
            .filter(|line| matches!(line.kind(), LineKind::SetextUnderline))
            .map_or(end_line, ParsedLine::source_end);
        let lines_owned = self.content[start_line..end_line].to_string();
        let mut split_lines = Vec::new();
        let mut endings = Vec::new();
        let mut line_at = Vec::new();
        let mut local = 0;
        loop {
            let end = line_end(&lines_owned, local);
            let next = end + line_ending_len(&lines_owned, end);
            line_at.push(start_line + local);
            split_lines.push(&lines_owned[local..end]);
            endings.push(&lines_owned[end..next]);
            if end == lines_owned.len() {
                break;
            }
            local = next;
        }

        // Check if all non-empty lines (or the single line) already match `target`.
        // An ordered task is a checklist too: the button is on, and turning it
        // off must keep the ordered marker instead of writing `- [ ] `.
        let is_table_line = |at: usize| -> bool {
            parsed.line_at_offset(at).is_some_and(|l| {
                matches!(
                    l.kind(),
                    LineKind::TableRow { .. } | LineKind::TableDelimiter
                )
            })
        };
        let is_selected_underline = |i: usize| {
            i > 0
                && parsed
                    .line_at_offset(line_at[i])
                    .is_some_and(|line| matches!(line.kind(), LineKind::SetextUnderline))
        };

        let non_table_indices: Vec<usize> = (0..split_lines.len())
            .filter(|&i| !is_table_line(line_at[i]) && !is_selected_underline(i))
            .collect();

        if non_table_indices.is_empty() {
            // All selected lines are table lines: skip so the table never breaks!
            return;
        }

        let all_match = non_table_indices
            .iter()
            .copied()
            .filter(|&idx| !split_lines[idx].trim().is_empty() || non_table_indices.len() == 1)
            .all(|idx| {
                let at = line_at[idx];
                if target == BlockFormatTarget::TaskList {
                    accepted_list_marker_in(&parsed, &self.content, at)
                        .is_some_and(|item| item.task.is_some())
                } else {
                    let (_, existing, _) =
                        parse_line_block_prefix(&parsed, &self.content, at, target);
                    existing == Some(target)
                }
            });

        // Numbers continue the list right above the selection when it is in
        // sequence, and the numbered items after the selection follow on.
        let mut first_number = 1usize;
        let mut list_level = 0usize;
        let mut tail_patches = Vec::new();
        if target == BlockFormatTarget::OrderedList && self.file_type.supports_markdown_features() {
            let first = non_table_indices
                .iter()
                .copied()
                .find(|&i| !split_lines[i].trim().is_empty() || split_lines.len() == 1);
            if let Some(first) = first {
                if all_match {
                    tail_patches = self.left_list_patches(line_at[first], end_line);
                } else {
                    let line = split_lines[first];
                    list_level = line.len() - line.trim_start_matches(' ').len();
                    if let Some(head) = self.head_numbers(line_at[first], list_level, b'.') {
                        first_number = head.last().map_or(1, |m| m.number.saturating_add(1));
                    }
                }
            }
        }

        let mut replacement = String::with_capacity(lines_owned.len());
        let mut ending = "";
        let mut first_delta: isize = 0;
        let mut total_delta: isize = 0;

        // Converted lines count 1, 2, 3 in order; blank and table lines the
        // selection skips do not take a number.
        let mut sequence = 0usize;
        for (idx, line) in split_lines.iter().enumerate() {
            if is_selected_underline(idx) {
                let title_end = line_at[idx] - ending.len();
                let marker_end = line_at[idx] + line.len();
                total_delta -= range.end.min(marker_end).saturating_sub(title_end) as isize;
                ending = endings[idx];
                continue;
            }
            replacement.push_str(ending);
            ending = endings[idx];
            if is_table_line(line_at[idx]) {
                replacement.push_str(line);
                continue;
            }
            if line.trim().is_empty() && split_lines.len() > 1 {
                replacement.push_str(line);
                continue;
            }
            sequence += 1;
            let (indent, _existing, prefix_end) =
                parse_line_block_prefix(&parsed, &self.content, line_at[idx], target);
            let leading_spaces = if matches!(target, BlockFormatTarget::Heading(_)) {
                // A heading keeps at most 3 bytes of indent. `indent` also
                // counts multi-byte whitespace (U+00A0, U+3000), so round
                // down to a character boundary instead of cutting one.
                &line[..floor_boundary(line, indent.min(3))]
            } else {
                &line[..indent]
            };
            let raw_body = &line[prefix_end..];
            let has_hidden_closer = parsed
                .resolve_line_at_offset(line_at[idx], &self.content)
                .is_some_and(|parsed_line| {
                    visible_line_end(&parsed_line, self.view_mode) < parsed_line.source_end()
                });
            let strip_closer = has_hidden_closer
                && (all_match || !matches!(target, BlockFormatTarget::Heading(_)));
            let body = if strip_closer {
                crate::markdown::parser::atx_content_range(line)
                    .map(|content| &line[content])
                    .unwrap_or(raw_body)
            } else {
                raw_body
            };
            let new_line = if let Some(rewritten) =
                ordered_checklist_line(&parsed, &self.content, line_at[idx], target, all_match)
            {
                rewritten
            } else if all_match {
                format!("{}{}", leading_spaces, body)
            } else {
                let new_prefix = match target {
                    BlockFormatTarget::Heading(1) => "# ".to_string(),
                    BlockFormatTarget::Heading(2) => "## ".to_string(),
                    BlockFormatTarget::Heading(3) => "### ".to_string(),
                    BlockFormatTarget::Heading(4) => "#### ".to_string(),
                    BlockFormatTarget::Heading(5) => "##### ".to_string(),
                    BlockFormatTarget::Heading(_) => "###### ".to_string(),
                    BlockFormatTarget::BulletList => "- ".to_string(),
                    BlockFormatTarget::OrderedList => {
                        format!("{}. ", first_number.saturating_add(sequence - 1))
                    }
                    BlockFormatTarget::TaskList => "- [ ] ".to_string(),
                    BlockFormatTarget::Blockquote => "> ".to_string(),
                };
                format!("{}{}{}", leading_spaces, new_prefix, body)
            };
            let delta = new_line.len() as isize - line.len() as isize;
            if idx == 0 {
                first_delta = delta;
            }
            total_delta += delta;
            replacement.push_str(&new_line);
        }

        if target == BlockFormatTarget::OrderedList && !all_match {
            let next = first_number.saturating_add(sequence);
            tail_patches = self.joined_list_patches(end_line, list_level, b'.', next);
        }
        self.stage_tail_patches(tail_patches);
        self.edit(start_line..end_line, &replacement);
        if range.is_empty() {
            let new_cursor = (range.start as isize + first_delta).max(start_line as isize) as usize;
            self.caret
                .move_to(floor_boundary(&self.content, new_cursor));
        } else {
            let new_start = (range.start as isize + first_delta).max(start_line as isize) as usize;
            let new_end = (range.end as isize + total_delta).max(new_start as isize) as usize;
            self.caret.range =
                floor_boundary(&self.content, new_start)..floor_boundary(&self.content, new_end);
            self.caret.reversed = false;
        }
        self.refresh_cursor();
    }

    pub(super) fn toggle_code_block(&mut self) {
        let range = self.selection_range();
        let parsed = self.parsed();

        // Check if selection/cursor is inside a fenced code block
        if let Some((open_r, close_r)) = parsed
            .code_blocks
            .iter()
            .find(|(open_r, close_r)| {
                range.start >= open_r.start as usize && range.end <= close_r.end as usize
            })
            .copied()
        {
            let open_fence = open_r.to_abs(0);
            let close_fence = close_r.to_abs(0);
            let inner_start = open_fence.end.min(close_fence.start);
            let inner_end = close_fence.start;
            let mut inner = self.content[inner_start..inner_end].to_string();
            // Drop the line ending that separated the body from the closer
            // (CR included). An unclosed fence has an empty close range, and
            // the document's own trailing ending is added back below, so the
            // same cut applies.
            let body_ending = line_ending_len_before(&inner, inner.len());
            inner.truncate(inner.len() - body_ending);
            let full_end = close_fence.end;
            let before_end = &self.content[..full_end.min(self.content.len())];
            let trailing_nl = if before_end.ends_with("\r\n") {
                "\r\n"
            } else if before_end.ends_with('\n') {
                "\n"
            } else {
                ""
            };
            let replacement = format!("{}{}", inner, trailing_nl);
            let unwrapped_len = inner.len();
            self.edit(open_fence.start..full_end, &replacement);
            self.caret.range = floor_boundary(&self.content, open_fence.start)
                ..floor_boundary(&self.content, open_fence.start + unwrapped_len);
            self.caret.reversed = false;
            self.refresh_cursor();
            return;
        }

        // Indented code: turn the whole block into a backtick fence and drop
        // the four-column indent that made it code, so it is not kept as
        // text inside the fence.
        if let Some(lines) = indented_code_block_at(&parsed, range.start) {
            let first = lines.first().expect("block has a line");
            let last = lines.last().expect("block has a line");
            let block = first.source_start()..last.source_end();
            let mut body = String::with_capacity(block.len());
            for (index, line) in lines.iter().enumerate() {
                if matches!(line.kind(), LineKind::CodeLine) {
                    body.push_str(&self.content[line.prefix_end()..line.source_end()]);
                }
                if let Some(next) = lines.get(index + 1) {
                    body.push_str(&self.content[line.source_end()..next.source_start()]);
                }
            }
            // A fence longer than any backtick run in the code, so a ```
            // line inside cannot close it early (CommonMark example 123).
            let longest_run = body.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
            let fence = "`".repeat(longest_run.max(2) + 1);
            let nl = self.line_break(block.start);
            let replacement = format!("{fence}{nl}{body}{nl}{fence}");
            self.edit(block.clone(), &replacement);
            let inner = block.start + fence.len() + nl.len();
            self.caret.range = floor_boundary(&self.content, inner)
                ..floor_boundary(&self.content, inner + body.len());
            self.caret.reversed = false;
            self.refresh_cursor();
            return;
        }

        // Also check if `selected` itself starts and ends with ```
        let selected = &self.content[range.clone()];
        let wrapped_inner = ["\r\n", "\n"].iter().find_map(|nl| {
            selected
                .strip_prefix("```")?
                .strip_prefix(nl)?
                .strip_suffix("```")?
                .strip_suffix(nl)
        });
        if let Some(unwrapped) = wrapped_inner.map(str::to_string) {
            let start = range.start;
            let end = start + unwrapped.len();
            self.edit(range, &unwrapped);
            self.caret.range = start..end;
            self.caret.reversed = false;
            self.refresh_cursor();
            return;
        }

        let is_table_line = |at: usize| -> bool {
            parsed.line_at_offset(at).is_some_and(|l| {
                matches!(
                    l.kind(),
                    LineKind::TableRow { .. } | LineKind::TableDelimiter
                )
            })
        };

        // New fences use the line ending already there.
        let nl = self.line_break(range.start);
        let fence_open = 3 + nl.len();
        if selected.is_empty() {
            if is_table_line(range.start) {
                // Inside a table: skip so table never breaks!
                return;
            }
            let line_s = home_offset(&self.content, range.start);
            let line_e = line_end(&self.content, range.start);
            let line_text = self.content[line_s..line_e].to_string();
            if line_text.is_empty() {
                self.edit(range.clone(), &format!("```{nl}code{nl}```"));
                self.caret.range = (range.start + fence_open)..(range.start + fence_open + 4);
                self.caret.reversed = false;
            } else {
                let wrapped = format!("```{nl}{line_text}{nl}```");
                self.edit(line_s..line_e, &wrapped);
                self.caret.range = (line_s + fence_open)..(line_s + fence_open + line_text.len());
                self.caret.reversed = false;
            }
            self.refresh_cursor();
        } else {
            let start_line = home_offset(&self.content, range.start);
            // The selection is end-exclusive. A trailing line break does not
            // select the following line.
            let end_line = if home_offset(&self.content, range.end) == range.end {
                range.end - line_ending_len_before(&self.content, range.end)
            } else {
                line_end(&self.content, range.end)
            };
            let lines = &self.content[start_line..end_line];
            let split_lines: Vec<&str> = lines.split('\n').collect();

            let mut line_at = Vec::with_capacity(split_lines.len());
            let mut abs = start_line;
            for (idx, line) in split_lines.iter().enumerate() {
                line_at.push(abs);
                abs += line.len();
                if idx + 1 < split_lines.len() {
                    abs += 1;
                }
            }

            let non_table_count = (0..split_lines.len())
                .filter(|&i| !is_table_line(line_at[i]))
                .count();
            if non_table_count == 0 {
                // All selected lines are table lines: skip so table never breaks!
                return;
            }

            let has_table_lines = non_table_count < split_lines.len();
            if !has_table_lines {
                let wrapped = format!("```{nl}{lines}{nl}```");
                let inner_start = start_line + fence_open;
                let inner_end = inner_start + lines.len();
                self.edit(start_line..end_line, &wrapped);
                self.caret.range = inner_start..inner_end;
                self.caret.reversed = false;
                self.refresh_cursor();
            } else {
                // Mixed selection: wrap non-table chunks, keep table lines
                // intact. Lines are split on LF, so a CRLF line keeps its CR;
                // it is dropped here and every break is written as `nl`.
                let mut transformed = Vec::new();
                let mut chunk: Vec<&str> = Vec::new();
                for (i, line) in split_lines.iter().enumerate() {
                    let line = line.strip_suffix('\r').unwrap_or(line);
                    if is_table_line(line_at[i]) {
                        if !chunk.is_empty() {
                            transformed.push(format!("```{nl}{}{nl}```", chunk.join(nl)));
                            chunk.clear();
                        }
                        transformed.push(line.to_string());
                    } else {
                        chunk.push(line);
                    }
                }
                if !chunk.is_empty() {
                    transformed.push(format!("```{nl}{}{nl}```", chunk.join(nl)));
                }
                let replacement = transformed.join(nl);
                let new_len = replacement.len();
                self.edit(start_line..end_line, &replacement);
                self.caret.range = start_line..(start_line + new_len);
                self.caret.reversed = false;
                self.refresh_cursor();
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BlockFormatTarget {
    Heading(u8),
    BulletList,
    OrderedList,
    TaskList,
    Blockquote,
}

/// Turning a checklist off on an ordered task keeps `N.` / `N)`.
///
/// A line that is not already a task stays on the shared `- [ ] ` path, so a
/// plain ordered item still converts the same way the kit does. Markers the
/// document does not accept (column 4 or more, or an interrupting empty
/// marker) are not tasks here either.
pub(super) fn ordered_checklist_line(
    parsed: &ParsedDocument,
    content: &str,
    line_start: usize,
    target: BlockFormatTarget,
    turn_off: bool,
) -> Option<String> {
    let line_end_pos = line_end(content, line_start);
    let line = &content[line_start..line_end_pos];
    let item = accepted_list_marker_in(parsed, content, line_start)?;
    // An ordered task shows the checklist button on and the ordered-list
    // button off. The ordered-list click leaves the line unchanged so it
    // matches that off button.
    if target == BlockFormatTarget::OrderedList {
        if item.ordered && item.task.is_some() {
            return Some(line.to_string());
        }
        return None;
    }
    if target != BlockFormatTarget::TaskList {
        return None;
    }
    if !item.ordered || item.task.is_none() {
        return None;
    }
    if !turn_off {
        return Some(line.to_string());
    }
    let indent = &line[..item.indent_bytes];
    let bytes = line.as_bytes();
    let mut digit_end = item.indent_bytes;
    while digit_end < bytes.len() && bytes[digit_end].is_ascii_digit() {
        digit_end += 1;
    }
    let digits = &line[item.indent_bytes..digit_end];
    let punct = item.punct as char;
    let body = &line[item.prefix_end()..];
    Some(format!("{indent}{digits}{punct} {body}"))
}

pub(super) fn parse_line_block_prefix(
    parsed: &ParsedDocument,
    content: &str,
    line_start: usize,
    requested: BlockFormatTarget,
) -> (usize, Option<BlockFormatTarget>, usize) {
    let line_end_pos = line_end(content, line_start);
    let line = &content[line_start..line_end_pos];
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    if let Some(idx) = parsed.line_index_at(line_start) {
        if let LineKind::Heading { level } = parsed.lines[idx].kind() {
            if parsed
                .lines
                .get(idx + 1)
                .is_some_and(|line| matches!(line.kind(), LineKind::SetextUnderline))
            {
                let indent = parsed.lines[idx].prefix_end() - line_start;
                return (indent, Some(BlockFormatTarget::Heading(level)), indent);
            }
        }
    }
    if indent <= 3 {
        for (lvl, pfx) in [
            (6u8, "###### "),
            (5, "##### "),
            (4, "#### "),
            (3, "### "),
            (2, "## "),
            (1, "# "),
        ] {
            if trimmed.starts_with(pfx) {
                return (
                    indent,
                    Some(BlockFormatTarget::Heading(lvl)),
                    indent + pfx.len(),
                );
            }
        }
    }
    if let Some(item) = accepted_list_marker_in(parsed, content, line_start) {
        let target = if item.task.is_some() && !item.ordered {
            BlockFormatTarget::TaskList
        } else if item.ordered {
            BlockFormatTarget::OrderedList
        } else {
            BlockFormatTarget::BulletList
        };
        return (item.indent_bytes, Some(target), item.prefix_end());
    }
    // An empty bullet cannot interrupt a paragraph in CommonMark. The
    // bullet button can still remove the marker it put on that line.
    if requested == BlockFormatTarget::BulletList
        && indent <= 3
        && line[..indent].bytes().all(|byte| byte == b' ')
        && matches!(trimmed.as_bytes(), [b'-' | b'+' | b'*', b' ' | b'\t', ..])
        && trimmed[1..]
            .bytes()
            .all(|byte| matches!(byte, b' ' | b'\t'))
        && parsed
            .line_at_offset(line_start)
            .is_some_and(|line| line.kind() == LineKind::Paragraph && line.quote_depth == 0)
    {
        return (indent, Some(BlockFormatTarget::BulletList), line.len());
    }
    if let Some(prefix_len) = blockquote_prefix_in(parsed, line, line_start) {
        let quote_indent = crate::markdown::parser::split_indent(line).0;
        return (
            quote_indent,
            Some(BlockFormatTarget::Blockquote),
            prefix_len,
        );
    }
    (indent, None, indent)
}

#[cfg(test)]
pub fn block_prefix_len(line: &str) -> usize {
    block_prefix_in(line, 0)
}

/// Prefix length of the line that starts at `line_start` in `content`.
pub fn block_prefix_in(content: &str, line_start: usize) -> usize {
    block_prefix_with(content, line_start, || {
        std::borrow::Cow::Owned(parse_document(content))
    })
}

/// [`block_prefix_in`] against an existing parse of `content`.
pub fn block_prefix_in_parsed(parsed: &ParsedDocument, content: &str, line_start: usize) -> usize {
    block_prefix_with(content, line_start, || std::borrow::Cow::Borrowed(parsed))
}

fn block_prefix_with<'a>(
    _content: &str,
    line_start: usize,
    parsed: impl FnOnce() -> std::borrow::Cow<'a, ParsedDocument>,
) -> usize {
    let parsed = parsed();
    parsed
        .line_at_offset(line_start)
        .filter(|l| {
            l.source_start() == line_start
                && (l.quote_depth > 0
                    || matches!(
                        l.kind(),
                        LineKind::Heading { .. } | LineKind::ListItem { .. } | LineKind::Blockquote
                    ))
        })
        .map_or(0, |l| l.prefix_len as usize)
}

/// Prefix length of the blockquote line starting at `line_start`, as the
/// parser sees it. Only the parser knows whether a `>` sits in a list item,
/// where its indent counts from the item's content column.
fn blockquote_prefix_in(parsed: &ParsedDocument, line: &str, line_start: usize) -> Option<usize> {
    let parsed_line = parsed
        .line_at_offset(line_start)
        .filter(|l| l.quote_depth > 0 && l.source_start() == line_start)?;
    if parsed_line.quote_depth == 1 && parsed_line.kind() == LineKind::Blockquote {
        Some(parsed_line.prefix_len as usize)
    } else {
        crate::markdown::strip_first_blockquote_marker_end(line)
            .or(Some(parsed_line.prefix_len as usize))
    }
}
