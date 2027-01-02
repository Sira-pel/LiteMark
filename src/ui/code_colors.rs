//! Colours for fenced code blocks in the editor.
//!
//! Only the lines being drawn are lexed. A line's lexer needs the state left
//! by the lines above it in its block (an open block comment or multi-line
//! string), so [`CodeColorCache`] keeps that state at every
//! [`CHECKPOINT_EVERY`]-th code line, and after every long line. Drawing a
//! line deep in a big block then costs the walk from the nearest checkpoint,
//! not from the fence. A plain block (no fence language, or one without a
//! lexer) keeps checkpoints too, so finding out that a line stays plain
//! doesn't walk to the fence either. Checkpoints above an edit stay valid;
//! the editor drops the rest.
//!
//! Only the first [`LINE_COLOR_MAX`] bytes of a line are lexed, and the
//! spans of a long line are kept across frames, so a huge line (minified
//! JSON) is lexed once, not every frame.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use gpui::{Hsla, TextRun};

use crate::markdown::highlight::{
    colored_part, highlight_line, line_end_state, Lang, LineState, Span, LINE_COLOR_MAX,
};
use crate::markdown::{LineKind, ParsedDocument, ParsedLine};
use crate::model::outline::RawFence;

/// Every how many code lines a lexer state is kept.
const CHECKPOINT_EVERY: usize = 64;
/// Most code lines lexed per frame to catch up from a far checkpoint. A
/// line in a block that needs more is drawn plain this frame and coloured
/// on a later one, so one huge block never stalls a frame.
const CATCH_UP_PER_FRAME: usize = 20_000;
/// Most bytes lexed per frame to catch up, as well: lines can be up to
/// [`LINE_COLOR_MAX`] long, so the line count alone could let one frame
/// lex hundreds of megabytes. About as much as 20,000 typical lines: a
/// few milliseconds for the slowest lexer in a release build.
const CATCH_UP_BYTES_PER_FRAME: usize = 1024 * 1024;
/// Most checkpoints kept in one cache; the farthest from the current line
/// are dropped to stay within this limit. 4,096 checkpoints cover >260k code
/// lines simultaneously at `CHECKPOINT_EVERY = 64`.
const CHECKPOINTS_MAX: usize = 4096;
/// A line longer than this gets a checkpoint after it and keeps its spans
/// across frames, so it is lexed once until an edit at or above it.
const LONG_LINE: usize = 1024;
/// Most long lines whose spans are kept, and most spans kept in all (~1.5 MiB
/// max). The line count stays above what one screen can show: with fewer kept
/// lines than visible ones, every frame lexes all of them again.
const LONG_LINES_MAX: usize = 128;
const LONG_SPANS_MAX: usize = 128 * 1024;

/// The part of a line that is lexed (see [`colored_part`]).
fn lexed(text: &str) -> &str {
    colored_part(text)
}

/// The spans of a long line, kept across frames.
#[derive(Clone)]
struct LongLine {
    /// WYSIWYG: the line's length, a cheap check that it is the same line.
    /// Raw: the line's end, for dropping it on an edit.
    end: usize,
    /// Raw: the start of the next line.
    next: usize,
    lang: Lang,
    /// The lexer state after the line.
    state: LineState,
    spans: Arc<[Span]>,
}

/// Long lines' spans by line (index or start byte), bounded in count and
/// spans.
#[derive(Clone, Default)]
struct LongLines {
    lines: BTreeMap<usize, LongLine>,
    spans: usize,
}

impl LongLines {
    fn get(&self, key: usize) -> Option<&LongLine> {
        self.lines.get(&key)
    }

    /// Keep `spans` for line `key`, dropping the lines farthest from it to
    /// make room.
    fn insert(&mut self, key: usize, line: LongLine) {
        if line.spans.len() > LONG_SPANS_MAX {
            return;
        }
        while self.lines.len() >= LONG_LINES_MAX || self.spans + line.spans.len() > LONG_SPANS_MAX {
            let (Some((&first, _)), Some((&last, _))) =
                (self.lines.first_key_value(), self.lines.last_key_value())
            else {
                break;
            };
            let dropped = if key.abs_diff(first) > key.abs_diff(last) {
                self.lines.pop_first()
            } else {
                self.lines.pop_last()
            };
            if let Some((_, old)) = dropped {
                self.spans -= old.spans.len();
            }
        }
        self.spans += line.spans.len();
        if let Some(old) = self.lines.insert(key, line) {
            self.spans -= old.spans.len();
        }
    }

    fn retain(&mut self, keep: impl FnMut(&usize, &mut LongLine) -> bool) {
        self.lines.retain(keep);
        self.spans = self.lines.values().map(|l| l.spans.len()).sum();
    }

    fn clear(&mut self) {
        self.lines.clear();
        self.spans = 0;
    }
}

#[derive(Clone, Default)]
pub(crate) struct CodeColorCache {
    /// Lexer state at the start of code line `idx`, with its block's
    /// language (`None`: the block stays plain).
    checkpoints: BTreeMap<usize, (Option<Lang>, LineState)>,
    /// This frame: the state at the start of the line after the last one
    /// looked at, so consecutive lines don't search again.
    next: Option<(usize, Option<Lang>, LineState)>,
    /// Spans of long code lines, by line index.
    long_lines: LongLines,
    /// This frame: lines still allowed for catching up.
    budget: usize,
    /// This frame: bytes still allowed for catching up.
    bytes_left: usize,
    /// This frame: some line was drawn plain because the budget ran out.
    pub(crate) behind: bool,
    /// Lines stepped over looking up for a checkpoint or a fence.
    #[cfg(test)]
    walked_up: usize,
}

impl CodeColorCache {
    pub(crate) fn begin_frame(&mut self) {
        self.next = None;
        self.budget = CATCH_UP_PER_FRAME;
        self.bytes_left = CATCH_UP_BYTES_PER_FRAME;
        self.behind = false;
    }

    /// Keep only what lies before line `first_changed` (an edit's first line).
    #[cfg(test)]
    pub(crate) fn keep_before(&mut self, first_changed: usize) {
        self.checkpoints.split_off(&first_changed);
        self.long_lines.retain(|&idx, _| idx < first_changed);
        self.next = None;
    }

    /// Update checkpoints and cached long lines across an incremental
    /// document splice (`start..start + removed` replaced by `inserted` lines).
    /// Only the spliced range and the remainder of any code block it ended in
    /// are invalidated; later code blocks survive and shift by `inserted - removed`.
    pub(crate) fn splice_for_edit(
        &mut self,
        doc: &ParsedDocument,
        start: usize,
        removed: usize,
        inserted: usize,
    ) {
        self.next = None;
        if self.checkpoints.is_empty() && self.long_lines.lines.is_empty() {
            return;
        }
        let mut new_end = start + inserted;
        if let Some(first_after) = doc.lines.get(new_end) {
            if first_after.kind() == LineKind::CodeLine {
                let depth = first_after.quote_depth;
                while doc
                    .lines
                    .get(new_end)
                    .is_some_and(|l| l.kind() == LineKind::CodeLine && l.quote_depth == depth)
                {
                    new_end += 1;
                }
            }
        }
        let delta = inserted as isize - removed as isize;
        let old_end = (new_end as isize - delta) as usize;
        if removed == inserted {
            if old_end.saturating_sub(start) <= 8 {
                for idx in start..old_end {
                    self.checkpoints.remove(&idx);
                }
            } else {
                self.checkpoints
                    .retain(|&idx, _| idx < start || idx >= old_end);
            }
            if !self.long_lines.lines.is_empty() {
                self.long_lines
                    .retain(|&idx, _| idx < start || idx >= old_end);
            }
        } else {
            let mut next_cp = BTreeMap::new();
            for (idx, val) in std::mem::take(&mut self.checkpoints) {
                if idx < start {
                    next_cp.insert(idx, val);
                } else if idx >= old_end {
                    next_cp.insert((idx as isize + delta) as usize, val);
                }
            }
            self.checkpoints = next_cp;
            if !self.long_lines.lines.is_empty() {
                let mut next_ll = BTreeMap::new();
                let mut spans = 0usize;
                for (idx, mut val) in std::mem::take(&mut self.long_lines.lines) {
                    if idx < start {
                        spans += val.spans.len();
                        next_ll.insert(idx, val);
                    } else if idx >= old_end {
                        let shifted = (idx as isize + delta) as usize;
                        val.next = shifted + 1;
                        spans += val.spans.len();
                        next_ll.insert(shifted, val);
                    }
                }
                self.long_lines.lines = next_ll;
                self.long_lines.spans = spans;
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.checkpoints.clear();
        self.long_lines.clear();
        self.next = None;
        self.behind = false;
    }

    /// Colour code line `idx` of `doc`. For cached long lines returns
    /// `Some(shared)` without copying into `scratch`; otherwise writes any
    /// spans into `scratch` (cleared first) and returns `None`.
    pub(crate) fn load_line_spans(
        &mut self,
        doc: &ParsedDocument,
        content: &str,
        idx: usize,
        scratch: &mut Vec<Span>,
    ) -> Option<Arc<[Span]>> {
        scratch.clear();
        let line = doc.lines.get(idx)?;
        if line.kind() != LineKind::CodeLine {
            return None;
        }
        let text = code_text(line, content);
        let long = text.len() > LONG_LINE;
        if long {
            if let Some(kept) = self.long_lines.get(idx).filter(|l| l.end == text.len()) {
                let spans = Arc::clone(&kept.spans);
                self.next = Some((idx + 1, Some(kept.lang), kept.state));
                return Some(spans);
            }
        }
        let (lang, state) = self.state_at(doc, content, idx)?;
        let Some(lang) = lang else {
            self.next = Some((idx + 1, None, LineState::START));
            return None;
        };
        let end = highlight_line(lang, state, lexed(text), scratch);
        self.next = Some((idx + 1, Some(lang), end));
        if long {
            if doc.lines.get(idx + 1).is_some_and(|l| {
                l.kind() == LineKind::CodeLine && l.quote_depth == line.quote_depth
            }) {
                self.checkpoints.insert(idx + 1, (Some(lang), end));
                self.trim(idx + 1);
            }
            let shared: Arc<[Span]> = Arc::from(scratch.as_slice());
            self.long_lines.insert(
                idx,
                LongLine {
                    end: text.len(),
                    next: idx + 1,
                    lang,
                    state: end,
                    spans: Arc::clone(&shared),
                },
            );
            return Some(shared);
        }
        None
    }

    /// Colour code line `idx` of `doc` into `out` (cleared first). Returns
    /// `false`, with `out` empty, for a line that stays plain: not a fenced
    /// code line, no known language, or not reached yet this frame.
    #[cfg(test)]
    pub(crate) fn line_spans(
        &mut self,
        doc: &ParsedDocument,
        content: &str,
        idx: usize,
        out: &mut Vec<Span>,
    ) -> bool {
        out.clear();
        let Some(line) = doc.lines.get(idx) else {
            return false;
        };
        if line.kind() != LineKind::CodeLine {
            return false;
        }
        let text = code_text(line, content);
        let long = text.len() > LONG_LINE;
        if long {
            if let Some(kept) = self.long_lines.get(idx).filter(|l| l.end == text.len()) {
                out.extend_from_slice(&kept.spans);
                self.next = Some((idx + 1, Some(kept.lang), kept.state));
                return true;
            }
        }
        let Some((lang, state)) = self.state_at(doc, content, idx) else {
            return false;
        };
        let Some(lang) = lang else {
            self.next = Some((idx + 1, None, LineState::START));
            return false;
        };
        let end = highlight_line(lang, state, lexed(text), out);
        self.next = Some((idx + 1, Some(lang), end));
        if long {
            if doc.lines.get(idx + 1).is_some_and(|l| {
                l.kind() == LineKind::CodeLine && l.quote_depth == line.quote_depth
            }) {
                self.checkpoints.insert(idx + 1, (Some(lang), end));
                self.trim(idx + 1);
            }
            self.long_lines.insert(
                idx,
                LongLine {
                    end: text.len(),
                    next: idx + 1,
                    lang,
                    state: end,
                    spans: Arc::from(out.as_slice()),
                },
            );
        }
        true
    }

    /// The language (`None`: plain) and lexer state at the start of code
    /// line `idx`; `None` if not reached this frame.
    fn state_at(
        &mut self,
        doc: &ParsedDocument,
        content: &str,
        idx: usize,
    ) -> Option<(Option<Lang>, LineState)> {
        // Code lines next to each other share a block only at one quote
        // depth: an unclosed `> ```rust` fence can sit right above an
        // indented block outside the quote.
        let depth = doc.lines[idx].quote_depth;
        let same_block = |i: usize| doc.lines.get(i).is_some_and(|l| l.quote_depth == depth);
        if let Some((at, lang, state)) = self.next {
            // The line above was looked at and both are code lines, so they
            // share a block.
            if at == idx && idx > 0 && same_block(idx - 1) {
                return Some((lang, state));
            }
        }
        // Walk up to the nearest checkpoint in this block, or its first line.
        let nearest = self
            .checkpoints
            .range(..=idx)
            .next_back()
            .map(|(&k, &v)| (k, v));
        let mut j = idx;
        let (mut at, lang, mut state) = loop {
            if let Some((k, (lang, state))) = nearest.filter(|&(k, _)| k == j) {
                break (k, lang, state);
            }
            let above = j
                .checked_sub(1)
                .filter(|&a| same_block(a))
                .map(|a| &doc.lines[a]);
            let lang = match above.map(ParsedLine::kind) {
                Some(LineKind::CodeLine) => {
                    j -= 1;
                    #[cfg(test)]
                    {
                        self.walked_up += 1;
                    }
                    continue;
                }
                Some(LineKind::CodeFence { opening: true, .. }) => above
                    .and_then(|l| l.fence_language(content))
                    .and_then(Lang::from_fence_info),
                // Indented code, or a block at the top: plain.
                _ => None,
            };
            self.checkpoints.insert(j, (lang, LineState::START));
            break (j, lang, LineState::START);
        };
        let Some(lang) = lang else {
            // Nothing to lex; keep checkpoints down to `idx` so the next
            // look from around here stops close by.
            let mut k = (at / CHECKPOINT_EVERY + 1) * CHECKPOINT_EVERY;
            while k <= idx {
                self.checkpoints.insert(k, (None, LineState::START));
                k += CHECKPOINT_EVERY;
            }
            self.trim(idx);
            return Some((None, LineState::START));
        };
        // Then down to `idx`, keeping a checkpoint now and then, within this
        // frame's lines and bytes.
        while at < idx && self.budget > 0 && self.bytes_left > 0 {
            let text = code_text(&doc.lines[at], content);
            let lexed = lexed(text);
            self.budget -= 1;
            self.bytes_left = self.bytes_left.saturating_sub(lexed.len() + 1);
            state = line_end_state(lang, state, lexed);
            at += 1;
            if at.is_multiple_of(CHECKPOINT_EVERY) || text.len() > LONG_LINE {
                self.checkpoints.insert(at, (Some(lang), state));
            }
        }
        if at < idx {
            self.checkpoints.insert(at, (Some(lang), state));
            self.behind = true;
            self.trim(at);
            return None;
        }
        self.trim(idx);
        Some((Some(lang), state))
    }

    fn trim(&mut self, keep_near: usize) {
        trim_checkpoints(&mut self.checkpoints, keep_near, CHECKPOINTS_MAX);
    }
}

/// Keep at most `max` checkpoints, dropping those farthest from `keep_near`.
fn trim_checkpoints<T>(checkpoints: &mut BTreeMap<usize, T>, keep_near: usize, max: usize) {
    while checkpoints.len() > max {
        let (Some((&first, _)), Some((&last, _))) =
            (checkpoints.first_key_value(), checkpoints.last_key_value())
        else {
            break;
        };
        if keep_near.abs_diff(first) > keep_near.abs_diff(last) {
            checkpoints.pop_first();
        } else {
            checkpoints.pop_last();
        }
    }
}

/// Raw view: the same colours, for code between the fences found by the raw
/// outline scan. Lines are found by byte offset; lexer states are kept at
/// line starts, every [`CHECKPOINT_EVERY`]-th line and after long lines.
#[derive(Clone, Default)]
pub(crate) struct RawCodeColors {
    checkpoints: BTreeMap<usize, (Lang, LineState)>,
    /// This frame: the state at the start of the line after the last one
    /// coloured.
    next: Option<(usize, Lang, LineState)>,
    /// This frame: cached language for the most recently queried fence.
    last_fence: Option<(u32, Option<Lang>)>,
    /// This frame: the last line coloured, by its start, with its spans
    /// (relative to the line start), for that line's other rows.
    line: Option<usize>,
    spans: Vec<Span>,
    /// Spans of long lines, by line start.
    long_lines: LongLines,
    budget: usize,
    bytes_left: usize,
    pub(crate) behind: bool,
}

impl RawCodeColors {
    pub(crate) fn begin_frame(&mut self) {
        self.next = None;
        self.last_fence = None;
        self.line = None;
        self.budget = CATCH_UP_PER_FRAME;
        self.bytes_left = CATCH_UP_BYTES_PER_FRAME;
        self.behind = false;
    }

    /// Keep only the states of lines that start before byte `first_changed`,
    /// and the spans of lines that end before it.
    pub(crate) fn keep_before(&mut self, first_changed: usize) {
        self.checkpoints.split_off(&first_changed);
        self.long_lines.retain(|_, l| l.end < first_changed);
        self.next = None;
        self.last_fence = None;
        self.line = None;
    }

    pub(crate) fn clear(&mut self) {
        self.checkpoints.clear();
        self.long_lines.clear();
        self.next = None;
        self.last_fence = None;
        self.line = None;
        self.behind = false;
    }

    /// Spans of the code line holding the raw row that starts at byte
    /// `row_start`, relative to the line's start, with that start; `None`
    /// for a row outside fenced code of a known language, past the coloured
    /// start of a long line, or not reached yet this frame.
    pub(crate) fn row_spans(
        &mut self,
        fences: &[RawFence],
        content: &str,
        row_start: usize,
        at_line_start: bool,
    ) -> Option<(usize, &[Span])> {
        let after = fences.partition_point(|f| f.open_end as usize <= row_start);
        let fence = fences.get(after.checked_sub(1)?)?;
        let (body_start, body_end) = (fence.open_end as usize, fence.close_start as usize);
        if row_start >= body_end || body_end > content.len() {
            return None;
        }
        let bytes = content.as_bytes();
        let line_start = if at_line_start {
            row_start
        } else {
            // A row more than the colour cap into its line stays plain.
            let from = body_start.max(row_start.saturating_sub(LINE_COLOR_MAX));
            match memchr::memrchr2(b'\n', b'\r', &bytes[from..row_start]) {
                Some(i) => from + i + 1,
                None if from == body_start => body_start,
                None => return None,
            }
        };
        if self.line == Some(line_start) {
            return Some((line_start, &self.spans));
        }
        let lang = match self.last_fence {
            Some((open, cached)) if open == fence.open_start => cached?,
            _ => {
                let parsed = raw_fence_lang(content, fence);
                self.last_fence = Some((fence.open_start, parsed));
                parsed?
            }
        };
        if let Some((next, state)) = self
            .long_lines
            .get(line_start)
            .filter(|l| l.lang == lang && l.end <= body_end)
            .map(|l| (l.next, l.state))
        {
            self.next = Some((next, lang, state));
            self.line = None;
            let spans = &self.long_lines.get(line_start)?.spans;
            return Some((line_start, spans));
        }
        let mut state = self.state_at(lang, content, body_start, line_start)?;
        let line_end = raw_line_end(bytes, line_start, body_end);
        let text = content.get(line_start..line_end)?;
        // The lexer appends. Only wrapped rows of the same line reuse its spans.
        self.spans.clear();
        state = highlight_line(lang, state, lexed(text), &mut self.spans);
        let next = next_line(bytes, line_end, body_end);
        if text.len() > LONG_LINE {
            self.checkpoints.insert(next, (lang, state));
            self.trim(next);
            self.long_lines.insert(
                line_start,
                LongLine {
                    end: line_end,
                    next,
                    lang,
                    state,
                    spans: Arc::from(self.spans.as_slice()),
                },
            );
        }
        self.next = Some((next, lang, state));
        self.line = Some(line_start);
        Some((line_start, &self.spans))
    }

    fn state_at(
        &mut self,
        lang: Lang,
        content: &str,
        body_start: usize,
        line_start: usize,
    ) -> Option<LineState> {
        if let Some((at, l, state)) = self.next {
            if at == line_start && l == lang {
                return Some(state);
            }
        }
        let (mut at, mut state) = self
            .checkpoints
            .range(body_start..=line_start)
            .next_back()
            .filter(|(_, &(l, _))| l == lang)
            .map_or((body_start, LineState::START), |(&k, &(_, st))| (k, st));
        let bytes = content.as_bytes();
        let mut walked = 0usize;
        while at < line_start {
            if walked == self.budget || self.bytes_left == 0 {
                if walked > 0 {
                    self.checkpoints.insert(at, (lang, state));
                    self.trim(at);
                }
                self.budget = 0;
                self.behind = true;
                return None;
            }
            let end = raw_line_end(bytes, at, line_start);
            let text = content.get(at..end).unwrap_or("");
            let lexed = lexed(text);
            self.bytes_left = self.bytes_left.saturating_sub(lexed.len() + 1);
            state = line_end_state(lang, state, lexed);
            at = next_line(bytes, end, line_start);
            walked += 1;
            if walked.is_multiple_of(CHECKPOINT_EVERY) || text.len() > LONG_LINE {
                self.checkpoints.insert(at, (lang, state));
            }
        }
        self.budget -= walked;
        self.trim(at);
        Some(state)
    }

    fn trim(&mut self, keep_near: usize) {
        trim_checkpoints(&mut self.checkpoints, keep_near, CHECKPOINTS_MAX);
    }
}

/// End of the line starting at `start` (before `\r\n`, `\n` or a bare `\r`), at most `limit`.
fn raw_line_end(bytes: &[u8], start: usize, limit: usize) -> usize {
    // A bare `\r` ends a line too, as in `RawRowIndex`; for `\r\n` this
    // stops on the `\r`.
    memchr::memchr2(b'\n', b'\r', &bytes[start..limit]).map_or(limit, |i| start + i)
}

/// Start of the line after the one ending at `end`, at most `limit`.
fn next_line(bytes: &[u8], end: usize, limit: usize) -> usize {
    let mut at = end;
    if bytes.get(at) == Some(&b'\r') {
        at += 1;
    }
    if bytes.get(at) == Some(&b'\n') {
        at += 1;
    }
    at.min(limit)
}

/// The language named on a raw fence's opening line.
fn raw_fence_lang(content: &str, fence: &RawFence) -> Option<Lang> {
    let line = content.get(fence.open_start as usize..fence.open_end as usize)?;
    let info = line
        .trim_start_matches([' ', '\t'])
        .trim_start_matches(['`', '~'])
        .trim();
    Lang::from_fence_info(info)
}

/// `spans` of a line starting at byte `line_start`, laid over a raw row's
/// display text through its offset map (tabs shown as spaces), into `out`.
pub(crate) fn raw_row_spans(
    spans: &[Span],
    line_start: usize,
    map: &crate::markdown::parser::RowOffsetMap,
    out: &mut Vec<Span>,
) {
    out.clear();
    for (display, source, atomic) in map.segments() {
        let s0 = source.start.saturating_sub(line_start);
        let s1 = source.end.saturating_sub(line_start);
        // Only the spans that reach this segment.
        let first = spans.partition_point(|s| (s.end as usize) <= s0);
        for span in &spans[first..] {
            let (a, b) = (span.start as usize, span.end as usize);
            let piece = if *atomic {
                // A tab shown as spaces takes the colour of its span.
                if a > s0 {
                    break;
                }
                display.clone()
            } else {
                if a >= s1 {
                    break;
                }
                display.start + a.max(s0) - s0..display.start + b.min(s1) - s0
            };
            out.push(Span {
                start: piece.start as u32,
                end: piece.end as u32,
                kind: span.kind,
            });
            if *atomic {
                break;
            }
        }
    }
}

/// The text of a code line as drawn (after any blockquote or list prefix).
fn code_text<'a>(line: &ParsedLine, content: &'a str) -> &'a str {
    let start = line.prefix_end().min(line.source_end());
    content.get(start..line.source_end()).unwrap_or("")
}

/// Split `runs` (laid over display bytes `range` of a line) at the edges of
/// `spans` (over the whole line) and give each coloured piece its colour.
pub(crate) fn color_runs(
    runs: Vec<TextRun>,
    spans: &[Span],
    range: Range<usize>,
    palette: &[Hsla; 9],
) -> Vec<TextRun> {
    let first = spans.partition_point(|s| (s.end as usize) <= range.start);
    let spans = &spans[first..];
    let end = spans.partition_point(|s| (s.start as usize) < range.end);
    let spans = &spans[..end];
    if spans.is_empty() {
        return runs;
    }
    let mut out = Vec::with_capacity(runs.len() + spans.len() * 2);
    let mut si = 0;
    let mut pos = range.start;
    for run in runs {
        let run_end = pos + run.len;
        let mut at = pos;
        while at < run_end {
            while si < spans.len() && (spans[si].end as usize) <= at {
                si += 1;
            }
            let (end, color) = match spans.get(si) {
                Some(s) if (s.start as usize) <= at => {
                    ((s.end as usize).min(run_end), palette[s.kind.index()])
                }
                Some(s) => ((s.start as usize).min(run_end), run.color),
                None => (run_end, run.color),
            };
            out.push(TextRun {
                len: end - at,
                color,
                ..run.clone()
            });
            at = end;
        }
        pos = run_end;
    }
    out
}

/// Mix the spans that fall in `range` into a shaped-line cache key. Only
/// the spans overlapping `range` are looked at, so a row of a line with
/// many spans costs its own spans, not the line's.
pub(crate) fn spans_key(key: u64, spans: &[Span], range: Range<usize>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = crate::fxhash::FxHasher::seeded();
    key.hash(&mut h);
    // Spans are in order: start at the first that reaches `range`.
    let first = spans.partition_point(|s| (s.end as usize) <= range.start);
    for s in &spans[first..] {
        let (start, end) = (s.start as usize, s.end as usize);
        if start >= range.end {
            break;
        }
        (
            start.max(range.start) - range.start,
            end.min(range.end) - range.start,
            s.kind,
        )
            .hash(&mut h);
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::highlight::TokenKind;
    use crate::markdown::parse_document;
    use gpui::{font, hsla};

    fn spans_of(text: &str) -> Vec<(usize, Vec<String>)> {
        let doc = parse_document(text);
        let mut cache = CodeColorCache::default();
        cache.begin_frame();
        let mut out = Vec::new();
        let mut rows = Vec::new();
        for idx in 0..doc.lines.len() {
            if cache.line_spans(&doc, text, idx, &mut out) {
                let line = &doc.lines[idx];
                let t = code_text(line, text);
                rows.push((
                    idx,
                    out.iter()
                        .map(|s| t[s.start as usize..s.end as usize].to_string())
                        .collect(),
                ));
            }
        }
        rows
    }

    fn last_code_line(doc: &ParsedDocument) -> usize {
        (0..doc.lines.len())
            .rev()
            .find(|&i| doc.lines[i].kind() == LineKind::CodeLine)
            .unwrap()
    }

    #[test]
    fn a_quoted_fence_does_not_colour_indented_code_below_it() {
        let rows = spans_of("> ```rust\n> /* open\n    let plain\n");
        assert_eq!(rows, [(1, vec!["/* open".to_string()])]);
    }

    #[test]
    fn colours_only_known_fences() {
        let text = "x\n```rust\nlet a = 1;\n```\n```\nlet b = 2;\n```\n```nope\nlet c;\n```\n";
        let rows = spans_of(text);
        assert_eq!(rows, [(2, vec!["let".to_string(), "1".to_string()])]);
    }

    #[test]
    fn state_carries_across_lines_and_from_checkpoints() {
        let mut text = String::from("```rust\n/* open\n");
        for _ in 0..200 {
            text.push_str("still comment\n");
        }
        text.push_str("*/ fn x() {}\n```\n");
        let doc = parse_document(&text);
        let last = last_code_line(&doc);
        // Jump straight to the last line: it must know the comment is open.
        let mut cache = CodeColorCache::default();
        cache.begin_frame();
        let mut out = Vec::new();
        assert!(cache.line_spans(&doc, &text, last, &mut out));
        assert_eq!(out[0].kind, TokenKind::Comment);
        assert_eq!(out[1].kind, TokenKind::Keyword);
        // A second frame starts from a checkpoint and agrees.
        cache.begin_frame();
        cache.next = None;
        assert!(cache.checkpoints.len() > 1);
        let mut again = Vec::new();
        assert!(cache.line_spans(&doc, &text, last, &mut again));
        assert_eq!(out, again);
    }

    #[test]
    fn huge_block_catches_up_over_frames() {
        let mut text = String::from("```python\n\"\"\"\n");
        for _ in 0..(CATCH_UP_PER_FRAME + 100) {
            text.push_str("x\n");
        }
        text.push_str("\"\"\" + 1\n```\n");
        let doc = parse_document(&text);
        let last = last_code_line(&doc);
        let mut cache = CodeColorCache::default();
        let mut out = Vec::new();
        cache.begin_frame();
        assert!(!cache.line_spans(&doc, &text, last, &mut out));
        assert!(cache.behind);
        cache.begin_frame();
        assert!(cache.line_spans(&doc, &text, last, &mut out));
        assert_eq!(out[0].kind, TokenKind::String);
    }

    /// Typing in a 2,000-line code block: each keystroke drops the
    /// checkpoints below the edit and colours a screenful again. Worst case,
    /// the edit is at the block's top and the screen at its bottom.
    #[test]
    // Wall-clock limit: flaky on slow CI runners. CI runs it on its own (allowed to fail).
    #[ignore = "timing"]
    fn typing_in_a_2000_line_block_stays_within_budget() {
        let mut text = String::from("```rust\n");
        for i in 0..2000 {
            text.push_str(&format!(
                "    let value_{i} = compute(\"text\", {i}) /* note */ + other; // tail\n"
            ));
        }
        text.push_str("```\n");
        let doc = parse_document(&text);
        let last = last_code_line(&doc);
        let mut cache = CodeColorCache::default();
        let mut out = Vec::new();
        cache.begin_frame();
        for idx in last - 60..=last {
            assert!(cache.line_spans(&doc, &text, idx, &mut out));
        }
        let keystrokes = 50;
        let started = std::time::Instant::now();
        for _ in 0..keystrokes {
            cache.keep_before(1);
            cache.begin_frame();
            for idx in last - 60..=last {
                assert!(cache.line_spans(&doc, &text, idx, &mut out));
            }
        }
        let per_key = started.elapsed() / keystrokes;
        eprintln!("colouring after a keystroke: {per_key:?}");
        // A 60 Hz frame is 16 ms. Optimised, colouring may use at most 2 ms
        // of it; an unoptimised test build runs about ten times slower.
        let limit_ms = if cfg!(debug_assertions) { 25 } else { 2 };
        assert!(
            per_key < std::time::Duration::from_millis(limit_ms),
            "colouring took {per_key:?} per keystroke"
        );
    }

    fn raw_kinds(text: &str, line: &str) -> Option<Vec<TokenKind>> {
        let (_, fences) = crate::model::outline::outline_entries_and_fences_raw(text);
        let start = text.find(line).unwrap();
        let mut cache = RawCodeColors::default();
        cache.begin_frame();
        cache
            .row_spans(&fences, text, start, true)
            .map(|(_, spans)| spans.iter().map(|s| s.kind).collect())
    }

    use crate::model::outline::outline_entries_and_fences_raw;

    #[test]
    fn raw_colors_do_not_leak_to_next_line() {
        let text = "```rust\n// comment\nabc\n```\n";
        let (_, fences) = outline_entries_and_fences_raw(text);
        let mut cache = RawCodeColors::default();
        cache.begin_frame();
        cache
            .row_spans(&fences, text, text.find("//").unwrap(), true)
            .unwrap();
        let (_, spans) = cache
            .row_spans(&fences, text, text.find("abc").unwrap(), true)
            .unwrap();
        assert!(spans.is_empty(), "unexpected spans on abc: {spans:?}");
    }

    #[test]
    fn raw_colors_end_lines_at_a_bare_cr() {
        let text = "```rust\r// comment\rlet x = 1;\r```\r";
        assert_eq!(raw_kinds(text, "//"), Some(vec![TokenKind::Comment]));
        assert_eq!(
            raw_kinds(text, "let"),
            Some(vec![TokenKind::Keyword, TokenKind::Number])
        );
    }

    #[test]
    fn raw_colors_do_not_grow_across_frames() {
        let text = "```rust\n// comment\n```\n";
        let (_, fences) = outline_entries_and_fences_raw(text);
        let mut cache = RawCodeColors::default();
        for _ in 0..100 {
            cache.begin_frame();
            cache
                .row_spans(&fences, text, text.find("//").unwrap(), true)
                .unwrap();
        }
        assert_eq!(cache.spans.len(), 1);
    }

    #[test]
    fn raw_view_colours_known_fences_only() {
        let text = "# Title\n\n```rust\n/* open\nstill comment */ let x = 1;\n```\n\nlet plain\n\n```nope\nlet y\n```\n";
        assert_eq!(
            raw_kinds(text, "still"),
            Some(vec![
                TokenKind::Comment,
                TokenKind::Keyword,
                TokenKind::Number
            ])
        );
        assert_eq!(raw_kinds(text, "let plain"), None);
        assert_eq!(raw_kinds(text, "let y"), None);
        assert_eq!(raw_kinds(text, "```rust"), None);
    }

    #[test]
    fn raw_view_colours_wrapped_rows_and_tabs() {
        let text = "```go\n\tfunc main() {}\n```\n";
        let (_, fences) = crate::model::outline::outline_entries_and_fences_raw(text);
        let line_start = text.find('\t').unwrap();
        let mut cache = RawCodeColors::default();
        cache.begin_frame();
        // A row that starts inside the line (after a wrap) finds its line.
        let (found, spans) = cache
            .row_spans(&fences, text, line_start + 6, false)
            .unwrap();
        assert_eq!(found, line_start);
        let spans = spans.to_vec();
        let row_end = line_start + "\tfunc main() {}".len();
        let (display, map) = crate::markdown::parser::RowOffsetMap::expand_tabs(
            &text[line_start..row_end],
            line_start,
            4,
        )
        .unwrap();
        let mut out = Vec::new();
        raw_row_spans(&spans, line_start, &map, &mut out);
        let func = out.iter().find(|s| s.kind == TokenKind::Keyword).unwrap();
        assert_eq!(&display[func.start as usize..func.end as usize], "func");
    }

    #[test]
    fn edits_drop_checkpoints_from_the_edit_down() {
        let mut cache = CodeColorCache::default();
        cache
            .checkpoints
            .insert(5, (Some(Lang::Rust), LineState::START));
        cache.checkpoints.insert(70, (None, LineState::START));
        cache.keep_before(70);
        assert_eq!(cache.checkpoints.len(), 1);
    }

    #[test]
    fn plain_blocks_remember_they_stay_plain() {
        for fence in ["```", "```text"] {
            let mut text = format!("{fence}\n");
            for _ in 0..20_000 {
                text.push_str("let x = 1;\n");
            }
            text.push_str("```\n");
            let doc = parse_document(&text);
            let last = last_code_line(&doc);
            let mut cache = CodeColorCache::default();
            let mut out = Vec::new();
            cache.begin_frame();
            assert!(!cache.line_spans(&doc, &text, last, &mut out));
            assert!(cache.walked_up >= 19_000, "{fence}: {}", cache.walked_up);
            // The next frame stops at a checkpoint near the line.
            cache.walked_up = 0;
            cache.begin_frame();
            assert!(!cache.line_spans(&doc, &text, last, &mut out));
            assert!(
                cache.walked_up < CHECKPOINT_EVERY,
                "{fence}: {}",
                cache.walked_up
            );
            // So does a line a screen higher.
            cache.walked_up = 0;
            cache.begin_frame();
            assert!(!cache.line_spans(&doc, &text, last - 50, &mut out));
            assert!(
                cache.walked_up < CHECKPOINT_EVERY,
                "{fence}: {}",
                cache.walked_up
            );
            assert!(out.is_empty());
        }
    }

    /// Apply an edit to `doc` and line `cache` up with it as the editor does.
    fn edit(
        doc: &mut ParsedDocument,
        cache: &mut CodeColorCache,
        text: &str,
        old: Range<usize>,
        new_len: usize,
    ) {
        doc.apply_edit(text, old, new_len);
        match doc.meta.last_splice {
            Some((_, start, _, _)) => cache.keep_before(start),
            None => cache.clear(),
        }
    }

    #[test]
    fn editing_the_fence_language_updates_colours() {
        let plain = "x\n```\nlet a = 1;\n```\n";
        let rust = "x\n```rust\nlet a = 1;\n```\n";
        let mut doc = parse_document(plain);
        let mut cache = CodeColorCache::default();
        let mut out = Vec::new();
        cache.begin_frame();
        assert!(!cache.line_spans(&doc, plain, 2, &mut out));
        assert_eq!(cache.checkpoints.get(&2).map(|c| c.0), Some(None));
        // ``` -> ```rust starts colouring.
        edit(&mut doc, &mut cache, rust, 5..5, 4);
        cache.begin_frame();
        assert!(cache.line_spans(&doc, rust, 2, &mut out));
        let kinds: Vec<_> = out.iter().map(|s| s.kind).collect();
        assert_eq!(kinds, [TokenKind::Keyword, TokenKind::Number]);
        // And back stops it.
        edit(&mut doc, &mut cache, plain, 5..9, 0);
        cache.begin_frame();
        assert!(!cache.line_spans(&doc, plain, 2, &mut out));
        assert!(out.is_empty());
    }

    /// A one-line JSON block of about 1 MB, with `after` short lines below.
    fn huge_line_block(after: usize) -> String {
        let mut text = String::from("```json\n[");
        for _ in 0..500_000 {
            text.push_str("1,");
        }
        text.push_str("1]\n");
        for _ in 0..after {
            text.push_str("2\n");
        }
        text.push_str("```\n");
        text
    }

    #[test]
    fn a_huge_line_is_coloured_up_to_the_cap_once() {
        let text = huge_line_block(10);
        let doc = parse_document(&text);
        let mut cache = CodeColorCache::default();
        let mut out = Vec::new();
        cache.begin_frame();
        assert!(cache.line_spans(&doc, &text, 1, &mut out));
        let end = out.last().unwrap().end as usize;
        assert!(end <= LINE_COLOR_MAX && end + 8 > LINE_COLOR_MAX, "{end}");
        assert!(out.iter().all(|s| s.end as usize <= LINE_COLOR_MAX));
        // Kept: the next frame copies the spans instead of lexing.
        assert!(cache.long_lines.get(1).is_some());
        assert!(cache.checkpoints.contains_key(&2));
        let first = out.clone();
        cache.begin_frame();
        assert!(cache.line_spans(&doc, &text, 1, &mut out));
        assert_eq!(out, first);
        // An edit at the line drops it.
        cache.keep_before(1);
        assert!(cache.long_lines.get(1).is_none());
    }

    #[test]
    fn walking_past_a_huge_line_keeps_a_checkpoint_after_it() {
        let text = huge_line_block(10);
        let doc = parse_document(&text);
        let last = last_code_line(&doc);
        let mut cache = CodeColorCache::default();
        let mut out = Vec::new();
        cache.begin_frame();
        assert!(cache.line_spans(&doc, &text, last, &mut out));
        assert!(cache.checkpoints.contains_key(&2));
    }

    #[test]
    fn raw_view_colours_a_huge_line_up_to_the_cap() {
        let text = huge_line_block(0);
        let (_, fences) = crate::model::outline::outline_entries_and_fences_raw(&text);
        let line_start = text.find('[').unwrap();
        let mut cache = RawCodeColors::default();
        cache.begin_frame();
        let (found, spans) = cache.row_spans(&fences, &text, line_start, true).unwrap();
        assert_eq!(found, line_start);
        assert!(!spans.is_empty());
        assert!(spans.iter().all(|s| s.end as usize <= LINE_COLOR_MAX));
        assert!(cache.long_lines.get(line_start).is_some());
        // A row well past the cap stays plain.
        assert!(cache
            .row_spans(&fences, &text, line_start + 100_000, false)
            .is_none());
        // An edit inside the line drops its spans.
        cache.keep_before(line_start + 500);
        assert!(cache.long_lines.get(line_start).is_none());
    }

    #[test]
    fn spans_key_looks_only_at_spans_in_range() {
        let spans: Vec<Span> = (0..1000u32)
            .map(|i| Span {
                start: i * 2,
                end: i * 2 + 1,
                kind: TokenKind::Number,
            })
            .collect();
        let range = 500..600;
        let inside: Vec<Span> = spans
            .iter()
            .copied()
            .filter(|s| (s.end as usize) > range.start && (s.start as usize) < range.end)
            .collect();
        assert_eq!(
            spans_key(7, &spans, range.clone()),
            spans_key(7, &inside, range)
        );
    }

    /// A 1 MB single-line block, shown as 60 wrapped rows: colouring a
    /// frame (spans of the line, then each row's key) stays cheap.
    #[test]
    // Wall-clock limit: flaky on slow CI runners. CI runs it on its own (allowed to fail).
    #[ignore = "timing"]
    fn a_1mb_line_is_coloured_within_budget() {
        let text = huge_line_block(0);
        let doc = parse_document(&text);
        let mut cache = CodeColorCache::default();
        let mut out = Vec::new();
        let frames = 50u32;
        let started = std::time::Instant::now();
        let mut keys = 0u64;
        for _ in 0..frames {
            cache.begin_frame();
            assert!(cache.line_spans(&doc, &text, 1, &mut out));
            for row in 0..60 {
                keys ^= spans_key(1, &out, row * 100..(row + 1) * 100);
            }
        }
        let per_frame = started.elapsed() / frames;
        eprintln!("colouring a 1 MB line: {per_frame:?} per frame ({keys})");
        let limit_ms = if cfg!(debug_assertions) { 25 } else { 2 };
        assert!(
            per_frame < std::time::Duration::from_millis(limit_ms),
            "colouring took {per_frame:?} per frame"
        );
    }

    /// 3,000 lines of 16 KB are well under the line budget, but lexing all
    /// 49 MB in one frame stalled it: the bytes count too.
    #[test]
    fn catching_up_over_long_lines_stays_within_the_byte_budget() {
        let line = "\"ab\", ".repeat(LINE_COLOR_MAX / 6);
        let mut text = String::from("```js\n");
        for _ in 0..3000 {
            text.push_str(&line);
            text.push('\n');
        }
        text.push_str("```\n");
        let doc = parse_document(&text);
        let last = 3000;
        assert_eq!(doc.lines[last].kind(), LineKind::CodeLine);
        let mut cache = CodeColorCache::default();
        let mut out = Vec::new();
        let per_frame_lines = CATCH_UP_BYTES_PER_FRAME.div_ceil(line.len() + 1);
        let mut frames = 0;
        loop {
            cache.begin_frame();
            frames += 1;
            let coloured = cache.line_spans(&doc, &text, last, &mut out);
            if coloured {
                break;
            }
            assert!(cache.behind);
            assert!(frames < 100, "never caught up");
        }
        assert!(frames > 1, "all 49 MB were lexed in one frame");
        assert_eq!(frames, 3000usize.div_ceil(per_frame_lines));
        assert_eq!(out[0].kind, TokenKind::String);

        // The raw view keeps to the same budget.
        let fences = crate::model::outline::outline_entries_and_fences_raw(&text).1;
        let mut raw = RawCodeColors::default();
        let line_start = text.len() - line.len() - 1 - "```\n".len();
        raw.begin_frame();
        let state = raw.state_at(Lang::JavaScript, &text, "```js\n".len(), line_start);
        assert!(state.is_none() && raw.behind);
        assert!(!fences.is_empty());
    }

    #[test]
    fn runs_split_at_span_edges() {
        let base = hsla(0.0, 0.0, 0.5, 1.0);
        let run = TextRun {
            len: 10,
            font: font("Mono"),
            color: base,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let mut palette = [base; 9];
        palette[TokenKind::Keyword.index()] = hsla(0.5, 1.0, 0.5, 1.0);
        let spans = [
            Span {
                start: 2,
                end: 5,
                kind: TokenKind::Keyword,
            },
            Span {
                start: 9,
                end: 14,
                kind: TokenKind::Keyword,
            },
        ];
        // The row shows display bytes 4..14 of the line.
        let runs = color_runs(vec![run], &spans, 4..14, &palette);
        let lens: Vec<_> = runs.iter().map(|r| (r.len, r.color == base)).collect();
        assert_eq!(lens, [(1, false), (4, true), (5, false)]);
        assert_ne!(spans_key(1, &spans, 4..14), spans_key(1, &spans, 0..4));
    }

    #[test]
    fn clear_resets_behind_flag() {
        let mut text = String::from("```python\n\"\"\"\n");
        for _ in 0..(CATCH_UP_PER_FRAME + 10) {
            text.push_str("x\n");
        }
        text.push_str("\"\"\" + 1\n```\n");

        let doc = parse_document(&text);
        let last = last_code_line(&doc);
        let mut cache = CodeColorCache::default();
        let mut out = Vec::new();
        cache.begin_frame();
        assert!(!cache.line_spans(&doc, &text, last, &mut out));
        assert!(cache.behind);
        cache.clear();
        assert!(!cache.behind);
        assert!(cache.checkpoints.is_empty());

        let (_, fences) = outline_entries_and_fences_raw(&text);
        let last_start = text.rfind("\"\"\" + 1").unwrap();
        let mut raw = RawCodeColors::default();
        raw.begin_frame();
        assert!(raw.row_spans(&fences, &text, last_start, true).is_none());
        assert!(raw.behind);
        raw.clear();
        assert!(!raw.behind);
        assert!(raw.checkpoints.is_empty());
    }

    #[test]
    fn trim_checkpoints_keeps_entries_nearest_to_target() {
        let mut map: BTreeMap<usize, usize> = (0..10).map(|i| (i * 10, i)).collect();
        // No-op when within cap.
        trim_checkpoints(&mut map, 50, 10);
        assert_eq!(map.len(), 10);

        // Frontier at the high end: evict oldest keys from the front.
        trim_checkpoints(&mut map, 90, 4);
        assert_eq!(map.keys().copied().collect::<Vec<_>>(), [60, 70, 80, 90]);

        // Target at the low end: evict farthest keys from the back.
        let mut map: BTreeMap<usize, usize> = (0..10).map(|i| (i * 10, i)).collect();
        trim_checkpoints(&mut map, 0, 4);
        assert_eq!(map.keys().copied().collect::<Vec<_>>(), [0, 10, 20, 30]);

        // Target in the middle: survives even when trimmed down to 1.
        let mut map: BTreeMap<usize, usize> = (0..10).map(|i| (i * 10, i)).collect();
        trim_checkpoints(&mut map, 40, 1);
        assert_eq!(map.keys().copied().collect::<Vec<_>>(), [40]);
    }

    #[test]
    fn wysiwyg_catch_up_converges_when_checkpoints_exceed_cap() {
        let mut text = String::with_capacity(CHECKPOINTS_MAX + (CATCH_UP_PER_FRAME + 200) * 2);
        for _ in 0..CHECKPOINTS_MAX {
            text.push('\n');
        }
        text.push_str("```python\n\"\"\"\n");
        for _ in 0..(CATCH_UP_PER_FRAME + 100) {
            text.push_str("x\n");
        }
        text.push_str("\"\"\" + 1\n```\n");

        let doc = parse_document(&text);
        let first_code = CHECKPOINTS_MAX + 1;
        let last = last_code_line(&doc);
        let mut cache = CodeColorCache::default();
        for i in 0..CHECKPOINTS_MAX {
            cache.checkpoints.insert(i, (None, LineState::START));
        }

        let mut out = Vec::new();
        // Frame 1: exceeds CHECKPOINTS_MAX while behind, must keep frontier.
        cache.begin_frame();
        assert!(!cache.line_spans(&doc, &text, last, &mut out));
        assert!(cache.behind);
        assert!(cache.checkpoints.len() <= CHECKPOINTS_MAX);
        assert!(cache
            .checkpoints
            .contains_key(&(first_code + CATCH_UP_PER_FRAME)));

        // Frame 2: resumes from frontier and finishes monotonically.
        cache.begin_frame();
        assert!(cache.line_spans(&doc, &text, last, &mut out));
        assert!(!cache.behind);
        assert_eq!(out[0].kind, TokenKind::String);
        assert!(cache.checkpoints.len() <= CHECKPOINTS_MAX);

        // Frame 3: checkpoints near `last` survived completion trim.
        cache.begin_frame();
        cache.budget = CHECKPOINT_EVERY;
        assert!(cache.line_spans(&doc, &text, last, &mut out));
        assert!(!cache.behind);
        assert_eq!(out[0].kind, TokenKind::String);
    }

    #[test]
    fn raw_catch_up_converges_when_checkpoints_exceed_cap() {
        let mut text = String::with_capacity(CHECKPOINTS_MAX + (CATCH_UP_PER_FRAME + 200) * 2);
        for _ in 0..CHECKPOINTS_MAX {
            text.push('\n');
        }
        text.push_str("```python\n\"\"\"\n");
        for _ in 0..(CATCH_UP_PER_FRAME + 100) {
            text.push_str("x\n");
        }
        text.push_str("\"\"\" + 1\n```\n");

        let (_, fences) = outline_entries_and_fences_raw(&text);
        let body_start = fences[0].open_end as usize;
        let last_start = text.rfind("\"\"\" + 1").unwrap();
        let mut cache = RawCodeColors::default();
        for i in 0..CHECKPOINTS_MAX {
            cache
                .checkpoints
                .insert(i, (Lang::Python, LineState::START));
        }

        // Frame 1: trims while behind and preserves catch-up frontier.
        cache.begin_frame();
        assert!(cache.row_spans(&fences, &text, last_start, true).is_none());
        assert!(cache.behind);
        assert!(cache.checkpoints.len() <= CHECKPOINTS_MAX);
        assert!(
            cache
                .checkpoints
                .range((body_start + 1)..last_start)
                .next_back()
                .is_some(),
            "expected frontier checkpoint to survive trim"
        );

        // Frame 2: resumes from frontier and finishes monotonically.
        cache.begin_frame();
        let (_, spans) = cache.row_spans(&fences, &text, last_start, true).unwrap();
        assert_eq!(spans[0].kind, TokenKind::String);
        assert!(!cache.behind);
        assert!(cache.checkpoints.len() <= CHECKPOINTS_MAX);

        // Frame 3: checkpoints near `last_start` survived completion trim so
        // repainting doesn't restart from byte 0.
        cache.begin_frame();
        cache.budget = CHECKPOINT_EVERY;
        let (_, spans) = cache.row_spans(&fences, &text, last_start, true).unwrap();
        assert_eq!(spans[0].kind, TokenKind::String);
        assert!(!cache.behind);
    }

    #[test]
    fn splice_for_edit_preserves_later_blocks_and_invalidates_edited_block() {
        let mut text = String::from("intro\n```rust\nlet a = 1;\n```\n");
        for i in 0..40 {
            text.push_str(&format!("prose line {i}\n\n"));
        }
        text.push_str("```rust\n");
        for _ in 0..100 {
            text.push_str("let b = 2;\n");
        }
        text.push_str("```\n");
        let mut doc = parse_document(&text);
        let mut cache = CodeColorCache::default();
        let mut out = Vec::new();
        let last = last_code_line(&doc);
        cache.begin_frame();
        assert!(cache.line_spans(&doc, &text, last, &mut out));
        let second_block_cp = *cache.checkpoints.keys().next_back().unwrap();
        assert!(second_block_cp > 85);

        // Insert a new line in prose above both blocks: second block's checkpoint shifts by +1.
        let mut edited = String::from("intro\nextra\n");
        edited.push_str(&text["intro\n".len()..]);
        doc.apply_edit(&edited, 6..6, "extra\n".len());
        let (_, start, removed, inserted) = doc.meta.last_splice.unwrap();
        cache.splice_for_edit(&doc, start, removed, inserted);
        assert!(cache.checkpoints.contains_key(&(second_block_cp + 1)));

        // Edit inside the first code block: second block's checkpoint still survives.
        let pos = edited.find("let a = 1;").unwrap();
        let mut edited2 = edited.clone();
        edited2.replace_range(pos..pos + 10, "let a = 9;");
        doc.apply_edit(&edited2, pos..pos + 10, 10);
        let (_, start, removed, inserted) = doc.meta.last_splice.unwrap();
        cache.splice_for_edit(&doc, start, removed, inserted);
        assert!(cache.checkpoints.contains_key(&(second_block_cp + 1)));

        // Editing the second block's opening fence invalidates its checkpoints.
        let fence_pos = edited2.rfind("```rust").unwrap();
        let mut edited3 = edited2.clone();
        edited3.replace_range(fence_pos..fence_pos + 7, "```");
        doc.apply_edit(&edited3, fence_pos..fence_pos + 7, 3);
        let (_, start, removed, inserted) = doc.meta.last_splice.unwrap();
        cache.splice_for_edit(&doc, start, removed, inserted);
        assert!(!cache.checkpoints.contains_key(&(second_block_cp + 1)));
    }

    #[test]
    fn color_runs_bounds_capacity_to_visible_row() {
        let js = Lang::from_fence_info("js").unwrap();
        let line = "const a=1;let b=\"x\";".repeat(819); // 16,380 bytes
        let mut spans = Vec::new();
        highlight_line(js, LineState::START, &line, &mut spans);
        assert!(
            spans.len() > 3_000,
            "expected thousands of spans, got {}",
            spans.len()
        );
        let palette = [gpui::hsla(0.0, 0.0, 0.5, 1.0); 9];
        let base_run = gpui::TextRun {
            len: 80,
            font: gpui::font("monospace"),
            color: palette[0],
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let mut total_cap = 0usize;
        let mut total_len = 0usize;
        for r in 0..(line.len() / 80) {
            let start = r * 80;
            let end = start + 80;
            let out = color_runs(vec![base_run.clone()], &spans, start..end, &palette);
            // Each row has ~16 spans (~33 runs), never the whole line's 6,500+ runs.
            assert!(
                out.capacity() < 128,
                "row {r} over-allocated capacity={}",
                out.capacity()
            );
            total_cap += out.capacity();
            total_len += out.len();
        }
        assert!(
            total_cap <= total_len * 3,
            "cap={total_cap} len={total_len}"
        );
    }

    #[test]
    #[ignore = "timing"]
    fn plan_fix_bench_color_runs_wrapped_line() {
        let js_line = "const a=1;let b=\"x\";".repeat(819); // 16,380 bytes
        let mut spans = Vec::new();
        highlight_line(
            Lang::from_fence_info("js").unwrap(),
            LineState::START,
            &js_line,
            &mut spans,
        );
        assert!(spans.len() > 3_000, "got {} spans", spans.len());
        let palette = [gpui::hsla(0.0, 0.0, 0.5, 1.0); 9];
        let base_run = gpui::TextRun {
            len: 80,
            font: gpui::font("monospace"),
            color: palette[0],
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let rows = js_line.len() / 80;
        let mut total_cap_bytes = 0usize;
        let mut total_len_bytes = 0usize;
        let mut unclipped_cap_bytes = 0usize;
        let t0 = std::time::Instant::now();
        for r in 0..rows {
            let start = r * 80;
            let end = start + 80;
            let first = spans.partition_point(|s| (s.end as usize) <= start);
            unclipped_cap_bytes +=
                (1 + (spans.len() - first) * 2) * std::mem::size_of::<gpui::TextRun>();
            let out = color_runs(vec![base_run.clone()], &spans, start..end, &palette);
            total_cap_bytes += out.capacity() * std::mem::size_of::<gpui::TextRun>();
            total_len_bytes += out.len() * std::mem::size_of::<gpui::TextRun>();
        }
        println!(
            "[B3-color_runs] 16KB JS line ({} spans, {rows} rows): took={:?}, cap={} KiB (unclipped would be {} KiB) vs used={} KiB ({:.1}x)",
            spans.len(),
            t0.elapsed(),
            total_cap_bytes / 1024,
            unclipped_cap_bytes / 1024,
            total_len_bytes / 1024,
            total_cap_bytes as f64 / total_len_bytes.max(1) as f64
        );
    }
}
