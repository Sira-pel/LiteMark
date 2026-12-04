//! Ctrl+Left/Right and Ctrl+Backspace/Delete in the WYSIWYG view work on the
//! text the view shows, not on the Markdown source: inline markers and block
//! prefixes are skipped, and inside a table the word stays in its cell.

use super::*;
use crate::model::text_ops::{word_left, word_right};

struct VisibleChar {
    /// Byte index in [`VisibleRun::text`].
    vis: usize,
    /// Display byte length in [`VisibleRun::text`] (differs from `end - start`
    /// for atomic HTML entity substitutions).
    vis_len: usize,
    /// Source range of the character or substitution.
    start: usize,
    end: usize,
}

/// The visible text of one line, or of one table cell.
struct VisibleRun {
    text: String,
    chars: Vec<VisibleChar>,
}

impl VisibleRun {
    /// Byte index in `text` of the visible text before source offset `at`.
    fn index_of(&self, at: usize) -> usize {
        self.chars
            .iter()
            .take_while(|c| c.start < at)
            .last()
            .map_or(0, |c| c.vis + c.vis_len)
    }

    fn char_at(&self, vis: usize) -> Option<&VisibleChar> {
        self.chars
            .iter()
            .find(|c| c.vis <= vis && vis < c.vis + c.vis_len)
    }

    fn char_ending_at(&self, vis: usize) -> Option<&VisibleChar> {
        self.chars
            .iter()
            .rev()
            .find(|c| c.vis < vis && vis <= c.vis + c.vis_len)
    }
}

/// How a word step ends.
pub(super) enum WordStep {
    /// The source range of the visible text the step covers: moving goes to
    /// its far end, deleting removes it.
    Range(Range<usize>),
    /// No visible text left in this direction on the line or in the cell.
    Edge,
}

impl DocumentTab {
    fn visible_run_at(&mut self, origin: usize) -> Option<VisibleRun> {
        if self.view_mode != ViewMode::Wysiwyg || self.file_type != FileType::Markdown {
            return None;
        }
        if self.picture_block_at(origin).is_some() {
            return None;
        }
        let mode = self.view_mode;
        let parsed = self.parsed();
        let content = &self.content;
        let origin = origin.min(content.len());
        parsed
            .resolve_line_at_offset(origin, content)
            .and_then(|line| {
                let span = match line.kind() {
                    LineKind::TableRow { .. } => {
                        let row = parsed.table_row_ref(&line)?;
                        let i = row
                            .raw_cells()
                            .position(|rc| origin >= rc.start && origin <= rc.end)?;
                        row.cell(i)
                    }
                    LineKind::TableDelimiter
                    | LineKind::SetextUnderline
                    | LineKind::HorizontalRule
                    | LineKind::CodeFence { .. } => line.source_start()..line.source_start(),
                    _ => {
                        let start = line.prefix_end().min(line.source_end());
                        let end = visible_line_end(&line, mode).max(start);
                        start..end
                    }
                };
                let mut text = String::new();
                let mut chars = Vec::new();
                let slice = content.get(span.clone())?;
                let subs = line.substitutions();
                let mut sub_idx = 0usize;
                let mut off = 0usize;
                while off < slice.len() {
                    let start = span.start + off;
                    if line
                        .hidden_ranges_abs()
                        .any(|r| r.start <= start && start < r.end)
                    {
                        let ch = slice[off..].chars().next()?;
                        off += ch.len_utf8();
                        continue;
                    }
                    while subs
                        .get(sub_idx)
                        .is_some_and(|s| line.source_start() + s.range.end as usize <= start)
                    {
                        sub_idx += 1;
                    }
                    if let Some(sub) = subs.get(sub_idx) {
                        let sub_range = sub.range.to_abs(line.source_start());
                        if sub_range.start == start && sub_range.end <= span.end {
                            let repl = sub.replacement.as_ref();
                            chars.push(VisibleChar {
                                vis: text.len(),
                                vis_len: repl.len(),
                                start: sub_range.start,
                                end: sub_range.end,
                            });
                            text.push_str(repl);
                            off = sub_range.end - span.start;
                            sub_idx += 1;
                            continue;
                        }
                    }
                    let ch = slice[off..].chars().next()?;
                    let char_len = ch.len_utf8();
                    chars.push(VisibleChar {
                        vis: text.len(),
                        vis_len: char_len,
                        start,
                        end: start + char_len,
                    });
                    text.push(ch);
                    off += char_len;
                }
                Some(VisibleRun { text, chars })
            })
    }

    /// Source range of the visible word (or punctuation/whitespace run) at `origin`,
    /// keeping atomic display substitutions intact. Returns `None` outside WYSIWYG
    /// or when the visible run is empty.
    pub(super) fn visible_word_extent(&mut self, origin: usize) -> Option<Range<usize>> {
        let run = self.visible_run_at(origin)?;
        if run.text.is_empty() {
            return None;
        }
        let idx = run.index_of(origin);
        let extent = crate::model::text_ops::word_extent(&run.text, idx);
        if extent.is_empty() {
            return None;
        }
        let first = run.char_at(extent.start)?;
        let last = run.char_ending_at(extent.end)?;
        Some(first.start..last.end)
    }

    /// The visible word left or right of `origin`, as a source range.
    /// `None` when the WYSIWYG logic does not apply (raw view, other files,
    /// a picture line); the caller then uses the source-text word steps.
    pub(super) fn visible_word_step(&mut self, origin: usize, forward: bool) -> Option<WordStep> {
        let run = self.visible_run_at(origin)?;
        let idx = run.index_of(origin);
        if forward {
            let target = word_right(&run.text, idx);
            if target <= idx || target > run.text.len() {
                return Some(WordStep::Edge);
            }
            let first = run.char_at(idx)?;
            let last = run.char_ending_at(target)?;
            Some(WordStep::Range(first.start..last.end))
        } else {
            let target = word_left(&run.text, idx);
            if target >= idx {
                return Some(WordStep::Edge);
            }
            let first = run.char_at(target)?;
            let last = run.char_ending_at(idx)?;
            Some(WordStep::Range(first.start..last.end))
        }
    }

    /// Delete visible text through the WYSIWYG replace path, so a span that
    /// loses text keeps valid markers.
    pub(super) fn delete_visible_range(&mut self, range: Range<usize>) {
        // Taking the last word of a span would leave a space before its
        // closing marker (or after its opening one), which ends the span, so
        // that space goes with the word.
        let (mut start, mut end) = (range.start, range.end);
        {
            let parsed = self.parsed();
            if let Some(line) = parsed.resolve_line_at_offset(start, &self.content) {
                if line.hidden_ranges_abs().any(|r| r.start == end) {
                    while self.content[..start].ends_with([' ', '\t']) {
                        start -= 1;
                    }
                }
                if line.hidden_ranges_abs().any(|r| r.end == range.start) {
                    while self.content[end..].starts_with([' ', '\t']) {
                        end += 1;
                    }
                }
            }
        }
        let range = start..end;
        if !self.replace_wysiwyg_selection(range.clone(), "") {
            self.edit(range, "");
        }
    }
}
