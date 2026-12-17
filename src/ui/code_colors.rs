//! Colours for fenced code blocks in the editor.
//!
//! Only the lines being drawn are lexed. A line's lexer needs the state left
//! by the lines above it in its block (an open block comment or multi-line
//! string), so [`CodeColorCache`] keeps that state at every
//! [`CHECKPOINT_EVERY`]-th code line. Drawing a line deep in a big block
//! then costs the walk from the nearest checkpoint, not from the fence.
//! Checkpoints above an edit stay valid; the editor drops the rest.

use std::collections::BTreeMap;
use std::ops::Range;

use gpui::{Hsla, TextRun};

use crate::markdown::highlight::{highlight_line, line_end_state, Lang, LineState, Span};
use crate::markdown::{LineKind, ParsedDocument, ParsedLine};
use crate::model::outline::RawFence;

/// Every how many code lines a lexer state is kept.
const CHECKPOINT_EVERY: usize = 64;
/// Most code lines lexed per frame to catch up from a far checkpoint. A
/// line in a block that needs more is drawn plain this frame and coloured
/// on a later one, so one huge block never stalls a frame.
const CATCH_UP_PER_FRAME: usize = 20_000;
/// Drop every checkpoint past this many (about 4 MB of code lines).
const CHECKPOINTS_MAX: usize = 64 * 1024;

#[derive(Clone, Default)]
pub(crate) struct CodeColorCache {
    /// Lexer state at the start of code line `idx`, with its block's language.
    checkpoints: BTreeMap<usize, (Lang, LineState)>,
    /// This frame: the state at the start of the line after the last one
    /// coloured, so consecutive lines don't search again.
    next: Option<(usize, Lang, LineState)>,
    /// This frame: lines still allowed for catching up.
    budget: usize,
    /// This frame: some line was drawn plain because the budget ran out.
    pub(crate) behind: bool,
}

impl CodeColorCache {
    pub(crate) fn begin_frame(&mut self) {
        self.next = None;
        self.budget = CATCH_UP_PER_FRAME;
        self.behind = false;
    }

    /// Keep only what lies before line `first_changed` (an edit's first line).
    pub(crate) fn keep_before(&mut self, first_changed: usize) {
        self.checkpoints.split_off(&first_changed);
        self.next = None;
    }

    pub(crate) fn clear(&mut self) {
        self.checkpoints.clear();
        self.next = None;
    }

    /// Colour code line `idx` of `doc` into `out` (cleared first). Returns
    /// `false`, with `out` empty, for a line that stays plain: not a fenced
    /// code line, no known language, or not reached yet this frame.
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
        let Some((lang, state)) = self.state_at(doc, content, idx) else {
            return false;
        };
        let end = highlight_line(lang, state, code_text(line, content), out);
        self.next = Some((idx + 1, lang, end));
        true
    }

    fn state_at(
        &mut self,
        doc: &ParsedDocument,
        content: &str,
        idx: usize,
    ) -> Option<(Lang, LineState)> {
        if let Some((at, lang, state)) = self.next {
            // The line above was coloured and both are code lines, so they
            // share a block.
            if at == idx {
                return Some((lang, state));
            }
        }
        // Walk up to the nearest checkpoint in this block, or its fence.
        let nearest = self
            .checkpoints
            .range(..=idx)
            .next_back()
            .map(|(&k, &v)| (k, v));
        let floor = nearest.map_or(0, |(k, _)| k);
        let mut j = idx;
        let (mut at, lang, mut state) = loop {
            if let Some((k, (lang, state))) = nearest.filter(|&(k, _)| k == j) {
                break (k, lang, state);
            }
            if j == 0 || j < floor {
                return None;
            }
            let above = &doc.lines[j - 1];
            match above.kind() {
                LineKind::CodeLine => j -= 1,
                LineKind::CodeFence { opening: true, .. } => {
                    let lang = Lang::from_fence_info(above.fence_language(content)?)?;
                    self.checkpoints.insert(j, (lang, LineState::START));
                    break (j, lang, LineState::START);
                }
                _ => return None,
            }
        };
        // Then down to `idx`, keeping a checkpoint now and then.
        if idx - at > self.budget {
            let stop = at + self.budget;
            while at < stop {
                state = line_end_state(lang, state, code_text(&doc.lines[at], content));
                at += 1;
                if at.is_multiple_of(CHECKPOINT_EVERY) {
                    self.checkpoints.insert(at, (lang, state));
                }
            }
            self.checkpoints.insert(at, (lang, state));
            self.budget = 0;
            self.behind = true;
            return None;
        }
        self.budget -= idx - at;
        while at < idx {
            state = line_end_state(lang, state, code_text(&doc.lines[at], content));
            at += 1;
            if at.is_multiple_of(CHECKPOINT_EVERY) {
                self.checkpoints.insert(at, (lang, state));
            }
        }
        if self.checkpoints.len() > CHECKPOINTS_MAX {
            self.checkpoints.clear();
        }
        Some((lang, state))
    }
}

/// Longest raw line that is coloured; a longer one is drawn plain, so a
/// huge single line is never lexed for each of its rows.
const RAW_LINE_MAX: usize = 16 * 1024;

/// Raw view: the same colours, for code between the fences found by the raw
/// outline scan. Lines are found by byte offset; lexer states are kept at
/// line starts, every [`CHECKPOINT_EVERY`]-th line.
#[derive(Clone, Default)]
pub(crate) struct RawCodeColors {
    checkpoints: BTreeMap<usize, (Lang, LineState)>,
    /// This frame: the state at the start of the line after the last one
    /// coloured.
    next: Option<(usize, Lang, LineState)>,
    /// This frame: the last line coloured, by its start, with its spans
    /// (relative to the line start), for that line's other rows.
    line: Option<usize>,
    spans: Vec<Span>,
    budget: usize,
    pub(crate) behind: bool,
}

impl RawCodeColors {
    pub(crate) fn begin_frame(&mut self) {
        self.next = None;
        self.line = None;
        self.budget = CATCH_UP_PER_FRAME;
        self.behind = false;
    }

    /// Keep only the states of lines that start before byte `first_changed`.
    pub(crate) fn keep_before(&mut self, first_changed: usize) {
        self.checkpoints.split_off(&first_changed);
        self.next = None;
        self.line = None;
    }

    pub(crate) fn clear(&mut self) {
        self.checkpoints.clear();
        self.next = None;
        self.line = None;
    }

    /// Spans of the code line holding the raw row that starts at byte
    /// `row_start`, relative to the line's start, with that start; `None`
    /// for a row outside fenced code of a known language, or not reached
    /// yet this frame.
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
            let from = body_start.max(row_start.saturating_sub(RAW_LINE_MAX));
            match memchr::memrchr(b'\n', &bytes[from..row_start]) {
                Some(i) => from + i + 1,
                None if from == body_start => body_start,
                None => return None,
            }
        };
        if self.line == Some(line_start) {
            return Some((line_start, &self.spans));
        }
        let lang = raw_fence_lang(content, fence)?;
        let mut state = self.state_at(lang, content, body_start, line_start)?;
        let line_end = raw_line_end(bytes, line_start, body_end);
        if line_end - line_start > RAW_LINE_MAX {
            return None;
        }
        let text = content.get(line_start..line_end)?;
        state = highlight_line(lang, state, text, &mut self.spans);
        self.next = Some((next_line(bytes, line_end, body_end), lang, state));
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
            if walked == self.budget {
                self.checkpoints.insert(at, (lang, state));
                self.budget = 0;
                self.behind = true;
                return None;
            }
            let end = raw_line_end(bytes, at, line_start);
            state = line_end_state(lang, state, content.get(at..end).unwrap_or(""));
            at = next_line(bytes, end, line_start);
            walked += 1;
            if walked.is_multiple_of(CHECKPOINT_EVERY) {
                self.checkpoints.insert(at, (lang, state));
            }
        }
        self.budget -= walked;
        if self.checkpoints.len() > CHECKPOINTS_MAX {
            self.checkpoints.clear();
        }
        Some(state)
    }
}

/// End of the line starting at `start` (before `\r\n` or `\n`), at most `limit`.
fn raw_line_end(bytes: &[u8], start: usize, limit: usize) -> usize {
    let end = memchr::memchr(b'\n', &bytes[start..limit]).map_or(limit, |i| start + i);
    if end > start && bytes[end - 1] == b'\r' {
        end - 1
    } else {
        end
    }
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
    for (display, source, atomic) in &map.segments {
        let s0 = source.start.saturating_sub(line_start);
        let s1 = source.end.saturating_sub(line_start);
        for span in spans {
            let (a, b) = (span.start as usize, span.end as usize);
            let piece = if *atomic {
                // A tab shown as spaces takes the colour of its span.
                if !(a..b).contains(&s0) {
                    continue;
                }
                display.clone()
            } else {
                let (lo, hi) = (a.max(s0), b.min(s1));
                if lo >= hi {
                    continue;
                }
                display.start + lo - s0..display.start + hi - s0
            };
            out.push(Span {
                start: piece.start as u32,
                end: piece.end as u32,
                kind: span.kind,
            });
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
    if spans.first().is_none_or(|s| s.start as usize >= range.end) {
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

/// Mix the spans that fall in `range` into a shaped-line cache key.
pub(crate) fn spans_key(key: u64, spans: &[Span], range: Range<usize>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = crate::fxhash::FxHasher::seeded();
    key.hash(&mut h);
    for s in spans {
        let (start, end) = (s.start as usize, s.end as usize);
        if end <= range.start || start >= range.end {
            continue;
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
        cache.checkpoints.insert(5, (Lang::Rust, LineState::START));
        cache.checkpoints.insert(70, (Lang::Rust, LineState::START));
        cache.keep_before(70);
        assert_eq!(cache.checkpoints.len(), 1);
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
}
