//! Pure text-buffer operations: caret movement, edits, formatting, and search.
//!
//! Undo stores each change as a diff (deleted bytes + inserted bytes) and drops
//! the oldest diffs once the stored text exceeds [`UNDO_BYTE_BUDGET`].

use std::collections::VecDeque;
use std::ops::Range;
use std::time::Instant;
use unicode_segmentation::UnicodeSegmentation;

use crate::markdown::scan_list_marker;

/// Maximum total bytes of deleted + inserted text kept on the undo and redo stacks.
/// Large enough that one whole-document step (Select All + type on a
/// multi-megabyte note) survives the next keystroke; small next to the
/// parse cache of the same note.
pub const UNDO_BYTE_BUDGET: usize = 8 * 1024 * 1024;

/// Typing that continues the same word inside this window is one undo step.
pub const TYPING_BURST_MS: u64 = 1_000;

/// Columns between tab stops when a code or plain-text tab shows a `\t`.
pub const TAB_DISPLAY_COLUMNS: usize = 4;

/// Hide zoom and save toasts after this long.
pub const TRANSIENT_TTL_MS: u64 = 1_500;

/// A non-empty selection stored with an undo entry.
///
/// Offsets are absolute in the document that entry restores. A collapsed
/// caret leaves this empty so undo keeps the single-offset path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionSnap {
    pub start: usize,
    pub end: usize,
    pub reversed: bool,
}

/// Caret, and selection when the edit had one, after undo or redo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRestore {
    pub caret: usize,
    pub selection: Option<SelectionSnap>,
    /// The bytes replaced in the content and the length written there.
    pub replaced: (std::ops::Range<usize>, usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionPair {
    pub undo: Option<SelectionSnap>,
    pub redo: Option<SelectionSnap>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffEdit {
    pub start: u32,
    /// Caret restored when this edit is applied. Defaults to the end of the
    /// deleted range (the document after the inverse write).
    pub undo_caret: u32,
    /// Caret restored when this edit is inverted again. Defaults to the end
    /// of the inserted text.
    pub redo_caret: u32,
    pub deleted: Box<str>,
    pub inserted: String,
    pub sels: Option<Box<SelectionPair>>,
}

const _: () = assert!(std::mem::size_of::<DiffEdit>() <= 64);

fn saturating_u32(v: usize) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

impl DiffEdit {
    pub fn cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.deleted.len()
            + self.inserted.capacity()
            + if self.sels.is_some() {
                std::mem::size_of::<SelectionPair>()
            } else {
                0
            }
    }

    pub fn new(start: usize, deleted: String, inserted: String) -> Self {
        let undo_caret = saturating_u32(start + deleted.len());
        let redo_caret = saturating_u32(start + inserted.len());
        Self {
            start: saturating_u32(start),
            undo_caret,
            redo_caret,
            deleted: deleted.into_boxed_str(),
            inserted,
            sels: None,
        }
    }

    #[inline]
    pub fn start(&self) -> usize {
        self.start as usize
    }

    #[inline]
    pub fn undo_caret(&self) -> usize {
        self.undo_caret as usize
    }

    pub fn set_carets(&mut self, undo: usize, redo: usize) {
        self.undo_caret = saturating_u32(undo);
        self.redo_caret = saturating_u32(redo);
    }

    pub fn set_selections(&mut self, undo: Option<SelectionSnap>, redo: Option<SelectionSnap>) {
        self.sels = if undo.is_none() && redo.is_none() {
            None
        } else {
            Some(Box::new(SelectionPair { undo, redo }))
        };
    }
}

#[derive(Debug, Clone, Default)]
pub struct UndoHistory {
    undo: VecDeque<DiffEdit>,
    redo: Vec<DiffEdit>,
    undo_bytes: usize,
    redo_bytes: usize,
    last_edit: Option<Instant>,
    /// Typing inside a freshly created formatted span is one undo step: the
    /// wrap edit and every later edit that lands inside its inserted region
    /// compose into a single entry until `seal` or a non-fitting edit.
    span_group_open: bool,
}

/// Group a continued word into the previous undo step.
/// A space, newline, deletion, non-adjacent caret, or a pause starts a new step.
pub fn coalesce_typing(previous: &DiffEdit, next: &DiffEdit, elapsed_ms: u64) -> bool {
    if elapsed_ms >= TYPING_BURST_MS {
        return false;
    }
    if !previous.deleted.is_empty() || !next.deleted.is_empty() {
        return false;
    }
    if previous.inserted.is_empty() || next.inserted.is_empty() {
        return false;
    }
    if next.start() != previous.start() + previous.inserted.len() {
        return false;
    }
    let previous_is_word = !previous.inserted.chars().any(char::is_whitespace);
    let next_is_word = !next.inserted.chars().any(char::is_whitespace);
    previous_is_word && next_is_word
}

/// True when what an edit really adds holds whitespace. A span
/// rewrite replaces the whole `**...**` run, so the shared text at both ends
/// of `deleted` and `inserted` is left out first.
fn net_change_has_whitespace(edit: &DiffEdit) -> bool {
    let (old, new) = (&*edit.deleted, edit.inserted.as_str());
    let prefix: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let (old, new) = (&old[prefix..], &new[prefix..]);
    let suffix: usize = old
        .chars()
        .rev()
        .zip(new.chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    // Only added whitespace breaks a group; taking text back never does, so
    // an input method cancelling its text still collapses the whole step.
    new[..new.len() - suffix].chars().any(char::is_whitespace)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeleteRun {
    /// Backspace: the new edit sits right before the previous one.
    Backward,
    /// Delete: the new edit starts where the previous one did.
    Forward,
}

/// Group a run of single-character Backspace or Delete presses into the
/// previous undo step, with the same limits as typing: inside the burst
/// window, no whitespace, one grapheme at a time, no stored selections.
fn coalesce_deletion(previous: &DiffEdit, next: &DiffEdit, elapsed_ms: u64) -> Option<DeleteRun> {
    if elapsed_ms >= TYPING_BURST_MS
        || !previous.inserted.is_empty()
        || !next.inserted.is_empty()
        || previous.deleted.is_empty()
        || next.deleted.is_empty()
        || previous.sels.is_some()
        || next.sels.is_some()
        || previous.deleted.chars().any(char::is_whitespace)
        || next.deleted.chars().any(char::is_whitespace)
        || next.deleted.graphemes(true).count() != 1
    {
        return None;
    }
    if next.start() + next.deleted.len() == previous.start() {
        Some(DeleteRun::Backward)
    } else if next.start() == previous.start() {
        Some(DeleteRun::Forward)
    } else {
        None
    }
}

/// Compose `edit` into `previous` when it only rewrites bytes the group
/// itself inserted. The group's entry replaces an originally empty gap, so
/// its `deleted` stays empty and undo removes everything the span typing
/// produced in one step.
fn absorb_into_span_group(previous: &mut DiffEdit, edit: &DiffEdit) -> bool {
    if !previous.deleted.is_empty() {
        return false;
    }
    let p_start = previous.start();
    let e_start = edit.start();
    let end = p_start + previous.inserted.len();
    if e_start < p_start || e_start > end || e_start + edit.deleted.len() > end {
        return false;
    }
    let offset = e_start - p_start;
    previous
        .inserted
        .replace_range(offset..offset + edit.deleted.len(), &edit.inserted);
    previous.redo_caret = saturating_u32(p_start + previous.inserted.len());
    true
}

impl UndoHistory {
    #[cfg(test)]
    pub fn stored_bytes(&self) -> usize {
        self.undo_bytes + self.redo_bytes
    }

    pub fn push(&mut self, edit: DiffEdit) {
        self.push_at(edit, Instant::now());
    }

    /// Push the edit that opens a formatted span; later edits inside the
    /// span's text join the same undo step.
    pub fn push_span_opening(&mut self, edit: DiffEdit) {
        self.push_at(edit, Instant::now());
        if !self.undo.is_empty() {
            self.span_group_open = true;
        }
    }

    /// End any open undo grouping: the next edit starts a new step.
    pub fn seal(&mut self) {
        self.last_edit = None;
        self.span_group_open = false;
        if let Some(last) = self.undo.back_mut() {
            let before = last.cost();
            last.inserted.shrink_to_fit();
            let after = last.cost();
            self.undo_bytes = self.undo_bytes.saturating_sub(before.saturating_sub(after));
        }
    }

    pub fn push_at(&mut self, mut edit: DiffEdit, now: Instant) {
        if edit.deleted.is_empty() && edit.inserted.is_empty() {
            return;
        }
        if self.span_group_open {
            // The group follows the typing rules: a pause, a space or other
            // word break in the typed change, or a group that would outgrow
            // the undo budget ends it.
            let elapsed = self
                .last_edit
                .map(|then| now.saturating_duration_since(then).as_millis() as u64)
                .unwrap_or(u64::MAX);
            if elapsed >= TYPING_BURST_MS
                || net_change_has_whitespace(&edit)
                || edit.cost() > UNDO_BYTE_BUDGET
            {
                self.span_group_open = false;
            }
        }
        if self.span_group_open {
            let mut resized = None;
            let absorbed = match self.undo.back_mut() {
                Some(previous) => {
                    let before = previous.cost();
                    let ok = absorb_into_span_group(previous, &edit);
                    resized = Some((before, previous.cost()));
                    ok
                }
                None => false,
            };
            if absorbed {
                if let Some((before, after)) = resized {
                    self.undo_bytes = (self.undo_bytes + after).saturating_sub(before);
                }
                // A group that ended up empty (everything it inserted was
                // taken back) is no undo step at all.
                if self
                    .undo
                    .back()
                    .is_some_and(|p| p.deleted.is_empty() && p.inserted.is_empty())
                {
                    if let Some(dropped) = self.undo.pop_back() {
                        self.undo_bytes = self.undo_bytes.saturating_sub(dropped.cost());
                    }
                    self.span_group_open = false;
                }
                while self.undo_bytes > UNDO_BYTE_BUDGET && self.undo.len() > 1 {
                    let Some(dropped) = self.undo.pop_front() else {
                        break;
                    };
                    self.undo_bytes = self.undo_bytes.saturating_sub(dropped.cost());
                }
                self.redo.clear();
                self.redo_bytes = 0;
                self.last_edit = Some(now);
                return;
            }
            self.span_group_open = false;
        }
        let elapsed = self
            .last_edit
            .map(|then| now.saturating_duration_since(then).as_millis() as u64)
            .unwrap_or(u64::MAX);
        let merge = self
            .undo
            .back()
            .is_some_and(|previous| coalesce_typing(previous, &edit, elapsed));
        let delete_run = if merge {
            None
        } else {
            self.undo
                .back()
                .and_then(|previous| coalesce_deletion(previous, &edit, elapsed))
        };
        if merge {
            if let Some(previous) = self.undo.back_mut() {
                let before = previous.cost();
                previous.inserted.push_str(&edit.inserted);
                previous.redo_caret = saturating_u32(previous.start() + previous.inserted.len());
                let after = previous.cost();
                self.undo_bytes = (self.undo_bytes + after).saturating_sub(before);
            }
        } else if let (Some(run), Some(previous)) = (delete_run, self.undo.back_mut()) {
            let before = previous.cost();
            // An undo caret at the end of the restored text stays there.
            let undo_at_end = previous.undo_caret() == previous.start() + previous.deleted.len();
            let mut deleted = String::from(std::mem::take(&mut previous.deleted));
            match run {
                DeleteRun::Backward => {
                    deleted.insert_str(0, &edit.deleted);
                    previous.start = edit.start;
                }
                DeleteRun::Forward => deleted.push_str(&edit.deleted),
            }
            previous.deleted = deleted.into_boxed_str();
            if undo_at_end {
                previous.undo_caret = saturating_u32(previous.start() + previous.deleted.len());
            }
            previous.redo_caret = previous.start;
            let after = previous.cost();
            self.undo_bytes = (self.undo_bytes + after).saturating_sub(before);
        } else {
            if let Some(previous) = self.undo.back_mut() {
                let before = previous.cost();
                previous.inserted.shrink_to_fit();
                let after = previous.cost();
                self.undo_bytes = self.undo_bytes.saturating_sub(before.saturating_sub(after));
            }
            edit.inserted.shrink_to_fit();
            self.undo_bytes += edit.cost();
            self.undo.push_back(edit);
        }
        while self.undo_bytes > UNDO_BYTE_BUDGET && self.undo.len() > 1 {
            let Some(dropped) = self.undo.pop_front() else {
                break;
            };
            self.undo_bytes = self.undo_bytes.saturating_sub(dropped.cost());
        }
        self.redo.clear();
        self.redo_bytes = 0;
        self.last_edit = Some(now);
    }

    /// Undo the latest edit.
    ///
    /// The caret is the edit's `undo_caret`, which defaults to the end of the
    /// restored (previously deleted) text. A stored selection is returned with
    /// it and is not snapped by this function.
    pub fn peek_undo_replace(&self) -> Option<(Range<usize>, &str)> {
        let edit = self.undo.back()?;
        let start = edit.start();
        Some((start..start + edit.inserted.len(), &edit.deleted))
    }

    pub fn peek_redo_replace(&self) -> Option<(Range<usize>, &str)> {
        let edit = self.redo.last()?;
        let start = edit.start();
        Some((start..start + edit.inserted.len(), &edit.deleted))
    }

    pub fn undo(&mut self, content: &mut String) -> Option<HistoryRestore> {
        let edit = self.undo.pop_back()?;
        self.last_edit = None;
        self.span_group_open = false;
        self.undo_bytes = self.undo_bytes.saturating_sub(edit.cost());
        let start = edit.start();
        let end = start + edit.inserted.len();
        if end > content.len() || content.get(start..end).is_none() {
            return None;
        }
        let caret = edit
            .undo_caret()
            .min(content.len() - edit.inserted.len() + edit.deleted.len());
        let inserted = edit.deleted.into_string();
        replace_range_lean(content, start..end, &inserted);
        let replaced = (start..end, inserted.len());
        let caret = caret.min(content.len());
        let (undo_sel, redo_sel) = match edit.sels {
            Some(pair) => (pair.undo, pair.redo),
            None => (None, None),
        };
        let selection = undo_sel.clone();
        let mut inverse = DiffEdit {
            start: edit.start,
            undo_caret: edit.redo_caret,
            redo_caret: edit.undo_caret,
            deleted: edit.inserted.into_boxed_str(),
            inserted,
            sels: None,
        };
        inverse.set_selections(redo_sel, undo_sel);
        self.redo_bytes += inverse.cost();
        self.redo.push(inverse);
        Some(HistoryRestore {
            caret,
            selection,
            replaced,
        })
    }

    /// Redo the latest undone edit.
    ///
    /// The caret is the stored redo caret, which defaults to the end of the
    /// text just written.
    pub fn redo(&mut self, content: &mut String) -> Option<HistoryRestore> {
        let edit = self.redo.pop()?;
        self.last_edit = None;
        self.span_group_open = false;
        self.redo_bytes = self.redo_bytes.saturating_sub(edit.cost());
        let start = edit.start();
        let end = start + edit.inserted.len();
        if end > content.len() || content.get(start..end).is_none() {
            return None;
        }
        let caret = edit
            .undo_caret()
            .min(content.len() - edit.inserted.len() + edit.deleted.len());
        let inserted = edit.deleted.into_string();
        replace_range_lean(content, start..end, &inserted);
        let replaced = (start..end, inserted.len());
        let caret = caret.min(content.len());
        let (undo_sel, redo_sel) = match edit.sels {
            Some(pair) => (pair.undo, pair.redo),
            None => (None, None),
        };
        let selection = undo_sel.clone();
        let mut inverse = DiffEdit {
            start: edit.start,
            undo_caret: edit.redo_caret,
            redo_caret: edit.undo_caret,
            deleted: edit.inserted.into_boxed_str(),
            inserted,
            sels: None,
        };
        inverse.set_selections(redo_sel, undo_sel);
        self.undo_bytes += inverse.cost();
        self.undo.push_back(inverse);
        Some(HistoryRestore {
            caret,
            selection,
            replaced,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caret {
    /// Inclusive-exclusive byte range. `start <= end`.
    pub range: Range<usize>,
    pub reversed: bool,
    /// Preferred 1-based column for vertical movement.
    pub preferred_col: Option<usize>,
    /// Horizontal position (1/16 px) that Up/Down aim for, valid only while
    /// the caret still sits at the offset the vertical move put it on.
    pub preferred_x: Option<(usize, i32)>,
}

impl Default for Caret {
    fn default() -> Self {
        Self {
            range: 0..0,
            reversed: false,
            preferred_col: None,
            preferred_x: None,
        }
    }
}

impl Caret {
    pub fn cursor(&self) -> usize {
        if self.reversed {
            self.range.start
        } else {
            self.range.end
        }
    }

    pub fn move_to(&mut self, offset: usize) {
        self.range = offset..offset;
        self.reversed = false;
        self.preferred_col = None;
        self.preferred_x = None;
    }

    /// Extend the selection to `offset`, keeping the anchor (the end that is not the caret).
    pub fn select_to(&mut self, offset: usize) {
        let anchor = if self.range.is_empty() {
            self.cursor()
        } else if self.reversed {
            self.range.end
        } else {
            self.range.start
        };
        if offset < anchor {
            self.range = offset..anchor;
            self.reversed = true;
        } else {
            self.range = anchor..offset;
            self.reversed = false;
        }
        self.preferred_col = None;
        self.preferred_x = None;
    }

    /// Clamp both ends to `content` and snap them onto char boundaries.
    pub fn clamp(&mut self, content: &str) {
        let len = content.len();
        self.range.start = floor_char_boundary(content, self.range.start.min(len));
        self.range.end = floor_char_boundary(content, self.range.end.min(len));
        if self.range.end < self.range.start {
            self.range = self.range.end..self.range.start;
        }
    }
}

pub fn floor_char_boundary(content: &str, mut index: usize) -> usize {
    if index >= content.len() {
        return content.len();
    }
    while index > 0 && !content.is_char_boundary(index) {
        index -= 1;
    }
    index
}

pub fn previous_grapheme(content: &str, offset: usize) -> usize {
    let offset = floor_char_boundary(content, offset.min(content.len()));
    content[..offset]
        .grapheme_indices(true)
        .next_back()
        .map(|(index, _)| index)
        .unwrap_or(0)
}

pub fn next_grapheme(content: &str, offset: usize) -> usize {
    let offset = floor_char_boundary(content, offset.min(content.len()));
    content[offset..]
        .grapheme_indices(true)
        .nth(1)
        .map(|(index, _)| offset + index)
        .unwrap_or(content.len())
}

/// Byte length of the line ending at `offset`.
/// A line ending is LF, a lone CR, or CRLF. Any other byte has length 0.
pub fn line_ending_len(content: &str, offset: usize) -> usize {
    let bytes = content.as_bytes();
    if offset >= bytes.len() {
        return 0;
    }
    match bytes[offset] {
        b'\n' => 1,
        b'\r' => usize::from(offset + 1 < bytes.len() && bytes[offset + 1] == b'\n') + 1,
        _ => 0,
    }
}

/// If `offset` sits on the LF of a CRLF, move it back to the CR.
/// The caret then stands at the end of the line, never between the two bytes.
pub fn snap_off_ending_interior(content: &str, offset: usize) -> usize {
    let offset = offset.min(content.len());
    if offset > 0
        && line_ending_len(content, offset - 1) == 2
        && content.as_bytes().get(offset) == Some(&b'\n')
    {
        offset - 1
    } else {
        offset
    }
}

/// Byte length of the line ending that ends immediately before `offset`.
pub fn line_ending_len_before(content: &str, offset: usize) -> usize {
    if offset == 0 || offset > content.len() {
        return 0;
    }
    let bytes = content.as_bytes();
    if bytes[offset - 1] == b'\n' && offset >= 2 && bytes[offset - 2] == b'\r' {
        2
    } else if bytes[offset - 1] == b'\n' || bytes[offset - 1] == b'\r' {
        1
    } else {
        0
    }
}

#[derive(Clone, Copy)]
struct TextLine {
    start: usize,
    /// First byte of the line ending, or `content.len()` when the line has none.
    content_end: usize,
    /// First byte of the next line.
    next: usize,
}

/// The line that contains `offset`. A caret between CR and LF belongs to the
/// line that owns that CRLF, and its content end is the CR, not the LF.
fn line_span_at(content: &str, offset: usize) -> TextLine {
    // Look only around `offset`: callers run this once per line of a
    // selection, and scanning from the top made those commands O(n²).
    let bytes = content.as_bytes();
    let offset = offset.min(bytes.len());
    let is_eol = |b: &u8| *b == b'\n' || *b == b'\r';
    // A caret between CR and LF: that CR ends this line, not the previous one.
    let between_crlf =
        offset > 0 && bytes.get(offset) == Some(&b'\n') && bytes[offset - 1] == b'\r';
    let look_back = if between_crlf { offset - 1 } else { offset };
    let start = bytes[..look_back]
        .iter()
        .rposition(is_eol)
        .map_or(0, |eol| eol + 1);
    match bytes[start..].iter().position(is_eol) {
        Some(rel) => {
            let content_end = start + rel;
            TextLine {
                start,
                content_end,
                next: content_end + line_ending_len(content, content_end),
            }
        }
        None => TextLine {
            start,
            content_end: bytes.len(),
            next: bytes.len(),
        },
    }
}

/// 1-based line and column at a byte offset.
pub fn line_col(content: &str, offset: usize) -> (usize, usize) {
    let offset = floor_char_boundary(content, offset.min(content.len()));
    let span = line_span_at(content, offset);
    let line = 1 + count_line_endings(&content.as_bytes()[..span.start]);
    let end = offset.min(span.content_end);
    let col = content[span.start..end].chars().count() + 1;
    (line, col)
}

/// A byte offset and what a count reached there: the 1-based line for
/// [`line_col_near`] (always at a line start), the UTF-16 offset for the
/// `*_utf16_near` functions. Lookups near the caret pass the last anchor
/// back in and count only the bytes in between, not the whole prefix.
/// Spare room for a buffer of `len` that has to grow by `extra`, or `None`
/// to leave it to the standard doubling.
///
/// Doubling a big note's buffers on its first edit would set aside as much
/// memory again as the note takes, most of it never used.
pub fn lean_growth(len: usize, extra: usize) -> Option<usize> {
    const BIG: usize = 1024 * 1024;
    let needed = len.checked_add(extra)?;
    (needed >= BIG).then(|| extra + needed / 16)
}

/// `String::replace_range`, growing a big note's buffer by [`lean_growth`].
pub fn replace_range_lean(content: &mut String, range: Range<usize>, text: &str) {
    let extra = text.len().saturating_sub(range.len());
    if extra > content.capacity() - content.len() {
        if let Some(room) = lean_growth(content.len(), extra) {
            content.reserve_exact(room);
        }
    }
    content.replace_range(range, text);
}

/// Words in `text[range]`, given `known`: another range of the same text and
/// the words in it. When one end is the same, only the text between the two
/// other ends is counted, so dragging out or extending a selection costs what
/// it moved by and not its whole length.
pub fn count_words_from(
    text: &str,
    range: Range<usize>,
    known: Option<(&Range<usize>, usize)>,
) -> usize {
    let count = |range: Range<usize>| {
        text.get(range)
            .map_or(0, |text| text.split_whitespace().count())
    };
    let from_known = known.and_then(|(old, words)| {
        // The end that moved, as the shorter and the longer range have it.
        let (near, far) = if old.start == range.start {
            (old.end.min(range.end), old.end.max(range.end))
        } else if old.end == range.end {
            (old.start.min(range.start), old.start.max(range.start))
        } else {
            return None;
        };
        if old.is_empty() || range.is_empty() || far - near >= range.len() {
            return None;
        }
        let moved = text.get(near..far)?;
        let grew = range.len() > old.len();
        // The word across the end that the shorter range had, if any, is
        // counted once in the longer range but in both of its parts.
        let seam = if old.start == range.start { near } else { far };
        let is_word = |ch: Option<char>| ch.is_some_and(|ch| !ch.is_whitespace());
        let split = !moved.is_empty()
            && is_word(text[..seam].chars().next_back())
            && is_word(text[seam..].chars().next());
        let moved = moved.split_whitespace().count();
        if grew {
            (words + moved).checked_sub(usize::from(split))
        } else {
            (words + usize::from(split)).checked_sub(moved)
        }
    });
    from_known.unwrap_or_else(|| count(range))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CountAnchor {
    pub byte: usize,
    pub count: usize,
}

/// [`line_col`], counting lines from `anchor` when given. Returns the anchor
/// for the next lookup: the start of the offset's line.
pub fn line_col_near(
    content: &str,
    offset: usize,
    anchor: Option<CountAnchor>,
) -> ((usize, usize), CountAnchor) {
    let offset = floor_char_boundary(content, offset.min(content.len()));
    let span = line_span_at(content, offset);
    let bytes = content.as_bytes();
    // Both ends are line starts, never between a CR and its LF, so the
    // endings counted between them are exactly the lines between them.
    let line = match anchor.filter(|a| a.byte <= bytes.len()) {
        Some(a) if a.byte <= span.start => a.count + count_line_endings(&bytes[a.byte..span.start]),
        Some(a) => a.count - count_line_endings(&bytes[span.start..a.byte]),
        None => 1 + count_line_endings(&bytes[..span.start]),
    };
    let end = offset.min(span.content_end);
    let col = content[span.start..end].chars().count() + 1;
    (
        (line, col),
        CountAnchor {
            byte: span.start,
            count: line,
        },
    )
}

fn utf16_len(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.chars().map(char::len_utf16).sum()
    }
}

/// [`offset_to_utf16`], counting from `anchor` when given.
pub fn offset_to_utf16_near(
    content: &str,
    offset: usize,
    anchor: Option<CountAnchor>,
) -> (usize, CountAnchor) {
    let offset = floor_char_boundary(content, offset.min(content.len()));
    let utf16 = match anchor.filter(|a| a.byte <= content.len()) {
        Some(a) if a.byte <= offset => a.count + utf16_len(&content[a.byte..offset]),
        Some(a) => a.count - utf16_len(&content[offset..a.byte]),
        None => utf16_len(&content[..offset]),
    };
    let next = CountAnchor {
        byte: offset,
        count: utf16,
    };
    (utf16, next)
}

/// [`offset_from_utf16`], counting from `anchor` when given: the first char
/// boundary whose UTF-16 offset is at least `utf16_offset`.
pub fn offset_from_utf16_near(
    content: &str,
    utf16_offset: usize,
    anchor: Option<CountAnchor>,
) -> (usize, CountAnchor) {
    let a = anchor
        .filter(|a| a.byte <= content.len())
        .unwrap_or(CountAnchor { byte: 0, count: 0 });
    let (mut byte, mut count) = (a.byte, a.count);
    if count < utf16_offset {
        for ch in content[byte..].chars() {
            if count >= utf16_offset {
                break;
            }
            count += ch.len_utf16();
            byte += ch.len_utf8();
        }
    } else {
        // Step back while the previous boundary still reaches the target.
        while let Some(ch) = content[..byte].chars().next_back() {
            let before = count - ch.len_utf16();
            if before < utf16_offset {
                break;
            }
            byte -= ch.len_utf8();
            count = before;
        }
    }
    (byte, CountAnchor { byte, count })
}

/// Line endings in `bytes`: each LF, and each CR not followed by an LF (a
/// CRLF counts once). Runs on every caret move in raw tabs, so it uses
/// memchr rather than a byte-by-byte walk.
pub fn count_line_endings(bytes: &[u8]) -> usize {
    memchr::memchr2_iter(b'\n', b'\r', bytes)
        .filter(|&at| bytes[at] == b'\n' || bytes.get(at + 1) != Some(&b'\n'))
        .count()
}

pub fn line_start(content: &str, line_1: usize) -> usize {
    if line_1 <= 1 {
        return 0;
    }
    let mut line = 1usize;
    let mut index = 0usize;
    let bytes = content.as_bytes();
    while let Some(rel) = memchr::memchr2(b'\n', b'\r', &bytes[index..]) {
        let at = index + rel;
        let crlf = bytes[at] == b'\r' && bytes.get(at + 1) == Some(&b'\n');
        index = at + 1 + usize::from(crlf);
        line += 1;
        if line == line_1 {
            return index;
        }
    }
    content.len()
}

pub fn line_end(content: &str, offset: usize) -> usize {
    let offset = floor_char_boundary(content, offset.min(content.len()));
    line_span_at(content, offset).content_end
}

pub fn home_offset(content: &str, offset: usize) -> usize {
    let offset = floor_char_boundary(content, offset.min(content.len()));
    line_span_at(content, offset).start
}

fn char_class(ch: char) -> u8 {
    if ch.is_alphanumeric() || ch == '_' {
        0
    } else if ch.is_whitespace() {
        1
    } else {
        2
    }
}

/// Byte range of the word, whitespace run, or punctuation run containing `offset`.
pub fn word_extent(content: &str, offset: usize) -> Range<usize> {
    if content.is_empty() {
        return 0..0;
    }
    let mut offset = floor_char_boundary(content, offset.min(content.len()));
    if offset >= content.len() {
        offset = previous_grapheme(content, content.len());
    }
    let Some(ch) = content[offset..].chars().next() else {
        return offset..offset;
    };
    let kind = char_class(ch);
    let start = content[..offset]
        .char_indices()
        .rev()
        .find(|(_, candidate)| char_class(*candidate) != kind)
        .map(|(index, candidate)| index + candidate.len_utf8())
        .unwrap_or(0);
    let rel = content[offset..]
        .char_indices()
        .find(|(_, candidate)| char_class(*candidate) != kind)
        .map(|(index, _)| index)
        .unwrap_or(content.len() - offset);
    start..offset + rel
}

/// Find the offset of the previous word boundary to the left of `offset`.
pub fn word_left(content: &str, offset: usize) -> usize {
    if offset == 0 || content.is_empty() {
        return 0;
    }
    let offset = floor_char_boundary(content, offset.min(content.len()));
    let mut iter = content[..offset].char_indices().rev().peekable();

    while let Some(&(_, ch)) = iter.peek() {
        if ch.is_whitespace() {
            iter.next();
        } else {
            break;
        }
    }

    let Some(&(first_idx, first_ch)) = iter.peek() else {
        return 0;
    };

    let target_class = char_class(first_ch);
    let mut result_offset = first_idx;

    while let Some(&(idx, ch)) = iter.peek() {
        if char_class(ch) == target_class {
            result_offset = idx;
            iter.next();
        } else {
            break;
        }
    }

    result_offset
}

/// Find the offset of the next word boundary to the right of `offset`.
pub fn word_right(content: &str, offset: usize) -> usize {
    let len = content.len();
    if offset >= len || content.is_empty() {
        return len;
    }
    let offset = floor_char_boundary(content, offset.min(len));
    let mut iter = content[offset..].char_indices().peekable();

    while let Some(&(_, ch)) = iter.peek() {
        if ch.is_whitespace() {
            iter.next();
        } else {
            break;
        }
    }

    let Some(&(_, first_ch)) = iter.peek() else {
        return len;
    };

    let target_class = char_class(first_ch);
    let mut result_offset = len;

    while let Some(&(idx, ch)) = iter.peek() {
        if char_class(ch) == target_class {
            iter.next();
            result_offset = offset + idx + ch.len_utf8();
        } else {
            break;
        }
    }

    result_offset
}

/// Byte range of the logical line containing `offset`, including its line ending.
pub fn line_extent(content: &str, offset: usize) -> Range<usize> {
    let offset = floor_char_boundary(content, offset.min(content.len()));
    let span = line_span_at(content, offset);
    span.start..span.next
}

pub fn offset_at_line_col(content: &str, line_1: usize, col_1: usize) -> usize {
    let start = line_start(content, line_1);
    if start >= content.len() {
        return content.len();
    }
    let end = line_end(content, start);
    for (seen, (index, _)) in (1usize..).zip(content[start..end].char_indices()) {
        if seen == col_1 {
            return start + index;
        }
    }
    end
}

pub fn move_vertical_collapsed(content: &str, caret: &mut Caret, delta: i32, extend: bool) {
    let cursor = caret.cursor().min(content.len());
    let (line, col) = line_col(content, cursor);
    let prefer = caret.preferred_col.unwrap_or(col);
    let target_line = if delta < 0 {
        line.saturating_sub(1).max(1)
    } else {
        line + 1
    };
    let offset =
        snap_off_ending_interior(content, offset_at_line_col(content, target_line, prefer));
    if extend {
        caret.select_to(offset);
    } else if !caret.range.is_empty() && delta < 0 {
        caret.move_to(caret.range.start);
    } else if !caret.range.is_empty() {
        caret.move_to(caret.range.end);
    } else {
        caret.range = offset..offset;
        caret.reversed = false;
    }
    caret.preferred_col = Some(prefer);
}

/// Replacement text for a formatting command applied to `selected`.
/// `at_line_starts[i]` is true when line `i` of the selection begins at a source line start.
pub fn format_replacement(cmd: &str, selected: &str, at_line_starts: &[bool]) -> Option<String> {
    let empty = selected.is_empty();
    let text = match cmd {
        "bold" => wrap_inline(selected, "**", "**", "bold text"),
        "italic" => wrap_inline(selected, "*", "*", "italic text"),
        "underline" => wrap_inline(selected, "<u>", "</u>", "underlined"),
        "strike" => wrap_inline(selected, "~~", "~~", "strikethrough"),
        "highlight" => wrap_inline(selected, "==", "==", "highlighted"),
        "code" => wrap_inline(selected, "`", "`", "code"),
        "h1" => heading(selected, "#"),
        "h2" => heading(selected, "##"),
        "h3" => heading(selected, "###"),
        "h4" => heading(selected, "####"),
        "h5" => heading(selected, "#####"),
        "h6" => heading(selected, "######"),
        "ul" => list_block(selected, "- ", "- Item"),
        "ol" => list_block(selected, "1. ", "1. First"),
        "checklist" => list_block(selected, "- [ ] ", "- [ ] Task"),
        "quote" => list_block(selected, "> ", "> Quote"),
        "codeblock" => {
            if empty {
                "```\ncode\n```".to_string()
            } else {
                format!("```\n{selected}\n```")
            }
        }
        "hr" => {
            if empty {
                "***".to_string()
            } else {
                format!("{selected}\n***")
            }
        }
        "link" => {
            if empty {
                "[link](https://)".to_string()
            } else {
                format!("[{selected}](https://)")
            }
        }
        "table" => {
            let table = "| Column | Column |\n| :--- | :--- |\n|  |  |";
            if empty {
                table.to_string()
            } else {
                format!("{selected}\n{table}")
            }
        }
        "clear" => {
            if empty {
                return None;
            }
            clear_fragment(selected, at_line_starts)
        }
        _ => return None,
    };
    Some(text)
}

fn wrap_inline(selected: &str, prefix: &str, suffix: &str, placeholder: &str) -> String {
    if selected.is_empty() {
        format!("{prefix}{placeholder}{suffix}")
    } else {
        format!("{prefix}{selected}{suffix}")
    }
}

fn heading(selected: &str, marks: &str) -> String {
    if selected.is_empty() {
        format!("{marks} Heading")
    } else {
        selected
            .split_inclusive('\n')
            .map(|line| {
                let (body, nl) = split_nl(line);
                format!("{marks} {body}{nl}")
            })
            .collect()
    }
}

fn list_block(selected: &str, marker: &str, placeholder: &str) -> String {
    if selected.is_empty() {
        placeholder.to_string()
    } else {
        selected
            .split_inclusive('\n')
            .map(|line| {
                let (body, nl) = split_nl(line);
                if body.is_empty() {
                    format!("{body}{nl}")
                } else {
                    format!("{marker}{body}{nl}")
                }
            })
            .collect()
    }
}

fn split_nl(line: &str) -> (&str, &str) {
    if let Some(body) = line.strip_suffix('\n') {
        (body, "\n")
    } else {
        (line, "")
    }
}

/// Byte length of a markdown list marker, including its padding and task prefix.
pub fn list_marker_len(line: &str) -> usize {
    if let Some(item) = scan_list_marker(line) {
        item.prefix_end()
    } else {
        line.len() - line.trim_start().len()
    }
}

fn strip_inline_marks(text: &str) -> String {
    text.replace("**", "")
        .replace("<u>", "")
        .replace("</u>", "")
        .replace("~~", "")
        .replace("==", "")
        .replace(['`', '*'], "")
}

fn clear_fragment(selected: &str, at_line_starts: &[bool]) -> String {
    let mut out = String::new();
    for (index, line) in selected.split_inclusive('\n').enumerate() {
        let (body, nl) = split_nl(line);
        let at_start = at_line_starts.get(index).copied().unwrap_or(false);
        if at_start {
            let keep = list_marker_len(body).min(body.len());
            out.push_str(&body[..keep]);
            out.push_str(&strip_inline_marks(&body[keep..]));
        } else {
            out.push_str(&strip_inline_marks(body));
        }
        out.push_str(nl);
    }
    out
}

/// Which lines of `selected` (a slice of `content` starting at `start`) begin a source line.
pub fn line_start_flags(content: &str, start: usize, selected: &str) -> Vec<bool> {
    selected
        .split_inclusive('\n')
        .enumerate()
        .map(|(index, _)| {
            if index == 0 {
                start == 0 || content.as_bytes().get(start.wrapping_sub(1)) == Some(&b'\n')
            } else {
                true
            }
        })
        .collect()
}

pub fn find_matches(content: &str, term: &str, match_case: bool) -> Vec<Range<usize>> {
    if term.is_empty() {
        return Vec::new();
    }
    if match_case {
        let finder = memchr::memmem::Finder::new(term.as_bytes());
        let bytes = content.as_bytes();
        let mut hits = Vec::new();
        let mut from = 0usize;
        while let Some(rel) = finder.find(&bytes[from..]) {
            let start = from + rel;
            let end = start + term.len();
            hits.push(start..end);
            from = end;
        }
        return hits;
    }

    find_matches_lowered(content, &term.to_lowercase())
}

/// Case-insensitive search for `needle`, which the caller has already
/// lowercased, so a loop over many lines folds the term once.
pub fn find_matches_lowered(content: &str, needle: &str) -> Vec<Range<usize>> {
    if needle.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    let mut start = 0usize;
    let first_ch = needle.chars().next().unwrap();
    if first_ch.is_ascii() {
        let nb = needle.as_bytes();
        let needle_ascii = nb.is_ascii();
        let lower = first_ch as u8;
        let upper = lower.to_ascii_uppercase();
        // Only two non-ASCII Unicode scalar values lowercase to a sequence
        // starting with an ASCII byte: U+0130 ('İ' -> "i\u{307}", lead 0xC4)
        // and U+212A ('K' -> "k", lead 0xE2). UTF-8 lead bytes (>= 0xC0) and
        // ASCII bytes (< 0x80) can never appear mid-character, so `pos` is
        // always a valid char boundary.
        let extra_lead = match lower {
            b'i' => Some(0xC4u8),
            b'k' => Some(0xE2u8),
            _ => None,
        };
        let bytes = content.as_bytes();
        while start < bytes.len() {
            let rel = match extra_lead {
                Some(lead) => memchr::memchr3(lower, upper, lead, &bytes[start..]),
                None if lower == upper => memchr::memchr(lower, &bytes[start..]),
                None => memchr::memchr2(lower, upper, &bytes[start..]),
            };
            let Some(rel) = rel else {
                break;
            };
            let pos = start + rel;
            if needle_ascii && bytes[pos] < 0x80 {
                let end = pos + nb.len();
                if end <= bytes.len() {
                    let mut saw_non_ascii = false;
                    let mut mismatch = false;
                    for (&b, &n) in bytes[pos + 1..end].iter().zip(&nb[1..]) {
                        if b >= 0x80 {
                            saw_non_ascii = true;
                            break;
                        }
                        if b.to_ascii_lowercase() != n {
                            mismatch = true;
                            break;
                        }
                    }
                    if !saw_non_ascii {
                        if !mismatch {
                            hits.push(pos..end);
                            start = end;
                        } else {
                            start = pos + 1;
                        }
                        continue;
                    }
                } else if bytes[pos + 1..].is_ascii() {
                    break;
                }
            }
            let rest = &content[pos..];
            if let Some(len) = caseless_match_len(rest, needle) {
                hits.push(pos..pos + len);
                start = pos + len;
            } else if bytes[pos] < 0x80 {
                start = pos + 1;
            } else {
                start = pos + rest.chars().next().map_or(1, char::len_utf8);
            }
        }
        return hits;
    }

    if needle.chars().all(is_caseless_exact_char) {
        let finder = memchr::memmem::Finder::new(needle.as_bytes());
        let bytes = content.as_bytes();
        while start < bytes.len() {
            let Some(rel) = finder.find(&bytes[start..]) else {
                break;
            };
            let pos = start + rel;
            hits.push(pos..pos + needle.len());
            start = pos + needle.len();
        }
        return hits;
    }

    let bytes = content.as_bytes();
    while start < bytes.len() {
        start += skip_ascii_bytes(&bytes[start..]);
        if start >= bytes.len() {
            break;
        }
        let rest = &content[start..];
        if let Some(len) = caseless_match_len(rest, needle) {
            hits.push(start..start + len);
            start += len;
        } else {
            start += rest.chars().next().map_or(1, char::len_utf8);
        }
    }
    hits
}

/// True when no distinct Unicode scalar value contains `c` in its
/// `to_lowercase()` expansion. `U+0307` (`İ` → `i\u{307}`) is the sole scalar
/// with invariant `to_uppercase`/`to_lowercase` that another scalar lowercases
/// into (verified exhaustively in tests).
#[inline]
fn is_caseless_exact_char(c: char) -> bool {
    if c == '\u{0307}' {
        return false;
    }
    let mut up = c.to_uppercase();
    if up.next() != Some(c) || up.next().is_some() {
        return false;
    }
    let mut lo = c.to_lowercase();
    lo.next() == Some(c) && lo.next().is_none()
}

/// Number of leading ASCII bytes (`< 0x80`) in `bytes`, scanning 8 bytes at a
/// time so searches for non-ASCII cased needles fly past ASCII text.
#[inline]
fn skip_ascii_bytes(bytes: &[u8]) -> usize {
    let mut i = 0;
    while i + 8 <= bytes.len() {
        let word = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
        if (word & 0x8080_8080_8080_8080) != 0 {
            break;
        }
        i += 8;
    }
    while i < bytes.len() && bytes[i] < 0x80 {
        i += 1;
    }
    i
}

/// First match of a term at or after a byte position, one at a time, so a
/// caller can stop scanning as soon as it has what it needs.
pub(super) struct Matcher {
    term: String,
    needle: String,
    match_case: bool,
    finder: Option<memchr::memmem::Finder<'static>>,
    first_is_ascii: bool,
    needle_ascii: bool,
    first_lower: u8,
    first_upper: u8,
    extra_lead: Option<u8>,
}

impl Matcher {
    pub(super) fn new(term: &str, match_case: bool) -> Option<Self> {
        let needle = if match_case {
            String::new()
        } else {
            term.to_lowercase()
        };
        if term.is_empty() || (!match_case && needle.is_empty()) {
            return None;
        }
        let caseless_exact = !match_case && needle.chars().all(is_caseless_exact_char);
        let finder = if match_case {
            Some(memchr::memmem::Finder::new(term.as_bytes()).into_owned())
        } else if caseless_exact {
            Some(memchr::memmem::Finder::new(needle.as_bytes()).into_owned())
        } else {
            None
        };
        let first_ch = needle.chars().next();
        let first_is_ascii = first_ch.is_some_and(|c| c.is_ascii());
        let first_lower = if first_is_ascii {
            first_ch.unwrap() as u8
        } else {
            0
        };
        let first_upper = first_lower.to_ascii_uppercase();
        let extra_lead = if first_is_ascii {
            match first_lower {
                b'i' => Some(0xC4u8),
                b'k' => Some(0xE2u8),
                _ => None,
            }
        } else {
            None
        };
        let needle_ascii = !match_case && needle.is_ascii();
        Some(Self {
            term: term.to_string(),
            needle,
            match_case,
            finder,
            first_is_ascii,
            needle_ascii,
            first_lower,
            first_upper,
            extra_lead,
        })
    }

    pub(super) fn has_newline(&self) -> bool {
        if self.match_case {
            self.term.contains('\n')
        } else {
            self.needle.contains('\n')
        }
    }

    /// The longest source text one match can span, in bytes. A caseless
    /// match can be longer than the needle: Kelvin `K` is 3 bytes and
    /// lowercases to a 1-byte `k`.
    fn max_len(&self) -> usize {
        if self.match_case {
            self.term.len()
        } else {
            self.needle.len() * 3 + 4
        }
    }

    pub(super) fn next(&self, content: &str, from: usize) -> Option<Range<usize>> {
        if let Some(finder) = &self.finder {
            let bytes = content.as_bytes().get(from..)?;
            let rel = finder.find(bytes)?;
            let start = from + rel;
            let len = if self.match_case {
                self.term.len()
            } else {
                self.needle.len()
            };
            return Some(start..start + len);
        }
        let bytes = content.as_bytes();
        let mut start = from;
        if self.first_is_ascii {
            let nb = self.needle.as_bytes();
            while start < bytes.len() {
                let rel = match self.extra_lead {
                    Some(lead) => {
                        memchr::memchr3(self.first_lower, self.first_upper, lead, &bytes[start..])
                    }
                    None if self.first_lower == self.first_upper => {
                        memchr::memchr(self.first_lower, &bytes[start..])
                    }
                    None => memchr::memchr2(self.first_lower, self.first_upper, &bytes[start..]),
                }?;
                let pos = start + rel;
                if self.needle_ascii && bytes[pos] < 0x80 {
                    let mut j = 1usize;
                    let mut saw_non_ascii = false;
                    let mut mismatch = false;
                    while j < nb.len() {
                        let Some(&b) = bytes.get(pos + j) else {
                            mismatch = true;
                            break;
                        };
                        if b >= 0x80 {
                            saw_non_ascii = true;
                            break;
                        }
                        if b.to_ascii_lowercase() != nb[j] {
                            mismatch = true;
                            break;
                        }
                        j += 1;
                    }
                    if !saw_non_ascii {
                        if !mismatch {
                            return Some(pos..pos + nb.len());
                        }
                        start = pos + 1;
                        continue;
                    }
                }
                let rest = &content[pos..];
                if let Some(len) = caseless_match_len(rest, &self.needle) {
                    return Some(pos..pos + len);
                }
                start = if bytes[pos] < 0x80 {
                    pos + 1
                } else {
                    pos + rest.chars().next().map_or(1, char::len_utf8)
                };
            }
            return None;
        }
        while start < bytes.len() {
            start += skip_ascii_bytes(&bytes[start..]);
            if start >= bytes.len() {
                break;
            }
            let rest = &content[start..];
            if let Some(len) = caseless_match_len(rest, &self.needle) {
                return Some(start..start + len);
            }
            start += rest.chars().next().map_or(1, char::len_utf8);
        }
        None
    }
}

/// The matches of `term` in `content` after one edit, given the matches
/// before it. `edited` is the replaced range in the old text and `new_len`
/// the length of the text that replaced it. Equal to a fresh
/// [`find_matches`], but only the neighbourhood of the edit is searched.
///
/// Matching is greedy and non-overlapping, so an edit can re-pair the hits
/// after it (`aa` in `aaaa` shifts by one inserted `a`). The scan therefore
/// runs forward until a new hit lands exactly on a shifted old one: from
/// there the greedy state, and every later hit, is the same as before.
pub fn update_matches(
    old: &[Range<usize>],
    content: &str,
    term: &str,
    match_case: bool,
    edited: Range<usize>,
    new_len: usize,
) -> Vec<Range<usize>> {
    let Some(matcher) = Matcher::new(term, match_case) else {
        return Vec::new();
    };
    let (start, old_end) = (edited.start, edited.end);
    let new_end = start + new_len;
    // Hits wholly before the edit are untouched; those overlapping it are
    // gone; those wholly after it are candidates for resync.
    let kept = old.partition_point(|hit| hit.end <= start);
    let suffix_from = old.partition_point(|hit| hit.start < old_end);
    let suffix = &old[suffix_from.max(kept)..];
    let shift = |at: usize| (at + new_len).wrapping_sub(edited.len());
    let mut out: Vec<Range<usize>> = old[..kept].to_vec();
    // No match can begin before the last kept hit's end, and none can begin
    // so early that it would have ended before the edit (it would be kept).
    let floor = out.last().map_or(0, |hit| hit.end);
    let from = floor.max(floor_char_boundary(
        content,
        start.saturating_sub(matcher.max_len()),
    ));
    let max_old_end = old[kept..suffix_from.max(kept)]
        .last()
        .map_or(old_end, |h| h.end.max(old_end));
    let resync_boundary = shift(max_old_end);
    let mut scan_limit = resync_boundary
        .saturating_add(matcher.max_len())
        .min(content.len());
    while scan_limit < content.len() && !content.is_char_boundary(scan_limit) {
        scan_limit += 1;
    }
    let window = &content[..scan_limit];
    let mut pos = from;
    while pos < resync_boundary {
        let Some(hit) = matcher.next(window, pos) else {
            break;
        };
        if hit.start >= resync_boundary {
            break;
        }
        pos = hit.end;
        out.push(hit);
    }
    if suffix.is_empty() {
        return out;
    }
    if pos <= shift(suffix[0].start) {
        out.extend(suffix.iter().map(|o| shift(o.start)..shift(o.end)));
        return out;
    }
    while let Some(hit) = matcher.next(content, pos) {
        if hit.start >= new_end {
            // Old coordinates of this hit, if it is one of the old ones.
            let old_start = hit.start.wrapping_add(edited.len()).wrapping_sub(new_len);
            if let Ok(ix) = suffix.binary_search_by(|o| o.start.cmp(&old_start)) {
                if shift(suffix[ix].end) == hit.end {
                    out.push(hit);
                    out.extend(
                        suffix[ix + 1..]
                            .iter()
                            .map(|o| shift(o.start)..shift(o.end)),
                    );
                    return out;
                }
            }
        }
        pos = hit.end;
        out.push(hit);
    }
    out
}

/// Byte length of the shortest start of `text` whose lowercase is `needle`,
/// without allocating. The match ends when the needle is used up at a
/// character boundary, so a character that lowercases to two (`İ` → `i̇`)
/// can match, and a needle never matches half of one.
fn caseless_match_len(text: &str, needle: &str) -> Option<usize> {
    if needle.is_ascii() {
        let tb = text.as_bytes();
        let nb = needle.as_bytes();
        let mut i = 0usize;
        let mut saw_non_ascii = false;
        while i < nb.len() {
            let &b = tb.get(i)?;
            if b >= 0x80 {
                saw_non_ascii = true;
                break;
            }
            if b.to_ascii_lowercase() != nb[i] {
                return None;
            }
            i += 1;
        }
        if !saw_non_ascii {
            return Some(nb.len());
        }
    }
    let mut want = needle.chars().peekable();
    for (index, ch) in text.char_indices() {
        if want.peek().is_none() {
            return Some(index);
        }
        if ch == '\u{03A3}' {
            // Capital sigma lowercases by context (final sigma), which only
            // str::to_lowercase knows. Compare the shortest window from the
            // match start that lowercases to at least the needle's length.
            let mut end = index;
            for (at, c) in text[index..].char_indices() {
                end = index + at + c.len_utf8();
                if text[..end].to_lowercase().len() >= needle.len() {
                    break;
                }
            }
            return (text[..end].to_lowercase() == needle).then_some(end);
        }
        for lower in ch.to_lowercase() {
            if want.next() != Some(lower) {
                return None;
            }
        }
    }
    want.peek().is_none().then_some(text.len())
}

/// Index of the next hit at or after `cursor`. Wraps to the first hit.
/// When `cursor` is exactly at `hits[current].start`, the search starts after that hit
/// so Find Next does not stick on the current match.
pub fn find_next(hits: &[Range<usize>], cursor: usize, current: Option<usize>) -> Option<usize> {
    if hits.is_empty() {
        return None;
    }
    let scan_from = match current {
        Some(index) if hits.get(index).is_some_and(|hit| hit.start == cursor) => index + 1,
        _ => 0,
    };
    // Hits are sorted and disjoint, so binary-search the first at/after the cursor.
    let from = scan_from.min(hits.len());
    let rel = hits[from..].partition_point(|hit| hit.start < cursor);
    if from + rel < hits.len() {
        return Some(from + rel);
    }
    Some(0)
}

/// Previous hit that ends before `cursor`.
///
/// Find leaves the caret at the end of the current match, so a search from
/// that caret (`hit.end`) must not select the match it is sitting on. When
/// `current` is that match, it is excluded even if the caller passes the
/// selection start.
pub fn find_prev(hits: &[Range<usize>], cursor: usize, current: Option<usize>) -> Option<usize> {
    if hits.is_empty() {
        return None;
    }
    let scan_end = match current {
        Some(index)
            if hits
                .get(index)
                .is_some_and(|hit| cursor >= hit.start && cursor <= hit.end) =>
        {
            index
        }
        _ => hits.len(),
    };
    hits[..scan_end]
        .partition_point(|hit| hit.end < cursor)
        .checked_sub(1)
        .or(Some(hits.len() - 1))
}

pub fn replace_all(
    content: &str,
    term: &str,
    replacement: &str,
    match_case: bool,
) -> Option<String> {
    let hits = find_matches(content, term, match_case);
    if hits.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(content.len());
    let mut last = 0usize;
    for hit in hits {
        out.push_str(&content[last..hit.start]);
        out.push_str(replacement);
        last = hit.end;
    }
    out.push_str(&content[last..]);
    if out == content {
        None
    } else {
        Some(out)
    }
}

#[cfg(test)]
pub fn offset_to_utf16(content: &str, offset: usize) -> usize {
    let offset = floor_char_boundary(content, offset.min(content.len()));
    content[..offset].chars().map(|ch| ch.len_utf16()).sum()
}

pub fn offset_from_utf16(content: &str, utf16_offset: usize) -> usize {
    let mut utf16_count = 0usize;
    for (index, ch) in content.char_indices() {
        if utf16_count >= utf16_offset {
            return index;
        }
        utf16_count += ch.len_utf16();
    }
    content.len()
}

#[cfg(test)]
pub fn range_to_utf16(content: &str, range: &Range<usize>) -> Range<usize> {
    let start = floor_char_boundary(content, range.start.min(content.len()));
    let end = floor_char_boundary(content, range.end.min(content.len()));
    let start_u16: usize = content[..start].chars().map(char::len_utf16).sum();
    if end == start {
        return start_u16..start_u16;
    }
    if end > start {
        let delta: usize = content[start..end].chars().map(char::len_utf16).sum();
        return start_u16..(start_u16 + delta);
    }
    let end_u16: usize = content[..end].chars().map(char::len_utf16).sum();
    start_u16..end_u16
}

pub fn range_from_utf16(content: &str, range: &Range<usize>) -> Range<usize> {
    if range.end < range.start {
        return offset_from_utf16(content, range.start)..offset_from_utf16(content, range.end);
    }
    let mut utf16_count = 0usize;
    let mut start_byte = None;
    for (index, ch) in content.char_indices() {
        if start_byte.is_none() && utf16_count >= range.start {
            start_byte = Some(index);
            if range.end == range.start {
                return index..index;
            }
        }
        if utf16_count >= range.end {
            return start_byte.unwrap_or(index)..index;
        }
        utf16_count += ch.len_utf16();
    }
    let start_byte = start_byte.unwrap_or(content.len());
    start_byte..content.len()
}

/// Compact visual row for Raw mode (`12 B`, `Copy`): stores byte range and
/// 0-based logical line index so `prepaint` can materialize only visible rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawRow {
    pub start: u32,
    pub end: u32,
    pub line_index: u32,
}

impl RawRow {
    #[inline]
    pub fn byte_start(self) -> usize {
        self.start as usize
    }

    #[inline]
    pub fn byte_end(self) -> usize {
        self.end as usize
    }
}

/// Visual rows as `(byte_start, byte_end)` exclusive of the line ending (`\r\n`, `\n`, or `\r`).
/// `wrap_cols == usize::MAX` keeps one row per logical line.
#[cfg(test)]
pub fn visual_rows(content: &str, wrap_cols: usize) -> Vec<(usize, usize)> {
    visual_rows_tabbed(content, wrap_cols, 0)
}

/// Like `visual_rows`, but a `\t` counts as the columns up to the next
/// `tab_width` stop (measured from the row start). `tab_width` 0 counts a tab as one column.
#[cfg(test)]
pub fn visual_rows_tabbed(
    content: &str,
    wrap_cols: usize,
    tab_width: usize,
) -> Vec<(usize, usize)> {
    visual_rows_measured(content, wrap_cols, tab_width, &CharWidths::uniform())
}

/// Like `visual_rows_tabbed`, but `wrap_cols` is a width budget in the units
/// of `widths`, so narrow letters pack more to a row than wide ones.
#[cfg(test)]
pub fn visual_rows_measured(
    content: &str,
    wrap_cols: usize,
    tab_width: usize,
    widths: &CharWidths,
) -> Vec<(usize, usize)> {
    let mut rows = Vec::new();
    let bytes = content.as_bytes();
    let mut line_start = 0usize;
    while let Some(rel) = memchr::memchr2(b'\n', b'\r', &bytes[line_start..]) {
        let line_end = line_start + rel;
        push_wrapped(
            &mut rows, content, line_start, line_end, wrap_cols, tab_width, widths,
        );
        line_start = if bytes[line_end] == b'\r' && bytes.get(line_end + 1) == Some(&b'\n') {
            line_end + 2
        } else {
            line_end + 1
        };
    }
    push_wrapped(
        &mut rows,
        content,
        line_start,
        content.len(),
        wrap_cols,
        tab_width,
        widths,
    );
    if rows.is_empty() {
        rows.push((0, 0));
    }
    rows
}

/// Start of the line holding the byte at `at` (CRLF counts as one ending).
pub(crate) fn line_start_at(content: &str, at: usize) -> usize {
    let bytes = content.as_bytes();
    let mut at = at.min(bytes.len());
    if at < bytes.len() && bytes[at] == b'\n' && at > 0 && bytes[at - 1] == b'\r' {
        at -= 1;
    }
    memchr::memrchr2(b'\n', b'\r', &bytes[..at]).map_or(0, |i| i + 1)
}

/// `rows` (the rows of the text before an edit) brought up to date after
/// `old_range` of it was replaced by `new_len` bytes, giving the rows
/// `visual_rows_measured(content, ..)` would. Only the lines around the edit
/// are wrapped again; rows before it are kept and rows after it just shift.
/// `None` when the old rows don't line up with the edit (the caller then
/// rebuilds them all).
#[cfg(test)]
pub fn patch_visual_rows_measured(
    rows: &mut Vec<(usize, usize)>,
    content: &str,
    old_range: Range<usize>,
    new_len: usize,
    wrap_cols: usize,
    tab_width: usize,
    widths: &CharWidths,
) -> Option<()> {
    let bytes = content.as_bytes();
    let delta = new_len as isize - (old_range.end - old_range.start) as isize;
    let edit_end = old_range.start + new_len;
    if edit_end > bytes.len() || old_range.start > old_range.end {
        return None;
    }
    // Start two lines back: the edit can change how the line before it ends
    // (a CR followed by an inserted LF).
    let first = match old_range.start {
        0 => 0,
        at => match line_start_at(content, at - 1) {
            0 => 0,
            line => line_start_at(content, line - 1),
        },
    };
    let keep = rows.partition_point(|row| row.0 < first);

    let mut fresh = Vec::new();
    let mut line_start = first;
    let resume = loop {
        match memchr::memchr2(b'\n', b'\r', &bytes[line_start..]) {
            Some(rel) => {
                let line_end = line_start + rel;
                push_wrapped(
                    &mut fresh, content, line_start, line_end, wrap_cols, tab_width, widths,
                );
                line_start = if bytes[line_end] == b'\r' && bytes.get(line_end + 1) == Some(&b'\n')
                {
                    line_end + 2
                } else {
                    line_end + 1
                };
                if line_start >= edit_end {
                    break Some(line_start);
                }
            }
            None => {
                push_wrapped(
                    &mut fresh,
                    content,
                    line_start,
                    bytes.len(),
                    wrap_cols,
                    tab_width,
                    widths,
                );
                break None;
            }
        }
    };

    let resume_old = match resume {
        None => rows.len(),
        Some(at) => {
            let old_at = usize::try_from(at as isize - delta).ok()?;
            let index = rows.partition_point(|row| row.0 < old_at);
            // It must be the start of a line, not of a wrapped row inside
            // one: rows of a wrapped line touch, lines are a line ending apart.
            let starts_line = index > 0 && rows[index - 1].1 < old_at;
            if rows.get(index)?.0 != old_at || index < keep || !starts_line {
                return None;
            }
            index
        }
    };
    let tail = keep + fresh.len();
    rows.splice(keep..resume_old, fresh);
    for row in &mut rows[tail..] {
        row.0 = (row.0 as isize + delta) as usize;
        row.1 = (row.1 as isize + delta) as usize;
    }
    if rows.is_empty() {
        rows.push((0, 0));
    }
    Some(())
}

/// Compact [`RawRow`] equivalent of [`visual_rows_measured`].
#[cfg(test)]
pub fn raw_rows_measured(
    content: &str,
    wrap_cols: usize,
    tab_width: usize,
    widths: &CharWidths,
) -> Vec<RawRow> {
    let mut rows = Vec::new();
    let bytes = content.as_bytes();
    let mut line_start = 0usize;
    let mut line_index = 0u32;
    while let Some(rel) = memchr::memchr2(b'\n', b'\r', &bytes[line_start..]) {
        let line_end = line_start + rel;
        for_each_wrapped(
            content,
            line_start,
            line_end,
            wrap_cols,
            tab_width,
            widths,
            |(s, e)| {
                rows.push(RawRow {
                    start: saturating_u32(s),
                    end: saturating_u32(e),
                    line_index,
                });
            },
        );
        line_index += 1;
        line_start = if bytes[line_end] == b'\r' && bytes.get(line_end + 1) == Some(&b'\n') {
            line_end + 2
        } else {
            line_end + 1
        };
    }
    for_each_wrapped(
        content,
        line_start,
        content.len(),
        wrap_cols,
        tab_width,
        widths,
        |(s, e)| {
            rows.push(RawRow {
                start: saturating_u32(s),
                end: saturating_u32(e),
                line_index,
            });
        },
    );
    if rows.is_empty() {
        rows.push(RawRow {
            start: 0,
            end: 0,
            line_index: 0,
        });
    }
    rows
}

/// Incremental [`RawRow`] equivalent of [`patch_visual_rows_measured`].
#[cfg(test)]
pub fn patch_raw_rows_measured(
    rows: &mut Vec<RawRow>,
    content: &str,
    old_range: Range<usize>,
    new_len: usize,
    wrap_cols: usize,
    tab_width: usize,
    widths: &CharWidths,
) -> Option<()> {
    let bytes = content.as_bytes();
    let delta = new_len as isize - (old_range.end - old_range.start) as isize;
    let edit_end = old_range.start + new_len;
    if edit_end > bytes.len() || old_range.start > old_range.end {
        return None;
    }
    let first = match old_range.start {
        0 => 0,
        at => match line_start_at(content, at - 1) {
            0 => 0,
            line => line_start_at(content, line - 1),
        },
    };
    let keep = rows.partition_point(|row| row.byte_start() < first);
    let base_line = if keep == 0 {
        0u32
    } else if rows[keep - 1].byte_end() < first {
        rows[keep - 1].line_index + 1
    } else {
        rows[keep - 1].line_index
    };

    let mut fresh = Vec::new();
    let mut line_start = first;
    let mut line_index = base_line;
    let resume = loop {
        match memchr::memchr2(b'\n', b'\r', &bytes[line_start..]) {
            Some(rel) => {
                let line_end = line_start + rel;
                for_each_wrapped(
                    content,
                    line_start,
                    line_end,
                    wrap_cols,
                    tab_width,
                    widths,
                    |(s, e)| {
                        fresh.push(RawRow {
                            start: saturating_u32(s),
                            end: saturating_u32(e),
                            line_index,
                        });
                    },
                );
                line_index += 1;
                line_start = if bytes[line_end] == b'\r' && bytes.get(line_end + 1) == Some(&b'\n')
                {
                    line_end + 2
                } else {
                    line_end + 1
                };
                if line_start >= edit_end {
                    break Some(line_start);
                }
            }
            None => {
                for_each_wrapped(
                    content,
                    line_start,
                    bytes.len(),
                    wrap_cols,
                    tab_width,
                    widths,
                    |(s, e)| {
                        fresh.push(RawRow {
                            start: saturating_u32(s),
                            end: saturating_u32(e),
                            line_index,
                        });
                    },
                );
                line_index += 1;
                break None;
            }
        }
    };

    let (resume_old, line_delta) = match resume {
        None => (rows.len(), 0isize),
        Some(at) => {
            let old_at = usize::try_from(at as isize - delta).ok()?;
            let index = rows.partition_point(|row| row.byte_start() < old_at);
            let starts_line = index > 0 && rows[index - 1].byte_end() < old_at;
            if rows.get(index)?.byte_start() != old_at || index < keep || !starts_line {
                return None;
            }
            let ld = line_index as isize - rows[index].line_index as isize;
            (index, ld)
        }
    };
    let tail = keep + fresh.len();
    rows.splice(keep..resume_old, fresh);
    if delta != 0 || line_delta != 0 {
        for row in &mut rows[tail..] {
            row.start = saturating_u32((row.start as isize + delta) as usize);
            row.end = saturating_u32((row.end as isize + delta) as usize);
            row.line_index = (row.line_index as isize + line_delta) as u32;
        }
    }
    if rows.is_empty() {
        rows.push(RawRow {
            start: 0,
            end: 0,
            line_index: 0,
        });
    }
    Some(())
}

/// Logical lines grouped per checkpoint in [`RawRowIndex`].
const RAW_BLOCK_LINES: usize = 64;

/// Most visual rows in one [`RawRowIndex`] block. A wrapped line longer than
/// this gets checkpoints inside it, so drawing row `n` of a huge one-line
/// file starts near `n` instead of at the line's first byte.
const RAW_BLOCK_ROWS: usize = 256;

/// Start of one chunk of rows in Raw mode (`16 B`, `Copy`): at most
/// [`RAW_BLOCK_LINES`] lines and about [`RAW_BLOCK_ROWS`] rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RawBlock {
    byte_start: u32,
    row_start: u32,
    /// The logical line holding `byte_start`.
    line_start: u32,
    /// `byte_start` is a wrapped row inside line `line_start`, not its start.
    mid_line: bool,
}

const _: () = assert!(std::mem::size_of::<RawBlock>() == 16);

/// Chunked visual-row index for Raw mode (~16 B per 64 logical lines or 256
/// rows instead of 12 B per visual row — ~99% smaller on large notes and ~64x
/// faster to shift on incremental edits). Visible rows are materialized
/// zero-alloc on demand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRowIndex {
    blocks: Vec<RawBlock>,
    total_rows: usize,
    total_lines: usize,
    wrap_cols: usize,
    tab_width: usize,
    content_len: usize,
}

/// Places [`RawBlock`]s while a range is scanned row by row.
struct RawBlockBuilder {
    blocks: Vec<RawBlock>,
    open: bool,
    lines: usize,
    rows: usize,
}

impl RawBlockBuilder {
    fn new() -> Self {
        Self {
            blocks: Vec::new(),
            open: false,
            lines: 0,
            rows: 0,
        }
    }

    fn push(&mut self, at: usize, row: usize, line: u32, mid_line: bool) {
        self.blocks.push(RawBlock {
            byte_start: saturating_u32(at),
            row_start: saturating_u32(row),
            line_start: line,
            mid_line,
        });
        self.open = true;
        self.lines = 0;
        self.rows = 0;
    }

    /// Add the line `pos..line_end` (`line`, first row `*row`), advancing `*row`.
    #[allow(clippy::too_many_arguments)]
    fn line(
        &mut self,
        content: &str,
        pos: usize,
        line_end: usize,
        row: &mut usize,
        line: u32,
        wrap_cols: usize,
        tab_width: usize,
        widths: &CharWidths,
    ) {
        if !self.open || self.lines >= RAW_BLOCK_LINES || self.rows >= RAW_BLOCK_ROWS {
            self.push(pos, *row, line, false);
        }
        self.lines += 1;
        let no_wrap = wrap_cols == 0 || wrap_cols == usize::MAX;
        if no_wrap || fits_one_row(content, pos, line_end, wrap_cols, tab_width, widths) {
            *row += 1;
            self.rows += 1;
            return;
        }
        for_each_wrapped(
            content,
            pos,
            line_end,
            wrap_cols,
            tab_width,
            widths,
            |(s, _)| {
                if s != pos && self.rows >= RAW_BLOCK_ROWS {
                    self.push(s, *row, line, true);
                    self.lines = 1;
                }
                *row += 1;
                self.rows += 1;
            },
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_raw_blocks_range(
    content: &str,
    start: usize,
    end: usize,
    mut row: usize,
    mut line: u32,
    wrap_cols: usize,
    tab_width: usize,
    widths: &CharWidths,
    to_eof: bool,
) -> Option<(Vec<RawBlock>, usize, u32)> {
    let bytes = content.as_bytes();
    let mut builder = RawBlockBuilder::new();
    let mut pos = start;

    while pos < end {
        let Some(rel) = memchr::memchr2(b'\n', b'\r', &bytes[pos..end]) else {
            break;
        };
        let line_end = pos + rel;
        builder.line(
            content, pos, line_end, &mut row, line, wrap_cols, tab_width, widths,
        );
        line += 1;
        pos = if bytes[line_end] == b'\r' && line_end + 1 < end && bytes[line_end + 1] == b'\n' {
            line_end + 2
        } else {
            line_end + 1
        };
    }

    if to_eof {
        builder.line(
            content, pos, end, &mut row, line, wrap_cols, tab_width, widths,
        );
        line += 1;
    } else if pos != end {
        return None;
    }

    Some((builder.blocks, row, line))
}

/// Bytes [`wrapped_rows_from`] reads ahead of the rows it has emitted.
const WRAP_WINDOW: usize = 16 * 1024;

/// The visual rows of the logical line holding `pos`, from `pos` (a row
/// start) on, passed to `emit(start, end)` until it returns `false`.
///
/// Wrapping a row never looks past that row's break, so rows can be found in
/// windows of [`WRAP_WINDOW`] bytes: every row of a window except its last is
/// exact, and the last is redone in the next window. Stopping early on a
/// megabyte-long line then costs the rows emitted, not the whole line.
///
/// Returns the line's end once its last row was emitted, `None` if `emit`
/// stopped first.
fn wrapped_rows_from(
    content: &str,
    mut pos: usize,
    wrap_cols: usize,
    tab_width: usize,
    widths: &CharWidths,
    emit: &mut impl FnMut(usize, usize) -> bool,
) -> Option<usize> {
    let bytes = content.as_bytes();
    if wrap_cols == 0 || wrap_cols == usize::MAX {
        let line_end =
            memchr::memchr2(b'\n', b'\r', &bytes[pos..]).map_or(bytes.len(), |rel| pos + rel);
        return emit(pos, line_end).then_some(line_end);
    }
    let mut window = WRAP_WINDOW;
    loop {
        let limit = pos.saturating_add(window).min(bytes.len());
        let found = memchr::memchr2(b'\n', b'\r', &bytes[pos..limit]).map(|rel| pos + rel);
        let line_end = found.or((limit == bytes.len()).then_some(limit));
        let mut go = true;
        if let Some(line_end) = line_end {
            for_each_wrapped(
                content,
                pos,
                line_end,
                wrap_cols,
                tab_width,
                widths,
                |(s, e)| {
                    if go {
                        go = emit(s, e);
                    }
                },
            );
            return go.then_some(line_end);
        }
        let win_end = floor_char_boundary(content, limit);
        let mut pending: Option<usize> = None;
        let mut prev: Option<(usize, usize)> = None;
        for_each_wrapped(content, pos, win_end, wrap_cols, tab_width, widths, |row| {
            if !go {
                return;
            }
            if let Some((s, e)) = prev.replace(row) {
                go = emit(s, e);
            }
            pending = Some(row.0);
        });
        if !go {
            return None;
        }
        // The window's last row may be cut short by the window: redo it.
        match pending {
            Some(start) if start > pos => {
                pos = start;
                window = WRAP_WINDOW;
            }
            _ => window = window.saturating_mul(2),
        }
    }
}

/// Less text than this per thread is scanned faster than a thread starts.
const RAW_BUILD_BYTES_PER_THREAD: usize = 512 * 1024;

/// `content` cut into at most `parts` similar pieces, each but the last
/// ending right after a line ending (never between the two bytes of a CRLF).
/// The last piece ends at the end of `content` and may be empty.
fn split_at_line_starts(content: &str, parts: usize) -> Vec<Range<usize>> {
    let bytes = content.as_bytes();
    let step = (bytes.len() / parts.max(1)).max(1);
    let mut pieces = Vec::with_capacity(parts.max(1));
    let mut start = 0usize;
    while pieces.len() + 1 < parts {
        let from = start + step;
        let Some(rel) = bytes
            .get(from..)
            .and_then(|rest| memchr::memchr2(b'\n', b'\r', rest))
        else {
            break;
        };
        let at = from + rel;
        let crlf = bytes[at] == b'\r' && bytes.get(at + 1) == Some(&b'\n');
        let end = at + 1 + usize::from(crlf);
        if end == bytes.len() {
            break;
        }
        pieces.push(start..end);
        start = end;
    }
    pieces.push(start..bytes.len());
    pieces
}

impl RawRowIndex {
    pub fn build(content: &str, wrap_cols: usize, tab_width: usize, widths: &CharWidths) -> Self {
        let threads = crate::parallel::threads_for(content.len(), RAW_BUILD_BYTES_PER_THREAD);
        // A few parts per thread, so one full of short lines doesn't hold up
        // the others.
        let parts = if threads < 2 { 1 } else { threads * 4 };
        Self::build_in_parts(content, wrap_cols, tab_width, widths, threads, parts)
    }

    /// [`Self::build`], with `content` split at line starts into up to
    /// `parts` pieces that are scanned on their own and joined.
    fn build_in_parts(
        content: &str,
        wrap_cols: usize,
        tab_width: usize,
        widths: &CharWidths,
        threads: usize,
        parts: usize,
    ) -> Self {
        let scanned =
            crate::parallel::map_ordered(split_at_line_starts(content, parts), threads, |part| {
                let to_eof = part.end == content.len();
                scan_raw_blocks_range(
                    content, part.start, part.end, 0, 0, wrap_cols, tab_width, widths, to_eof,
                )
                .expect("a part ends at a line start or at EOF")
            });
        let mut blocks = Vec::with_capacity(scanned.iter().map(|(b, ..)| b.len()).sum());
        let mut total_rows = 0usize;
        let mut total_lines = 0u32;
        for (part, rows, lines) in scanned {
            blocks.extend(part.into_iter().map(|block| RawBlock {
                row_start: saturating_u32(block.row_start as usize + total_rows),
                line_start: block.line_start + total_lines,
                ..block
            }));
            total_rows += rows;
            total_lines += lines;
        }
        Self {
            blocks,
            total_rows: total_rows.max(1),
            total_lines: (total_lines as usize).max(1),
            wrap_cols,
            tab_width,
            content_len: content.len(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.total_rows
    }

    #[cfg(test)]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.total_rows == 0
    }

    /// Byte bounds of block `block_ix` in `content`, or `None` when `content`
    /// cannot be the text this index was built for. Callers match the index
    /// to its tab and revision; this is the last guard, so a mismatch that
    /// slips through gives approximate rows instead of slicing inside a
    /// multi-byte char.
    fn block_bounds(&self, block_ix: usize, content: &str) -> Option<(usize, usize)> {
        let is_line_start =
            |at: usize| at == 0 || matches!(content.as_bytes().get(at - 1), Some(b'\n' | b'\r'));
        let blk = self.blocks[block_ix];
        let start = blk.byte_start as usize;
        let (end, end_ok) = match self.blocks.get(block_ix + 1) {
            Some(next) => {
                let end = next.byte_start as usize;
                (end, next.mid_line || is_line_start(end))
            }
            None => (content.len(), true),
        };
        (start <= end
            && content.is_char_boundary(start)
            && content.is_char_boundary(end)
            && (blk.mid_line || is_line_start(start))
            && end_ok)
            .then_some((start, end))
    }

    /// Stream every [`RawRow`] inside block `block_ix` to `f(row_ix, raw_row, at_line_start)`.
    /// Stops early if `f` returns `false`. Returns `false`, without calling
    /// `f`, when `content` does not fit the block (see [`Self::block_bounds`]).
    fn for_each_row_in_block(
        &self,
        block_ix: usize,
        content: &str,
        widths: &CharWidths,
        mut f: impl FnMut(usize, RawRow, bool) -> bool,
    ) -> bool {
        let Some((start, end)) = self.block_bounds(block_ix, content) else {
            return false;
        };
        let blk = self.blocks[block_ix];
        let is_last = block_ix + 1 == self.blocks.len();
        let bytes = content.as_bytes();
        let mut pos = start;
        let mut row_ix = blk.row_start as usize;
        let mut line_index = blk.line_start;
        let mut at_line_start = !blk.mid_line;

        // The last block runs to EOF, where an empty final line still has a row.
        while pos < end || (is_last && pos == end) {
            let mut stopped = false;
            let mut first = at_line_start;
            let line_end = wrapped_rows_from(
                content,
                pos,
                self.wrap_cols,
                self.tab_width,
                widths,
                &mut |s, e| {
                    // The next block starts inside this line: its rows are not ours.
                    if s >= end && !is_last {
                        return false;
                    }
                    let keep = f(
                        row_ix,
                        RawRow {
                            start: saturating_u32(s),
                            end: saturating_u32(e),
                            line_index,
                        },
                        first,
                    );
                    row_ix += 1;
                    first = false;
                    stopped = !keep;
                    keep
                },
            );
            let Some(line_end) = line_end else {
                return true;
            };
            if stopped || line_end >= bytes.len() {
                return true;
            }
            line_index += 1;
            at_line_start = true;
            pos = if bytes[line_end] == b'\r' && bytes.get(line_end + 1) == Some(&b'\n') {
                line_end + 2
            } else {
                line_end + 1
            };
        }
        true
    }

    /// Look up the [`RawRow`] at `row_ix` in O(log(blocks) + one block), zero heap allocations.
    /// Falls back to the nearest block start if `content` is omitted or is
    /// not the text this index was built for; that fallback is clamped to a
    /// char boundary of `content` when given, so callers can use it as an
    /// offset into it.
    pub fn row_at(
        &self,
        row_ix: usize,
        content: Option<&str>,
        widths: &CharWidths,
    ) -> Option<RawRow> {
        if row_ix >= self.total_rows || self.blocks.is_empty() {
            return None;
        }
        let b = self
            .blocks
            .partition_point(|blk| (blk.row_start as usize) <= row_ix)
            .saturating_sub(1);
        let fallback = || {
            let blk = self.blocks[b];
            let start = match content {
                Some(text) => saturating_u32(floor_char_boundary(text, blk.byte_start as usize)),
                None => blk.byte_start,
            };
            RawRow {
                start,
                end: start,
                line_index: blk.line_start,
            }
        };
        let Some(text) = content.filter(|t| t.len() == self.content_len) else {
            return Some(fallback());
        };
        let mut found = None;
        let fits = self.for_each_row_in_block(b, text, widths, |ix, row, _| {
            if ix == row_ix {
                found = Some(row);
                false
            } else {
                ix < row_ix
            }
        });
        // A row the block should hold but doesn't means `content` is not the
        // text the index was built for: stay near it rather than give up.
        if !fits || found.is_none() {
            return Some(fallback());
        }
        found
    }

    /// Index of the last visual row with `byte_start() <= offset`
    /// (identical to `raw_rows.partition_point(|r| r.byte_start() <= offset).saturating_sub(1)`).
    pub fn row_index_for_offset(
        &self,
        offset: usize,
        content: Option<&str>,
        widths: &CharWidths,
    ) -> usize {
        if self.blocks.is_empty() {
            return 0;
        }
        let b = self
            .blocks
            .partition_point(|blk| (blk.byte_start as usize) <= offset)
            .saturating_sub(1);
        let Some(text) = content.filter(|t| t.len() == self.content_len) else {
            return self.blocks[b].row_start as usize;
        };
        let mut best = self.blocks[b].row_start as usize;
        self.for_each_row_in_block(b, text, widths, |row_ix, row, _| {
            if row.byte_start() <= offset {
                best = row_ix;
                true
            } else {
                false
            }
        });
        best
    }

    /// Iterate all visual rows with indices in `range`, calling
    /// `f(row_ix, raw_row, at_line_start)` zero-alloc in row order.
    pub fn for_each_row_in_range(
        &self,
        range: Range<usize>,
        content: &str,
        widths: &CharWidths,
        mut f: impl FnMut(usize, RawRow, bool),
    ) {
        let end_row = range.end.min(self.total_rows);
        if range.start >= end_row || self.blocks.is_empty() || content.len() != self.content_len {
            return;
        }
        let mut b = self
            .blocks
            .partition_point(|blk| (blk.row_start as usize) <= range.start)
            .saturating_sub(1);
        while b < self.blocks.len() && (self.blocks[b].row_start as usize) < end_row {
            let fits =
                self.for_each_row_in_block(b, content, widths, |row_ix, row, at_line_start| {
                    if row_ix >= end_row {
                        return false;
                    }
                    if row_ix >= range.start {
                        f(row_ix, row, at_line_start);
                    }
                    true
                });
            if !fits {
                return;
            }
            b += 1;
        }
    }

    /// A rescan can split a block a few rows before the retained tail. Join
    /// the two blocks if they fit, so repeated edits don't leave a checkpoint
    /// for every inserted line.
    fn merge_blocks_at(&mut self, index: usize) {
        if index == 0 || index >= self.blocks.len() {
            return;
        }
        let before = self.blocks[index - 1];
        let after = self.blocks[index];
        // Keep the first line-start checkpoint after a long wrapped line.
        if before.mid_line && !after.mid_line {
            return;
        }
        let (end_line, end_row) =
            self.blocks
                .get(index + 1)
                .map_or((self.total_lines, self.total_rows), |end| {
                    (
                        end.line_start as usize + usize::from(end.mid_line),
                        end.row_start as usize,
                    )
                });
        if end_line - before.line_start as usize <= RAW_BLOCK_LINES
            && end_row - before.row_start as usize <= RAW_BLOCK_ROWS
        {
            self.blocks.remove(index);
        }
    }

    /// Incrementally patch this index after `old_range` was replaced with `new_len`
    /// bytes in `content`. Returns `None` if a full rebuild is required.
    pub fn patch(
        &mut self,
        content: &str,
        old_range: Range<usize>,
        new_len: usize,
        widths: &CharWidths,
    ) -> Option<()> {
        let bytes = content.as_bytes();
        let edit_end = old_range.start + new_len;
        if edit_end > bytes.len() || old_range.start > old_range.end || self.blocks.is_empty() {
            return None;
        }
        let delta = new_len as isize - (old_range.end - old_range.start) as isize;
        let expected_len = usize::try_from(self.content_len as isize + delta).ok()?;
        if expected_len != bytes.len() {
            return None;
        }

        let safe_start = match old_range.start {
            0 => 0,
            at => match line_start_at(content, at - 1) {
                0 => 0,
                line => line_start_at(content, line - 1),
            },
        };
        let mut first_blk = self
            .blocks
            .partition_point(|blk| (blk.byte_start as usize) <= safe_start)
            .saturating_sub(1);
        // Rescan from a line start: a checkpoint inside a line can't be resumed.
        while first_blk > 0 && self.blocks[first_blk].mid_line {
            first_blk -= 1;
        }
        let re_start = self.blocks[first_blk].byte_start as usize;
        let base_row = self.blocks[first_blk].row_start as usize;
        let base_line = self.blocks[first_blk].line_start;

        // Pick the first old block strictly after `old_range.end + 1` so both
        // bytes of any preceding `\r\n` line ending were untouched by the edit.
        let mut end_blk = self
            .blocks
            .partition_point(|blk| (blk.byte_start as usize) <= old_range.end.saturating_add(1));
        // Resume at a line start too; the rescan rebuilds checkpoints inside lines.
        while end_blk < self.blocks.len() && self.blocks[end_blk].mid_line {
            end_blk += 1;
        }

        if end_blk < self.blocks.len() {
            let old_resume = self.blocks[end_blk].byte_start as usize;
            let new_resume = usize::try_from(old_resume as isize + delta).ok()?;
            if new_resume <= re_start || new_resume > bytes.len() {
                return None;
            }
            if !matches!(bytes[new_resume - 1], b'\n' | b'\r') {
                return None;
            }
            let (fresh, next_row, next_line) = scan_raw_blocks_range(
                content,
                re_start,
                new_resume,
                base_row,
                base_line,
                self.wrap_cols,
                self.tab_width,
                widths,
                false,
            )?;
            let row_delta = next_row as isize - self.blocks[end_blk].row_start as isize;
            let line_delta = next_line as isize - self.blocks[end_blk].line_start as isize;
            let tail = first_blk + fresh.len();
            self.blocks.splice(first_blk..end_blk, fresh);
            if delta != 0 || row_delta != 0 || line_delta != 0 {
                for blk in &mut self.blocks[tail..] {
                    blk.byte_start = saturating_u32((blk.byte_start as isize + delta) as usize);
                    blk.row_start = saturating_u32((blk.row_start as isize + row_delta) as usize);
                    blk.line_start = (blk.line_start as isize + line_delta) as u32;
                }
            }
            self.total_rows = ((self.total_rows as isize + row_delta) as usize).max(1);
            self.total_lines = ((self.total_lines as isize + line_delta) as usize).max(1);
            self.merge_blocks_at(tail);
        } else {
            let (fresh, next_row, next_line) = scan_raw_blocks_range(
                content,
                re_start,
                bytes.len(),
                base_row,
                base_line,
                self.wrap_cols,
                self.tab_width,
                widths,
                true,
            )?;
            self.blocks.splice(first_blk.., fresh);
            self.total_rows = next_row.max(1);
            self.total_lines = (next_line as usize).max(1);
        }
        self.merge_blocks_at(first_blk);
        self.content_len = bytes.len();
        Some(())
    }
}

/// Number of rows `visual_rows` would return, without building the list for
/// content that fits on one row (the common case).
#[cfg(test)]
pub fn visual_row_count_tabbed(content: &str, wrap_cols: usize, tab_width: usize) -> usize {
    visual_row_count_measured(content, wrap_cols, tab_width, &CharWidths::uniform())
}

#[inline]
fn count_wrapped_line(
    content: &str,
    start: usize,
    end: usize,
    wrap_cols: usize,
    tab_width: usize,
    widths: &CharWidths,
) -> usize {
    count_wrapped(content, start, end, wrap_cols, tab_width, widths)
}

#[cfg(test)]
pub fn visual_row_count_measured(
    content: &str,
    wrap_cols: usize,
    tab_width: usize,
    widths: &CharWidths,
) -> usize {
    if wrap_cols == 0 || wrap_cols == usize::MAX {
        return count_line_endings(content.as_bytes()) + 1;
    }
    let mut count = 0usize;
    let bytes = content.as_bytes();
    let mut line_start = 0usize;
    while let Some(rel) = memchr::memchr2(b'\n', b'\r', &bytes[line_start..]) {
        let line_end = line_start + rel;
        count += count_wrapped_line(content, line_start, line_end, wrap_cols, tab_width, widths);
        line_start = if bytes[line_end] == b'\r' && bytes.get(line_end + 1) == Some(&b'\n') {
            line_end + 2
        } else {
            line_end + 1
        };
    }
    count += count_wrapped_line(
        content,
        line_start,
        content.len(),
        wrap_cols,
        tab_width,
        widths,
    );
    count
}

/// Number of wrapped rows for a single line guaranteed to contain no `\n`/`\r`.
#[inline]
pub fn visual_row_count_single_line_measured(
    line: &str,
    wrap_cols: usize,
    tab_width: usize,
    widths: &CharWidths,
) -> usize {
    if wrap_cols == 0 || wrap_cols == usize::MAX || line.is_empty() {
        return 1;
    }
    count_wrapped_line(line, 0, line.len(), wrap_cols, tab_width, widths).max(1)
}

/// Wrapped row spans for a single line (no `\n`/`\r`), returning `None` with
/// zero heap allocations when the line fits on a single row.
#[inline]
pub fn visual_rows_single_line_if_wrapped(
    line: &str,
    wrap_cols: usize,
    tab_width: usize,
    widths: &CharWidths,
) -> Option<Vec<(usize, usize)>> {
    if wrap_cols == 0
        || wrap_cols == usize::MAX
        || line.is_empty()
        || fits_one_row(line, 0, line.len(), wrap_cols, tab_width, widths)
    {
        return None;
    }
    let mut first: Option<(usize, usize)> = None;
    let mut rows: Option<Vec<(usize, usize)>> = None;
    for_each_wrapped(line, 0, line.len(), wrap_cols, tab_width, widths, |row| {
        if let Some(vec) = rows.as_mut() {
            vec.push(row);
        } else if let Some(prev) = first {
            let mut vec = Vec::with_capacity(4);
            vec.push(prev);
            vec.push(row);
            rows = Some(vec);
        } else {
            first = Some(row);
        }
    });
    rows
}

/// A line of `n` bytes has at most `n` chars, each at most `widths.max` wide,
/// so it fits unless a tab widens it.
#[inline]
fn fits_one_row(
    content: &str,
    start: usize,
    end: usize,
    wrap_cols: usize,
    tab_width: usize,
    widths: &CharWidths,
) -> bool {
    let len = end - start;
    let slice = &content.as_bytes()[start..end];
    if len.saturating_mul(widths.max) <= wrap_cols {
        return tab_width == 0 || memchr::memchr(b'\t', slice).is_none();
    }
    len.saturating_mul(widths.ascii_max) <= wrap_cols
        && slice.is_ascii()
        && (tab_width == 0 || memchr::memchr(b'\t', slice).is_none())
}

/// Width of each char in the units of a wrap budget. `uniform` is one unit
/// per char (a column); a measured table holds the editor font's real widths.
#[derive(Clone, PartialEq, Debug)]
pub struct CharWidths {
    ascii: [u16; 128],
    other: u16,
    /// A typical Khmer letter, which is wider than a Latin one.
    khmer: u16,
    /// Width of the widest ASCII char, for the pure-ASCII one-row fast path.
    ascii_max: usize,
    /// Width of the widest char (including CJK/Khmer), for the general fast path.
    max: usize,
    /// Width of a `0`, the unit a tab stop is counted in.
    unit: usize,
}

impl Default for CharWidths {
    fn default() -> Self {
        Self::uniform()
    }
}

impl CharWidths {
    pub fn uniform() -> Self {
        Self::from_ascii([1; 128], 1, 1)
    }

    /// `ascii[c]` is the width of char `c`; `other` is a typical non-ASCII
    /// letter, and `unit` the width of a `0`. Widths are at least 1.
    pub fn from_ascii(mut ascii: [u16; 128], other: u16, unit: u16) -> Self {
        for w in ascii.iter_mut() {
            *w = (*w).max(1);
        }
        let other = other.max(1);
        let ascii_widest = ascii.iter().copied().max().unwrap_or(1);
        let widest = ascii_widest.max(other.saturating_mul(2));
        Self {
            ascii,
            other,
            khmer: other,
            ascii_max: usize::from(ascii_widest),
            max: usize::from(widest),
            unit: usize::from(unit.max(1)),
        }
    }

    /// Use `khmer` for the width of Khmer letters.
    pub fn with_khmer(mut self, khmer: u16) -> Self {
        self.khmer = khmer.max(1);
        self.max = self.max.max(usize::from(self.khmer));
        self
    }

    /// Width of `ch` when it follows `prev` in the text. A Khmer subscript
    /// consonant (the one after a coeng, U+17D2) is drawn under the letter
    /// before it, so it takes no room.
    pub fn width_after(&self, prev: Option<char>, ch: char) -> usize {
        if prev == Some('\u{17D2}') && matches!(ch as u32, 0x1780..=0x17A2) {
            return 0;
        }
        self.width(ch)
    }

    pub fn width(&self, ch: char) -> usize {
        if ch.is_ascii() {
            return usize::from(self.ascii[ch as usize]);
        }
        // Marks drawn on or under the letter before them take no room:
        // combining accents, Khmer above/below vowels, signs and the coeng,
        // zero-width characters and variation selectors.
        if matches!(
            ch as u32,
            0x0300..=0x036F
                | 0x17B4..=0x17B5
                | 0x17B7..=0x17BD
                | 0x17C6
                | 0x17C9..=0x17D3
                | 0x17DD
                | 0x200B..=0x200F
                | 0x20D0..=0x20FF
                | 0xFE00..=0xFE0F
        ) {
            return 0;
        }
        let wide = matches!(
            ch as u32,
            0x1100..=0x115F
                | 0x2E80..=0xA4CF
                | 0xAC00..=0xD7A3
                | 0xF900..=0xFAFF
                | 0xFE30..=0xFE6F
                | 0xFF00..=0xFF60
                | 0xFFE0..=0xFFE6
                | 0x1F300..=0x1FAFF
                | 0x20000..=0x3FFFD
        );
        if matches!(ch as u32, 0x1780..=0x17FF) {
            // Dependent vowels that sit beside a letter are narrower than one.
            let beside = matches!(ch as u32, 0x17B6 | 0x17BE..=0x17C5 | 0x17C7 | 0x17C8);
            return usize::from(if beside { self.khmer / 2 } else { self.khmer }.max(1));
        }
        usize::from(self.other) * if wide { 2 } else { 1 }
    }
}

/// The gap a drawn formula leaves in its line is made of these.
const FIGURE_SPACE: char = '\u{2007}';

/// Whether a row may break after `ch`: any whitespace but the no-break
/// spaces (U+00A0, U+2007, U+202F), as in Unicode line breaking.
fn is_break_space(ch: char) -> bool {
    ch.is_whitespace() && !matches!(ch, '\u{00A0}' | FIGURE_SPACE | '\u{202F}')
}

/// True when `ch` belongs to the cluster of `prev` and must stay on its row:
/// a Khmer vowel, sign or coeng, the letter after a coeng (a subscript), or a
/// combining mark.
fn joins_previous(prev: char, ch: char) -> bool {
    matches!(ch, '\u{17B6}'..='\u{17D3}' | '\u{17DD}' | '\u{0300}'..='\u{036F}')
        || prev == '\u{17D2}'
}

#[cfg(test)]
fn push_wrapped(
    rows: &mut Vec<(usize, usize)>,
    content: &str,
    start: usize,
    end: usize,
    wrap_cols: usize,
    tab_width: usize,
    widths: &CharWidths,
) {
    for_each_wrapped(content, start, end, wrap_cols, tab_width, widths, |row| {
        rows.push(row)
    });
}

/// Number of rows `push_wrapped` would produce, without building them.
fn count_wrapped(
    content: &str,
    start: usize,
    end: usize,
    wrap_cols: usize,
    tab_width: usize,
    widths: &CharWidths,
) -> usize {
    let mut count = 0usize;
    for_each_wrapped(content, start, end, wrap_cols, tab_width, widths, |_| {
        count += 1
    });
    count
}

/// Wraps `line`, all ASCII, with every char (a tab too) as wide as `widths`
/// says. Most of a row is certain to fit whatever its chars are, so only the
/// chars near its end are checked one by one.
fn wrap_ascii(
    line: &[u8],
    wrap_cols: usize,
    widths: &CharWidths,
    mut emit: impl FnMut((usize, usize)),
) {
    /// Fewer sure chars than this are not worth a division.
    const MIN_RUN: usize = 8;
    let width = |b: u8| usize::from(widths.ascii[(b & 0x7F) as usize]);
    let mut pos = 0usize;
    while pos < line.len() {
        // `col` never passes `wrap_cols` in here: a run holds only as many
        // chars as fit at the widest char's width.
        let mut col = 0usize;
        let mut i = pos;
        loop {
            let run = ((wrap_cols - col) / widths.ascii_max).min(line.len() - i);
            if run < MIN_RUN {
                break;
            }
            col += line[i..i + run].iter().map(|&b| width(b)).sum::<usize>();
            i += run;
        }
        while i < line.len() {
            let w = width(line[i]);
            // A row takes at least one char, however narrow the pane is.
            if col + w > wrap_cols && i > pos {
                break;
            }
            col += w;
            i += 1;
        }
        if i == line.len() {
            emit((pos, i));
            return;
        }
        // Break after the row's last space, or anywhere when it has none.
        let next = line[pos..i]
            .iter()
            .rposition(|&b| matches!(b, b' ' | b'\t'..=b'\r'))
            .map_or(i, |ws| pos + ws + 1);
        emit((pos, next));
        pos = next;
    }
}

/// Streams the wrapped rows of `content[start..end]` to `emit` using byte
/// positions only, so wrapping a long line allocates nothing.
fn for_each_wrapped(
    content: &str,
    start: usize,
    end: usize,
    wrap_cols: usize,
    tab_width: usize,
    widths: &CharWidths,
    mut emit: impl FnMut((usize, usize)),
) {
    if wrap_cols == 0
        || wrap_cols == usize::MAX
        || start >= end
        || fits_one_row(content, start, end, wrap_cols, tab_width, widths)
    {
        emit((start, end));
        return;
    }
    let bytes = content.as_bytes();
    // Fast path for ASCII lines: SIMD `is_ascii()` avoids per-byte high-bit
    // branches and lets LLVM drop array bounds checks on `ascii[(b & 0x7F)]`,
    // while power-of-two tab stops replace integer division with a bitmask.
    if bytes[start..end].is_ascii() {
        let line = &bytes[start..end];
        if tab_width == 0 || memchr::memchr(b'\t', line).is_none() {
            wrap_ascii(line, wrap_cols, widths, |(s, e)| {
                emit((start + s, start + e))
            });
            return;
        }
        let ascii = &widths.ascii;
        let stop = tab_width * widths.unit;
        let mut pos = start;
        if stop.is_power_of_two() {
            let mask = stop - 1;
            while pos < end {
                let mut col = 0usize;
                let mut i = pos;
                let mut last_ws_end = 0usize;
                while i < end {
                    let b = bytes[i];
                    let width = if b == b'\t' {
                        stop - (col & mask)
                    } else {
                        usize::from(ascii[(b & 0x7F) as usize])
                    };
                    if col + width > wrap_cols && i > pos {
                        break;
                    }
                    col += width;
                    i += 1;
                    if b <= b' ' && (b == b' ' || (b'\t'..=b'\r').contains(&b)) {
                        last_ws_end = i;
                    }
                }
                if i == end {
                    emit((pos, end));
                    return;
                }
                let next = if last_ws_end != 0 { last_ws_end } else { i };
                emit((pos, next));
                pos = next;
            }
        } else {
            while pos < end {
                let mut col = 0usize;
                let mut i = pos;
                let mut last_ws_end = 0usize;
                while i < end {
                    let b = bytes[i];
                    let width = if b == b'\t' {
                        stop - col % stop
                    } else {
                        usize::from(ascii[(b & 0x7F) as usize])
                    };
                    if col + width > wrap_cols && i > pos {
                        break;
                    }
                    col += width;
                    i += 1;
                    if b <= b' ' && (b == b' ' || (b'\t'..=b'\r').contains(&b)) {
                        last_ws_end = i;
                    }
                }
                if i == end {
                    emit((pos, end));
                    return;
                }
                let next = if last_ws_end != 0 { last_ws_end } else { i };
                emit((pos, next));
                pos = next;
            }
        }
        return;
    }
    let mut pos = start;
    while pos < end {
        let row_start = pos;
        // The furthest char that still fits in `wrap_cols` columns; a row
        // always takes at least one char.
        let mut col = 0usize;
        let mut max_next = pos;
        let mut prev: Option<char> = None;
        for ch in content[pos..end].chars() {
            let width = if tab_width > 0 && ch == '\t' {
                let stop = tab_width * widths.unit;
                stop - col % stop
            } else {
                widths.width_after(prev, ch)
            };
            if col + width > wrap_cols && max_next > pos {
                break;
            }
            col += width;
            max_next += ch.len_utf8();
            prev = Some(ch);
        }
        if max_next == end {
            emit((row_start, end));
            break;
        }

        // Look for a break opportunity (whitespace) between pos and max_next.
        let break_at = content[pos..max_next]
            .char_indices()
            .rev()
            .find(|&(_, ch)| is_break_space(ch))
            .map(|(off, ch)| pos + off + ch.len_utf8());

        let mut next = break_at.unwrap_or(max_next);
        // A run of figure spaces (the gap a drawn formula leaves) moves to the
        // next row whole, unless it starts this row and can't fit on any.
        if break_at.is_none() && next < end && content[next..].starts_with(FIGURE_SPACE) {
            let run_start = content[pos..next].trim_end_matches(FIGURE_SPACE).len() + pos;
            if run_start < next && run_start > pos {
                next = run_start;
            }
        }
        // Never split a letter from the vowel, sign or subscript that
        // belongs to it: back up to the start of its cluster, unless that
        // would leave the row empty.
        if break_at.is_none() {
            let first_len = content[pos..].chars().next().map_or(1, char::len_utf8);
            let mut at = next;
            while at > pos + first_len && at < end {
                let Some(before) = content[..at].chars().next_back() else {
                    break;
                };
                let Some(here) = content[at..].chars().next() else {
                    break;
                };
                if !joins_previous(before, here) {
                    break;
                }
                at -= before.len_utf8();
            }
            if at > pos {
                next = at;
            }
        }
        emit((row_start, next));
        pos = next;
    }
}

#[cfg(test)]
pub fn hud_should_hide(elapsed_ms: u64) -> bool {
    elapsed_ms >= TRANSIENT_TTL_MS
}

/// Minimum block height for a WYSIWYG list row, in CSS pixels.
/// The extra gap keeps the next bullet from painting over this one.
#[cfg(test)]
pub fn wysiwyg_list_row_height(font_px: f32) -> f32 {
    font_px * 1.65 + 8.0
}

#[cfg(test)]
mod tests {
    #[test]
    fn patched_visual_rows_match_a_full_rebuild() {
        let alphabet: Vec<&str> = vec![
            "a", "b", "c", "d", " ", " ", "\n", "\r", "\r\n", "\t", "é", "ក", "long", "word",
        ];
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |n: usize| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) as usize) % n.max(1)
        };
        let widths = CharWidths::uniform();
        let (mut patched_count, mut total) = (0usize, 0usize);
        for round in 0..400 {
            let wrap_cols = [4usize, 9, 30, usize::MAX][round % 4];
            let tab_width = [0usize, 4][round % 2];
            let mut text = String::new();
            for _ in 0..next(60) {
                text.push_str(alphabet[next(alphabet.len())]);
            }
            let mut rows = visual_rows_measured(&text, wrap_cols, tab_width, &widths);
            for _ in 0..40 {
                let bounds: Vec<usize> = (0..=text.len())
                    .filter(|&i| text.is_char_boundary(i))
                    .collect();
                let a = bounds[next(bounds.len())];
                let b = bounds[next(bounds.len())];
                let (start, end) = (a.min(b), a.max(b));
                let mut insert = String::new();
                for _ in 0..next(4) {
                    insert.push_str(alphabet[next(alphabet.len())]);
                }
                text.replace_range(start..end, &insert);
                total += 1;
                let mut candidate = rows.clone();
                if patch_visual_rows_measured(
                    &mut candidate,
                    &text,
                    start..end,
                    insert.len(),
                    wrap_cols,
                    tab_width,
                    &widths,
                )
                .is_some()
                {
                    patched_count += 1;
                    let full = visual_rows_measured(&text, wrap_cols, tab_width, &widths);
                    assert_eq!(
                        candidate, full,
                        "text {text:?} edit {start}..{end} -> {insert:?}"
                    );
                    rows = candidate;
                } else {
                    rows = visual_rows_measured(&text, wrap_cols, tab_width, &widths);
                }
            }
        }
        assert!(
            patched_count * 2 > total,
            "{patched_count}/{total} edits patched"
        );
    }

    #[test]
    fn patched_raw_rows_match_a_full_rebuild() {
        let alphabet: Vec<&str> = vec![
            "a", "b", "c", "d", " ", " ", "\n", "\r", "\r\n", "\t", "é", "ក", "long", "word",
        ];
        let mut state = 0x517C_C1B7_2722_0A95u64;
        let mut next = move |n: usize| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) as usize) % n.max(1)
        };
        let widths = CharWidths::uniform();
        let (mut patched_count, mut total) = (0usize, 0usize);
        for round in 0..100 {
            let wrap_cols = [4usize, 9, 30, usize::MAX][round % 4];
            let tab_width = [0usize, 4][round % 2];
            let mut text = String::new();
            for _ in 0..next(60) {
                text.push_str(alphabet[next(alphabet.len())]);
            }
            let mut rows = raw_rows_measured(&text, wrap_cols, tab_width, &widths);
            for _ in 0..25 {
                let bounds: Vec<usize> = (0..=text.len())
                    .filter(|&i| text.is_char_boundary(i))
                    .collect();
                let a = bounds[next(bounds.len())];
                let b = bounds[next(bounds.len())];
                let (start, end) = (a.min(b), a.max(b));
                let mut insert = String::new();
                for _ in 0..next(4) {
                    insert.push_str(alphabet[next(alphabet.len())]);
                }
                text.replace_range(start..end, &insert);
                total += 1;
                let mut candidate = rows.clone();
                if patch_raw_rows_measured(
                    &mut candidate,
                    &text,
                    start..end,
                    insert.len(),
                    wrap_cols,
                    tab_width,
                    &widths,
                )
                .is_some()
                {
                    patched_count += 1;
                    let full = raw_rows_measured(&text, wrap_cols, tab_width, &widths);
                    assert_eq!(
                        candidate, full,
                        "text {text:?} edit {start}..{end} -> {insert:?}"
                    );
                    rows = candidate;
                } else {
                    rows = raw_rows_measured(&text, wrap_cols, tab_width, &widths);
                }
            }
        }
        assert!(
            patched_count * 2 > total,
            "{patched_count}/{total} edits patched"
        );
    }

    #[test]
    fn words_counted_from_the_last_selection_match_a_full_count() {
        let mut state = 0x3E1E_C710_0000_0005u64;
        let mut next = move |n: usize| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) as usize) % n.max(1)
        };
        let mut reused = 0;
        for case in 0..400 {
            let text: String = (0..next(80))
                .map(|_| [" ", "\n", "a", "bc", "é", "\u{a0}", "\u{2003}", "ក"][next(8)])
                .collect();
            let bounds: Vec<usize> = (0..=text.len())
                .filter(|&i| text.is_char_boundary(i))
                .collect();
            let mut at = |from: usize| bounds[from + next(bounds.len() - from)];
            let start = at(0);
            let mut range = start..at(bounds.iter().position(|&b| b == start).unwrap());
            let mut words = text[range.clone()].split_whitespace().count();
            for step in 0..30 {
                // Move one end, as dragging and Shift+arrows do.
                let to = at(0);
                let new = if step % 2 == 0 {
                    range.start.min(to)..range.start.max(to)
                } else {
                    range.end.min(to)..range.end.max(to)
                };
                let got = count_words_from(&text, new.clone(), Some((&range, words)));
                let want = text[new.clone()].split_whitespace().count();
                assert_eq!(got, want, "case {case}: {range:?} to {new:?} of {text:?}");
                assert_eq!(count_words_from(&text, new.clone(), None), want);
                reused += usize::from(new.start == range.start || new.end == range.end);
                (range, words) = (new, want);
            }
        }
        assert!(reused > 1000);
    }

    #[test]
    fn a_big_buffer_grows_by_a_little_and_a_small_one_doubles() {
        let mut big = "x".repeat(4 * 1024 * 1024);
        big.shrink_to_fit();
        replace_range_lean(&mut big, 10..10, "one");
        assert_eq!(&big[9..14], "xonex");
        assert!(big.capacity() < 4 * 1024 * 1024 + 512 * 1024);
        // The room left takes many more edits before it grows again.
        let capacity = big.capacity();
        for _ in 0..1000 {
            replace_range_lean(&mut big, 10..10, "one");
        }
        assert_eq!(big.capacity(), capacity);

        let mut small = String::from("héllo");
        replace_range_lean(&mut small, 1..3, "e and more");
        assert_eq!(small, "he and morello");
        replace_range_lean(&mut small, 0..13, "");
        assert_eq!(small, "o");
        assert_eq!(lean_growth(10, 10), None);
    }

    #[test]
    fn ascii_wrap_matches_a_char_by_char_wrap() {
        // The plain way to do it: check every char, remember the last space.
        fn plain(line: &[u8], wrap_cols: usize, widths: &CharWidths) -> Vec<(usize, usize)> {
            let mut rows = Vec::new();
            let mut pos = 0;
            while pos < line.len() {
                let (mut col, mut i, mut after_space) = (0, pos, 0);
                while i < line.len() {
                    let w = widths.width(line[i] as char);
                    if col + w > wrap_cols && i > pos {
                        break;
                    }
                    col += w;
                    i += 1;
                    if (line[i - 1] as char).is_whitespace() {
                        after_space = i;
                    }
                }
                let next = match (i == line.len(), after_space) {
                    (true, _) | (_, 0) => i,
                    (_, space) => space,
                };
                rows.push((pos, next));
                pos = next;
            }
            rows
        }
        let mut state = 0x0A5C_11F0_1234_0001u64;
        let mut next = move |n: usize| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) as usize) % n.max(1)
        };
        for case in 0..3000 {
            let widest = [1, 2, 9, 120][next(4)];
            let mut ascii = [1u16; 128];
            for w in &mut ascii {
                *w = 1 + next(widest) as u16;
            }
            let widths = CharWidths::from_ascii(ascii, 10, 8);
            let spaces = [0, 3, 12][next(3)];
            let line: String = (0..next(400))
                .map(|_| match next(40) {
                    0 => ['\t', '\x0B', '\x0C', '\x01', '\x1F'][next(5)],
                    n if n <= spaces => ' ',
                    _ => (b'!' + next(94) as u8) as char,
                })
                .collect();
            for wrap_cols in [1, 7, 1 + next(200), 1 + next(3000)] {
                let mut rows = Vec::new();
                wrap_ascii(line.as_bytes(), wrap_cols, &widths, |row| rows.push(row));
                assert_eq!(
                    rows,
                    plain(line.as_bytes(), wrap_cols, &widths),
                    "case {case}: wrap {wrap_cols} of {line:?}"
                );
            }
        }
    }

    #[test]
    fn text_is_split_only_at_line_starts() {
        let mut state = 0x5B11_7000_0000_0007u64;
        let mut next = move |n: usize| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) as usize) % n.max(1)
        };
        for _ in 0..500 {
            let text: String = (0..next(60))
                .map(|_| ["\n", "\r", "\r\n", "a", "ក", "words here "][next(6)])
                .collect();
            for parts in [0, 1, 2, 3, 7, 200] {
                let pieces = split_at_line_starts(&text, parts);
                assert!(!pieces.is_empty() && pieces.len() <= parts.max(1));
                assert_eq!(pieces[0].start, 0);
                assert_eq!(pieces.last().unwrap().end, text.len());
                for pair in pieces.windows(2) {
                    assert_eq!(pair[0].end, pair[1].start);
                    let (before, after) = text.split_at(pair[0].end);
                    assert!(!pair[0].is_empty(), "{pieces:?} of {text:?}");
                    assert!(before.ends_with(['\n', '\r']));
                    assert!(!(before.ends_with('\r') && after.starts_with('\n')));
                }
            }
        }
    }

    #[test]
    fn raw_row_index_matches_full_raw_rows_across_random_edits() {
        let alphabet: Vec<&str> = vec![
            "a",
            "b",
            "c",
            " ",
            "\x0B",
            "\n",
            "\r",
            "\r\n",
            "\t",
            "é",
            "ក",
            "longword ",
        ];
        let mut state = 0xCAFE_BABE_1234_5678u64;
        let mut next = move |n: usize| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) as usize) % n.max(1)
        };
        let mut ascii = [8u16; 128];
        ascii[b'i' as usize] = 4;
        ascii[b'w' as usize] = 12;
        let widths = CharWidths::from_ascii(ascii, 10, 8);

        let verify = |idx: &RawRowIndex, text: &str, wrap_cols: usize, tab_width: usize| {
            let expected = raw_rows_measured(text, wrap_cols, tab_width, &widths);
            assert_eq!(idx.len(), expected.len());
            assert!(!idx.is_empty());
            let mut streamed = Vec::with_capacity(expected.len());
            idx.for_each_row_in_range(0..idx.len(), text, &widths, |row_ix, row, at_line_start| {
                assert_eq!(row_ix, streamed.len());
                let exp_at_start =
                    row_ix == 0 || expected[row_ix - 1].line_index != expected[row_ix].line_index;
                assert_eq!(at_line_start, exp_at_start, "at_line_start row {row_ix}");
                streamed.push(row);
            });
            assert_eq!(streamed, expected);
            // Spot-check row_at and row_index_for_offset at boundaries.
            for &r in &[0, expected.len() / 2, expected.len().saturating_sub(1)] {
                assert_eq!(idx.row_at(r, Some(text), &widths), Some(expected[r]));
            }
            assert_eq!(idx.row_at(expected.len(), Some(text), &widths), None);
            for off in [0, text.len() / 3, text.len() * 2 / 3, text.len()] {
                let exp_ix = expected
                    .partition_point(|r| r.byte_start() <= off)
                    .saturating_sub(1);
                assert_eq!(
                    idx.row_index_for_offset(off, Some(text), &widths),
                    exp_ix,
                    "offset {off} in len {}",
                    text.len()
                );
            }
        };

        // Multi-block document (> 200 lines so multiple 64-line RawBlocks exist).
        let (mut patched_count, mut total) = (0usize, 0usize);
        for round in 0..8 {
            let wrap_cols = [40usize, 80, 200, usize::MAX][round % 4];
            let tab_width = [0usize, 4][round % 2];
            let mut text = String::new();
            for line_i in 0..160 {
                text.push_str(&format!("line {line_i} "));
                for _ in 0..next(4) {
                    text.push_str(alphabet[next(alphabet.len())]);
                }
                text.push_str(if line_i % 5 == 0 { "\r\n" } else { "\n" });
            }
            // Scanned in parts, as a big note is, and then edited.
            for parts in [2, 5, 33] {
                let idx =
                    RawRowIndex::build_in_parts(&text, wrap_cols, tab_width, &widths, 3, parts);
                verify(&idx, &text, wrap_cols, tab_width);
            }
            let mut idx = if round % 3 == 0 {
                RawRowIndex::build_in_parts(&text, wrap_cols, tab_width, &widths, 2, 9)
            } else {
                RawRowIndex::build(&text, wrap_cols, tab_width, &widths)
            };
            verify(&idx, &text, wrap_cols, tab_width);
            for _ in 0..30 {
                let mut a = next(text.len() + 1);
                let mut b = next(text.len() + 1);
                while !text.is_char_boundary(a) {
                    a -= 1;
                }
                while !text.is_char_boundary(b) {
                    b -= 1;
                }
                let (start, end) = (a.min(b), a.max(b).min((a.min(b) + 40).min(text.len())));
                let mut end = end;
                while !text.is_char_boundary(end) {
                    end += 1;
                }
                let mut insert = String::new();
                for _ in 0..next(6) {
                    insert.push_str(alphabet[next(alphabet.len())]);
                }
                text.replace_range(start..end, &insert);
                total += 1;
                if idx
                    .patch(&text, start..end, insert.len(), &widths)
                    .is_some()
                {
                    patched_count += 1;
                } else {
                    idx = RawRowIndex::build(&text, wrap_cols, tab_width, &widths);
                }
                verify(&idx, &text, wrap_cols, tab_width);
            }
        }
        assert!(
            patched_count * 2 > total,
            "expected most edits to patch incrementally, got {patched_count}/{total}"
        );

        // Edge cases: empty document, delete-all, exact 64-line trailing newline.
        let mut edge = "\n".repeat(64);
        let mut idx = RawRowIndex::build(&edge, 80, 4, &widths);
        verify(&idx, &edge, 80, 4);
        edge.replace_range(0..edge.len(), "");
        if idx.patch(&edge, 0..64, 0, &widths).is_none() {
            idx = RawRowIndex::build(&edge, 80, 4, &widths);
        }
        verify(&idx, &edge, 80, 4);
    }

    #[test]
    fn raw_row_index_keeps_checkpoints_compact_after_repeated_line_inserts() {
        let widths = CharWidths::uniform();
        let mut text = "short line\r\n".repeat(4096);
        let mut index = RawRowIndex::build(&text, 80, 4, &widths);
        for _ in 0..512 {
            text.insert_str(0, "\r\n");
            index.patch(&text, 0..0, 2, &widths).unwrap();
        }
        let rebuilt = RawRowIndex::build(&text, 80, 4, &widths);
        assert!(
            index.blocks.len() <= rebuilt.blocks.len() + 1,
            "incremental: {}, full rebuild: {}",
            index.blocks.len(),
            rebuilt.blocks.len()
        );
        let mut rows = Vec::new();
        index.for_each_row_in_range(0..index.len(), &text, &widths, |_, row, _| rows.push(row));
        assert_eq!(rows, raw_rows_measured(&text, 80, 4, &widths));
    }

    /// Lines that wrap to far more than one block's rows get checkpoints
    /// inside them; rows read from any of them, before and after edits, must
    /// match a full rebuild.
    #[test]
    fn raw_row_index_long_wrapped_lines_match_full_rows() {
        let pieces = ["word ", "longerword ", "é ", "ក", "\t", "x", "  "];
        let mut state = 0x1234_5678_9ABC_DEF0u64;
        let mut next = move |n: usize| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) as usize) % n.max(1)
        };
        let widths = CharWidths::uniform();
        let long_line = |next: &mut dyn FnMut(usize) -> usize, len: usize| {
            let mut line = String::new();
            while line.len() < len {
                line.push_str(pieces[next(pieces.len())]);
            }
            line
        };
        let verify = |idx: &RawRowIndex, text: &str, wrap_cols: usize, tab_width: usize| {
            let expected = raw_rows_measured(text, wrap_cols, tab_width, &widths);
            assert_eq!(idx.len(), expected.len());
            let mut streamed = Vec::new();
            idx.for_each_row_in_range(0..idx.len(), text, &widths, |ix, row, at_start| {
                let exp_start = ix == 0 || expected[ix - 1].line_index != expected[ix].line_index;
                assert_eq!(at_start, exp_start, "at_line_start row {ix}");
                streamed.push(row);
            });
            assert_eq!(streamed, expected);
            for (ix, row) in expected.iter().enumerate().step_by(13) {
                assert_eq!(idx.row_at(ix, Some(text), &widths), Some(*row), "row {ix}");
            }
            // Ranges that start and end inside blocks.
            for start in [1, 255, 256, 257, expected.len() / 2] {
                let end = (start + 300).min(expected.len());
                let mut got = Vec::new();
                idx.for_each_row_in_range(start..end, text, &widths, |_, r, _| got.push(r));
                assert_eq!(got, expected[start.min(end)..end], "range {start}..{end}");
            }
            for off in (0..=text.len()).step_by(97).chain([text.len()]) {
                let exp = expected
                    .partition_point(|r| r.byte_start() <= off)
                    .saturating_sub(1);
                assert_eq!(idx.row_index_for_offset(off, Some(text), &widths), exp);
            }
        };

        for (round, wrap_cols) in [20usize, 40, 80].into_iter().enumerate() {
            let tab_width = [0usize, 4][round % 2];
            let mut text = String::new();
            for i in 0..6 {
                if i % 2 == 0 {
                    text.push_str(&long_line(&mut next, 12_000));
                } else {
                    text.push_str("short line");
                }
                text.push_str(if i == 3 { "\r\n" } else { "\n" });
            }
            text.push_str(&long_line(&mut next, 9_000));
            let mut idx = RawRowIndex::build(&text, wrap_cols, tab_width, &widths);
            assert!(
                idx.blocks.iter().any(|b| b.mid_line),
                "long lines get checkpoints"
            );
            verify(&idx, &text, wrap_cols, tab_width);
            for _ in 0..12 {
                let start = floor_char_boundary(&text, next(text.len() + 1));
                let end = floor_char_boundary(&text, start + next(30)).max(start);
                let insert = ["", "a", " ", "\n", "é", "longerword ", "\r\n", "\t"][next(8)];
                text.replace_range(start..end, insert);
                if idx
                    .patch(&text, start..end, insert.len(), &widths)
                    .is_none()
                {
                    idx = RawRowIndex::build(&text, wrap_cols, tab_width, &widths);
                }
                verify(&idx, &text, wrap_cols, tab_width);
            }
        }
    }

    /// Drawing a few rows in the middle of a huge one-line file must not
    /// rewrap the line from its start (or to its end) every time.
    #[test]
    fn raw_row_index_rows_mid_huge_line_skip_the_rest_of_it() {
        let widths = CharWidths::uniform();
        let text = "lorem ipsum dolor sit amet ".repeat(8 * 1024 * 1024 / 27);
        let idx = RawRowIndex::build(&text, 80, 4, &widths);
        let mid = idx.len() / 2;

        let started = std::time::Instant::now();
        let full_rows = count_wrapped(&text, 0, text.len(), 80, 4, &widths);
        let full = started.elapsed();
        assert_eq!(full_rows, idx.len());

        let started = std::time::Instant::now();
        let mut seen = 0usize;
        for i in 0..20 {
            idx.for_each_row_in_range(mid + i..mid + i + 60, &text, &widths, |_, _, _| seen += 1);
            let _ = idx.row_at(mid + i * 7, Some(&text), &widths);
        }
        let partial = started.elapsed();
        assert_eq!(seen, 20 * 60);
        assert!(
            partial * 2 < full,
            "20 mid-line lookups took {partial:?}, one full wrap {full:?}"
        );
    }

    /// An index from an earlier paint can be asked about other text of the
    /// same byte length (another tab, or a same-length edit), e.g. by a
    /// scroll that runs before the next paint. Lookups must not panic, and
    /// any offset they hand back must be valid in the text they were given.
    #[test]
    fn raw_row_index_lookups_survive_stale_same_length_text() {
        let widths = CharWidths::uniform();
        let built = "a\n".repeat(200);
        let idx = RawRowIndex::build(&built, 80, 4, &widths);
        // Same length, but the second block's start (byte 128) is now inside an 'é'.
        let stale = format!("a{}{}", "\u{e9}".repeat(64), &built[129..]);
        assert_eq!(stale.len(), built.len());
        assert!(!stale.is_char_boundary(128));

        for row in 0..idx.len() {
            let r = idx
                .row_at(row, Some(&stale), &widths)
                .expect("row in range");
            assert!(stale.is_char_boundary(r.byte_start()), "row {row}: {r:?}");
            assert!(stale.is_char_boundary(r.byte_end()), "row {row}: {r:?}");
        }
        for offset in 0..=stale.len() {
            let _ = idx.row_index_for_offset(offset, Some(&stale), &widths);
        }
        idx.for_each_row_in_range(0..idx.len(), &stale, &widths, |_, r, _| {
            assert!(stale.is_char_boundary(r.byte_start()), "{r:?}");
            assert!(stale.is_char_boundary(r.byte_end()), "{r:?}");
        });

        // Text of another length still falls back to a valid offset.
        let shorter = "\u{e9}".repeat(150);
        let r = idx
            .row_at(100, Some(&shorter), &widths)
            .expect("row in range");
        assert!(shorter.is_char_boundary(r.byte_start()));
    }

    /// The original whole-document scan, kept to check the local version.
    fn line_span_at_reference(content: &str, offset: usize) -> TextLine {
        let bytes = content.as_bytes();
        let offset = offset.min(bytes.len());
        let mut start = 0usize;
        let mut index = 0usize;
        while index < bytes.len() {
            let ending = line_ending_len(content, index);
            if ending > 0 {
                let next = index + ending;
                if offset < next {
                    return TextLine {
                        start,
                        content_end: index,
                        next,
                    };
                }
                index = next;
                start = next;
            } else {
                index += 1;
            }
        }
        TextLine {
            start,
            content_end: bytes.len(),
            next: bytes.len(),
        }
    }

    #[test]
    fn near_lookups_match_full_counts_from_any_anchor() {
        let samples = ["", "a", "a\r\nb\rc\n\nd", "é😀\r\nカ\n😀z\r", "x\r\n\r\n🔥"];
        for text in samples {
            let ends: Vec<usize> = (0..=text.len() + 1).collect();
            let u16_max = offset_to_utf16(text, text.len());
            for &from in &ends {
                let (_, line_anchor) = line_col_near(text, from, None);
                let (_, u16_anchor) = offset_to_utf16_near(text, from, None);
                for &to in &ends {
                    assert_eq!(
                        line_col_near(text, to, Some(line_anchor)).0,
                        line_col(text, to),
                        "{text:?} line_col {from} -> {to}"
                    );
                    assert_eq!(
                        offset_to_utf16_near(text, to, Some(u16_anchor)).0,
                        offset_to_utf16(text, to),
                        "{text:?} to_utf16 {from} -> {to}"
                    );
                }
                for target in 0..=u16_max + 1 {
                    assert_eq!(
                        offset_from_utf16_near(text, target, Some(u16_anchor)).0,
                        offset_from_utf16(text, target),
                        "{text:?} from_utf16 {from} -> {target}"
                    );
                }
            }
        }
    }

    #[test]
    fn line_col_matches_the_byte_walk_on_every_offset() {
        // The walk `line_col` used before it counted endings with memchr.
        fn reference(content: &str, offset: usize) -> (usize, usize) {
            let offset = floor_char_boundary(content, offset.min(content.len()));
            let span = line_span_at(content, offset);
            let mut line = 1usize;
            let mut index = 0usize;
            while index < span.start {
                let ending = line_ending_len(content, index);
                if ending > 0 {
                    line += 1;
                    index += ending;
                } else {
                    index += 1;
                }
            }
            let end = offset.min(span.content_end);
            (line, content[span.start..end].chars().count() + 1)
        }
        let alphabet = ['a', '\n', '\r', 'é'];
        for len in 0..=6u32 {
            for code in 0..4usize.pow(len) {
                let mut c = code;
                let text: String = (0..len)
                    .map(|_| {
                        let ch = alphabet[c % 4];
                        c /= 4;
                        ch
                    })
                    .collect();
                for offset in 0..=text.len() + 1 {
                    assert_eq!(
                        line_col(&text, offset),
                        reference(&text, offset),
                        "{text:?} at {offset}"
                    );
                }
            }
        }
    }

    #[test]
    fn line_span_at_matches_the_full_scan_on_every_offset() {
        let alphabet = *b"a\n\r";
        // Every string up to 7 bytes over {a, LF, CR}, every offset.
        for len in 0..=7u32 {
            for code in 0..3usize.pow(len) {
                let mut c = code;
                let text: String = (0..len)
                    .map(|_| {
                        let ch = alphabet[c % 3] as char;
                        c /= 3;
                        ch
                    })
                    .collect();
                for offset in 0..=text.len() + 1 {
                    let got = line_span_at(&text, offset);
                    let want = line_span_at_reference(&text, offset);
                    assert_eq!(
                        (got.start, got.content_end, got.next),
                        (want.start, want.content_end, want.next),
                        "{text:?} at {offset}"
                    );
                }
            }
        }
    }

    fn visual_row_count(content: &str, wrap_cols: usize) -> usize {
        visual_row_count_tabbed(content, wrap_cols, 0)
    }

    use super::*;

    #[test]
    fn visual_row_count_matches_visual_rows() {
        let samples = [
            "",
            "a",
            "a\n",
            "abc def ghi\n\nxy",
            "ααα βββ γγγ δδδ",
            "averyveryverylongword end",
        ];
        for text in samples {
            for cols in [0, 1, 3, 5, 8, 40, usize::MAX] {
                assert_eq!(
                    visual_row_count(text, cols),
                    visual_rows(text, cols).len(),
                    "{text:?} at {cols}"
                );
            }
        }
    }

    #[test]
    fn typing_backspace_enter_and_cursor_position() {
        let mut content = String::new();
        let mut caret = Caret::default();
        content.push_str("Hi");
        caret.move_to(content.len());
        assert_eq!(line_col(&content, caret.cursor()), (1, 3));

        content.insert(caret.cursor(), '\n');
        caret.move_to(content.len());
        content.insert_str(caret.cursor(), "there");
        caret.move_to(content.len());
        assert_eq!(content, "Hi\nthere");
        assert_eq!(line_col(&content, caret.cursor()), (2, 6));

        let prev = previous_grapheme(&content, caret.cursor());
        content.replace_range(prev..caret.cursor(), "");
        caret.move_to(prev);
        assert_eq!(content, "Hi\nther");
        assert_eq!(line_col(&content, caret.cursor()), (2, 5));
    }

    #[test]
    fn arrows_move_by_grapheme_and_line() {
        let content = "a😀b\ncd";
        let mut caret = Caret::default();
        caret.move_to(0);
        caret.move_to(next_grapheme(content, caret.cursor()));
        assert_eq!(caret.cursor(), "a".len());
        caret.move_to(next_grapheme(content, caret.cursor()));
        assert_eq!(&content[..caret.cursor()], "a😀");
        caret.move_to(previous_grapheme(content, caret.cursor()));
        assert_eq!(caret.cursor(), "a".len());

        caret.move_to(0);
        move_vertical_collapsed(content, &mut caret, 1, false);
        assert_eq!(line_col(content, caret.cursor()).0, 2);
        move_vertical_collapsed(content, &mut caret, -1, false);
        assert_eq!(line_col(content, caret.cursor()).0, 1);
    }

    #[test]
    fn selection_and_vertical_preference() {
        let content = "abcdef\nxy";
        let mut caret = Caret::default();
        caret.move_to(4);
        caret.select_to(1);
        assert_eq!(caret.range, 1..4);
        assert!(caret.reversed);
        assert_eq!(&content[caret.range.clone()], "bcd");

        let mut extended = Caret::default();
        extended.move_to(3);
        extended.select_to(2);
        extended.select_to(1);
        assert_eq!(extended.range, 1..3, "shift-left keeps the anchor");
        extended.select_to(5);
        assert_eq!(extended.range, 3..5, "shift-right extends past the anchor");

        caret.move_to(5);
        move_vertical_collapsed(content, &mut caret, 1, false);
        assert_eq!(line_col(content, caret.cursor()), (2, 3));
    }

    #[test]
    fn bold_wraps_selection_or_inserts_at_cursor() {
        let content = "Hello world";
        let selected = &content[6..11];
        let wrapped = format_replacement("bold", selected, &[true]).unwrap();
        assert_eq!(wrapped, "**world**");
        let at_cursor = format_replacement("bold", "", &[true]).unwrap();
        assert_eq!(at_cursor, "**bold text**");
        assert!(!format!("{content}{at_cursor}").ends_with("**bold text****bold text**"));
        let inserted = format!("{}{}", &content[..6], at_cursor);
        assert!(inserted.starts_with("Hello **bold text**"));
        assert!(
            !inserted.ends_with("world**bold text**") || inserted.contains("Hello **bold text**")
        );
    }

    #[test]
    fn clear_formatting_keeps_list_markers_and_ignores_unselected_text() {
        let content = "- item *italic* and **bold**\n* bullet `code`\n1. third **keep**";
        let flags = line_start_flags(content, 0, content);
        let cleared = format_replacement("clear", content, &flags).unwrap();
        assert_eq!(
            cleared,
            "- item italic and bold\n* bullet code\n1. third keep"
        );

        let only = "*italic*";
        let start = content.find(only).unwrap();
        let flags = line_start_flags(content, start, only);
        let partial = format_replacement("clear", only, &flags).unwrap();
        assert_eq!(partial, "italic");
        let mut rebuilt = String::new();
        rebuilt.push_str(&content[..start]);
        rebuilt.push_str(&partial);
        rebuilt.push_str(&content[start + only.len()..]);
        assert!(rebuilt.starts_with("- item italic"));
        assert!(rebuilt.contains("**bold**"));
        assert!(rebuilt.contains("* bullet"));
    }

    #[test]
    fn empty_clear_is_a_no_op() {
        assert!(format_replacement("clear", "", &[true]).is_none());
    }

    #[test]
    fn find_next_prev_replace_and_replace_all() {
        let content = "one cat, two Cat, three cat";
        let hits = find_matches(content, "cat", false);
        assert_eq!(hits.len(), 3);
        assert_eq!(find_next(&hits, 0, None), Some(0));
        assert_eq!(find_next(&hits, hits[0].start, Some(0)), Some(1));
        // The caret sits at the end of the selected match, not at its start.
        assert_eq!(find_prev(&hits, hits[1].end, Some(1)), Some(0));
        assert_eq!(find_prev(&hits, hits[1].end, None), Some(0));
        assert_eq!(find_next(&hits, hits[2].start, Some(2)), Some(0));

        let case_hits = find_matches(content, "cat", true);
        assert_eq!(case_hits.len(), 2);

        let replaced = replace_all(content, "cat", "dog", false).unwrap();
        assert_eq!(replaced, "one dog, two dog, three dog");
        assert!(replace_all(content, "missing", "x", false).is_none());
    }

    /// The allocation-per-position search `find_matches` replaced.
    /// Reference: at each position, the shortest window whose lowercase is
    /// at least as long as the needle's; a hit when it equals the needle.
    fn find_matches_by_lowercasing(content: &str, term: &str) -> Vec<Range<usize>> {
        let needle = term.to_lowercase();
        let mut hits = Vec::new();
        if needle.is_empty() {
            return hits;
        }
        let mut start = 0usize;
        while start < content.len() {
            let mut end = start;
            for (at, c) in content[start..].char_indices() {
                end = start + at + c.len_utf8();
                if content[start..end].to_lowercase().len() >= needle.len() {
                    break;
                }
            }
            if content[start..end].to_lowercase() == needle {
                hits.push(start..end);
                start = end;
            } else {
                start += content[start..].chars().next().map_or(1, char::len_utf8);
            }
        }
        hits
    }

    #[test]
    fn caseless_find_matches_lowercasing_each_window() {
        let contents = [
            "one cat, two Cat, three CAT",
            "\u{212A}elvin kelvin KELVIN",
            "İstanbul i\u{307}stanbul ISTANBUL",
            "ΟΔΟΣ οδος ΟΔΟΣΑ Σ σ ς",
            "Straße STRASSE strasse ẞ ß",
            "emoji 😀 cat😀CAT\r\nline two\r\n",
            "aaaa",
            "",
        ];
        let terms = [
            "cat", "kelvin", "\u{212A}", "k", "istanbul", "i̇", "İ", "οδος", "ΟΔΟΣ", "σ", "ς", "Σ",
            "ß", "ẞ", "ss", "😀c", "\r\nl", "aa", "a",
        ];
        for content in contents {
            for term in terms {
                assert_eq!(
                    find_matches(content, term, false),
                    find_matches_by_lowercasing(content, term),
                    "content {content:?} term {term:?}"
                );
            }
        }
        // Audit B6: `İ` lowercases to two characters and still matches.
        assert_eq!(find_matches("İstanbul", "İ", false), vec![0..2]);
        assert_eq!(find_matches("İstanbul", "İ", true), vec![0..2]);
        assert_eq!(find_matches("xİx İ", "i\u{307}", false), vec![1..3, 5..7]);
        // A needle never matches half of a character.
        assert_eq!(find_matches("İ", "i", false), Vec::<Range<usize>>::new());
        // Final sigma still depends on the letters before it.
        assert_eq!(find_matches("ΟΔΟΣ", "οδος", false), vec![0..8]);
    }

    #[test]
    fn undo_stores_diffs_and_caps_bytes() {
        let mut history = UndoHistory::default();
        let mut content = "seed".to_string();
        for index in 0..200 {
            let insert = format!("w{index}");
            let start = content.len();
            history.push(DiffEdit::new(start, String::new(), insert.clone()));
            content.push_str(&insert);
        }
        let full_copies = content.len() * 200;
        assert!(history.stored_bytes() < full_copies / 4);
        assert!(history.stored_bytes() <= UNDO_BYTE_BUDGET + 64);
        let before = content.clone();
        assert!(history.undo(&mut content).is_some());
        assert_ne!(content, before);
        assert!(history.redo(&mut content).is_some());
        assert_eq!(content, before);
    }

    #[test]
    fn eviction_drops_the_oldest_entries_and_keeps_the_accounting() {
        let mut history = UndoHistory::default();
        let chunk = UNDO_BYTE_BUDGET / 8;
        let total = 40;
        for index in 0..total {
            // Distinct, non-adjacent starts so nothing coalesces.
            let edit = DiffEdit::new(index * 10_000_000, String::new(), "x".repeat(chunk));
            history.push(edit);
        }
        assert!(history.undo.len() < total);
        assert!(history.undo_bytes <= UNDO_BYTE_BUDGET);
        let sum: usize = history.undo.iter().map(DiffEdit::cost).sum();
        assert_eq!(history.undo_bytes, sum);
        // The newest entry survives at the back, the oldest kept one is later than 0.
        assert_eq!(
            history.undo.back().map(|e| e.start()),
            Some((total - 1) * 10_000_000)
        );
        let oldest = history.undo.front().map(|e| e.start()).unwrap();
        assert!(oldest > 0);
        assert_eq!(oldest, (total - history.undo.len()) * 10_000_000);
    }

    #[test]
    fn many_small_non_coalesced_edits_stay_within_undo_byte_budget() {
        let mut history = UndoHistory::default();
        for i in 0..200_000usize {
            history.push(DiffEdit::new(i * 10, String::new(), "a".into()));
        }
        assert!(history.stored_bytes() <= UNDO_BYTE_BUDGET);
        let sum: usize = history.undo.iter().map(DiffEdit::cost).sum();
        assert_eq!(history.undo_bytes, sum);
    }

    #[test]
    fn update_matches_on_large_buffer_with_no_hits_stops_near_edit() {
        let mut content = "abcdef ".repeat(200_000);
        let old = Vec::new();
        content.replace_range(10..11, "Z");
        let t0 = Instant::now();
        let hits = update_matches(&old, &content, "notfound", false, 10..11, 1);
        assert!(hits.is_empty());
        assert!(
            t0.elapsed().as_millis() < 50,
            "update_matches scanned too far: {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn typing_groups_a_word_until_space_or_pause() {
        use std::time::Duration;

        let start = Instant::now();
        let mut history = UndoHistory::default();
        let mut content = String::new();
        for (index, ch) in "hi".chars().enumerate() {
            let at = content.len();
            let text = ch.to_string();
            history.push_at(
                DiffEdit::new(at, String::new(), text.clone()),
                start + Duration::from_millis(20 * index as u64),
            );
            content.push_str(&text);
        }
        assert_eq!(history.undo.len(), 1);
        assert_eq!(
            history.undo(&mut content).map(|restore| restore.caret),
            Some(0)
        );
        assert_eq!(content, "");

        history.push_at(
            DiffEdit::new(0, String::new(), "hi".into()),
            start + Duration::from_millis(40),
        );
        content.push_str("hi");
        history.push_at(
            DiffEdit::new(2, String::new(), " ".into()),
            start + Duration::from_millis(60),
        );
        content.push(' ');
        history.push_at(
            DiffEdit::new(3, String::new(), "you".into()),
            start + Duration::from_millis(80),
        );
        content.push_str("you");
        assert_eq!(
            history.undo(&mut content).map(|restore| restore.caret),
            Some(3)
        );
        assert_eq!(content, "hi ");
        assert_eq!(
            history.undo(&mut content).map(|restore| restore.caret),
            Some(2)
        );
        assert_eq!(content, "hi");

        let mut paused = UndoHistory::default();
        let mut paused_content = String::new();
        paused.push_at(DiffEdit::new(0, String::new(), "a".into()), start);
        paused_content.push('a');
        paused.push_at(
            DiffEdit::new(1, String::new(), "b".into()),
            start + Duration::from_millis(TYPING_BURST_MS),
        );
        paused_content.push('b');
        assert_eq!(paused.undo.len(), 2);
        assert_eq!(
            paused
                .undo(&mut paused_content)
                .map(|restore| restore.caret),
            Some(1)
        );
        assert_eq!(paused_content, "a");

        assert!(!coalesce_typing(
            &DiffEdit::new(0, "x".into(), String::new()),
            &DiffEdit::new(0, String::new(), "y".into()),
            0,
        ));
        assert!(!coalesce_typing(
            &DiffEdit::new(0, String::new(), "a".into()),
            &DiffEdit::new(4, String::new(), "b".into()),
            0,
        ));
    }

    #[test]
    fn undo_caret_is_the_end_of_the_restored_text() {
        let mut history = UndoHistory::default();
        let mut content = "ab".to_string();
        history.push(DiffEdit::new(0, "ab".into(), "😀".into()));
        content.replace_range(0..2, "😀");
        let caret = history.undo(&mut content).unwrap().caret;
        assert_eq!(content, "ab");
        assert_eq!(caret, 2);
        assert!(content.is_char_boundary(caret));
        let caret = history.redo(&mut content).unwrap().caret;
        assert_eq!(content, "😀");
        assert_eq!(caret, "😀".len());
        assert!(content.is_char_boundary(caret));
    }

    #[test]
    fn home_end_and_word_line_extents_stay_on_char_boundaries() {
        let content = "a😀b\nកខ";
        let inside_emoji = "a".len() + 1;
        assert!(!content.is_char_boundary(inside_emoji));
        let home = home_offset(content, inside_emoji);
        let end = line_end(content, inside_emoji);
        assert!(content.is_char_boundary(home));
        assert!(content.is_char_boundary(end));
        assert_eq!(home, 0);
        assert_eq!(&content[home..end], "a😀b");

        assert_eq!(word_extent("hello, world", 1), 0..5);
        assert_eq!(word_extent("hello, world", 5), 5..6);
        assert_eq!(line_extent("ab\ncd", 1), 0..3);
        assert_eq!(line_extent("ab\ncd", 4), 3..5);
        assert_eq!(line_end("Foo\r\nbar", 0), 3);
        assert_eq!(line_end("Foo\r\nbar", 4), 3);
        assert_eq!(home_offset("Foo\r\nbar", 5), 5);
        assert_eq!(line_extent("Foo\rbar\rbaz", 1), 0..4);
        assert_eq!(line_end("Foo\rbar\rbaz", 0), 3);
        assert_eq!(snap_off_ending_interior("Foo\r\nbar", 4), 3);
        let khmer = line_extent(content, content.len());
        assert!(content.is_char_boundary(khmer.start) && content.is_char_boundary(khmer.end));
    }

    #[test]
    fn hud_hides_after_ttl() {
        assert!(!hud_should_hide(1_499));
        assert!(hud_should_hide(TRANSIENT_TTL_MS));
    }

    #[test]
    fn word_wrap_splits_long_lines_on_character_boundaries() {
        let rows = visual_rows("abcdef\nxy", 3);
        assert_eq!(rows, vec![(0, 3), (3, 6), (7, 9)]);
        let plain = visual_rows("ab\n", usize::MAX);
        assert_eq!(plain, vec![(0, 2), (3, 3)]);

        // Test word wrapping splits on whitespace if available within wrap_cols
        let words = visual_rows("hello world test", 8);
        assert_eq!(words, vec![(0, 6), (6, 12), (12, 16)]);
    }

    #[test]
    fn wysiwyg_list_rows_do_not_overlap() {
        let font = 17.0_f32;
        let row = wysiwyg_list_row_height(font);
        assert!(row >= font * 1.65);
        let second_top = row;
        assert!(second_top >= font * 1.65);
        assert!(second_top - 0.0 >= row - 0.01);
        assert!(row > font);
    }

    #[test]
    fn test_word_left_and_right() {
        let text = "hello, world! 123";
        assert_eq!(word_right(text, 0), 5);
        assert_eq!(word_right(text, 5), 6);
        assert_eq!(word_right(text, 6), 12);
        assert_eq!(word_right(text, 12), 13);
        assert_eq!(word_right(text, 13), 17);

        assert_eq!(word_left(text, 17), 14);
        assert_eq!(word_left(text, 14), 12);
        assert_eq!(word_left(text, 12), 7);
        assert_eq!(word_left(text, 7), 5);
        assert_eq!(word_left(text, 5), 0);
        assert_eq!(word_left(text, 0), 0);
    }

    // --- Tab display ---

    #[test]
    fn tabbed_rows_wrap_by_displayed_columns() {
        // A tab is 4 columns and a break opportunity, so it ends the first row.
        let rows = visual_rows_tabbed("\tab\tcd", 6, 4);
        assert_eq!(rows, vec![(0, 1), (1, 6)]);
        // Without tab expansion the same line fits in one row.
        assert_eq!(visual_rows("\tab\tcd", 6), vec![(0, 6)]);
    }

    #[test]
    fn tabbed_row_count_matches_tabbed_rows() {
        let samples = ["", "\t", "\ta\tb\n\t\t\t\t", "ab\tcd ef\tgh ij", "x\n\ty z"];
        for text in samples {
            for cols in [0, 1, 3, 5, 8, 40, usize::MAX] {
                for tab in [0, 2, 4] {
                    assert_eq!(
                        visual_row_count_tabbed(text, cols, tab),
                        visual_rows_tabbed(text, cols, tab).len(),
                        "{text:?} cols {cols} tab {tab}"
                    );
                }
            }
        }
    }

    #[test]
    // Wall-clock limit: flaky on slow CI runners. CI runs it on its own (allowed to fail).
    #[ignore = "timing"]
    fn tabbed_rows_stay_within_budget_on_large_files() {
        use std::time::Instant;
        // 5 MB of short, tab-indented lines and a 1 MB single line.
        let lines = "\tlet value = compute(arg);\n".repeat(5 * 1024 * 1024 / 27);
        let one_line = "var a=1;\t".repeat(100_000);
        for wrap in [usize::MAX, 80] {
            let started = Instant::now();
            let rows = visual_rows_tabbed(&lines, wrap, 4);
            let count = visual_row_count_tabbed(&lines, wrap, 4);
            assert_eq!(rows.len(), count);
            let started_line = Instant::now();
            let rows = visual_rows_tabbed(&one_line, wrap, 4);
            assert_eq!(rows.len(), visual_row_count_tabbed(&one_line, wrap, 4));
            // Generous: even an unoptimised test build stays far under a visible freeze.
            assert!(
                started.elapsed().as_millis() < 3000,
                "5 MB took {:?}",
                started.elapsed()
            );
            assert!(
                started_line.elapsed().as_millis() < 2000,
                "1 MB line took {:?}",
                started_line.elapsed()
            );
        }
    }

    fn narrow_i_wide_w() -> CharWidths {
        let mut ascii = [10u16; 128];
        ascii[b'i' as usize] = 4;
        ascii[b'W' as usize] = 16;
        CharWidths::from_ascii(ascii, 10, 10)
    }

    #[test]
    fn a_row_never_starts_with_a_vowel_sign_or_a_subscript() {
        // Letter, vowel, letter, vowel ...: a break after the second letter
        // would leave a vowel alone at the start of the next row.
        let word = "កាកាកា";
        let rows = visual_rows(word, 3);
        for (start, _) in &rows {
            let first = word[*start..].chars().next().unwrap();
            assert!(!matches!(first, '\u{17B6}'..='\u{17D3}'), "{rows:?}");
        }
        // Letter, coeng, letter is one cluster too.
        let sub = "ក្កក្កក្ក";
        let rows = visual_rows(sub, 4);
        for (start, _) in &rows {
            let prev = sub[..*start].chars().next_back();
            assert_ne!(prev, Some('\u{17D2}'), "{rows:?}");
        }
        // A cluster wider than the row still takes at least one row, never none.
        assert!(!visual_rows("កាាាា", 2).is_empty());
    }

    #[test]
    fn narrow_letters_pack_more_to_a_row_than_wide_ones() {
        let widths = narrow_i_wide_w();
        // Budget 40: ten `i` (4 each) fit, but only two `W` (16 each).
        let narrow = visual_rows_measured(&"i".repeat(20), 40, 0, &widths);
        assert_eq!(narrow, vec![(0, 10), (10, 20)]);
        let wide = visual_rows_measured(&"W".repeat(6), 40, 0, &widths);
        assert_eq!(wide, vec![(0, 2), (2, 4), (4, 6)]);
    }

    #[test]
    fn measured_row_count_matches_measured_rows() {
        let widths = narrow_i_wide_w();
        for text in [
            "",
            "iiii",
            "WWWW WWWW iii",
            "a\nWWWWWWW\r\ni i i i i i i i i i i i",
        ] {
            for budget in [1, 16, 40, 100] {
                assert_eq!(
                    visual_row_count_measured(text, budget, 0, &widths),
                    visual_rows_measured(text, budget, 0, &widths).len(),
                    "{text:?} at {budget}"
                );
            }
        }
    }

    #[test]
    fn marks_that_stack_on_a_letter_take_no_room() {
        let widths = narrow_i_wide_w();
        assert_eq!(widths.width('\u{301}'), 0);
        assert_eq!(widths.width('\u{17D2}'), 0);
        assert_eq!(widths.width('\u{17B7}'), 0);
        assert_eq!(widths.width_after(Some('\u{17D2}'), '\u{1780}'), 0);
        assert_eq!(widths.width_after(None, '\u{1780}'), 10);
        // Letter, coeng, subscript letter, above vowel: one letter wide.
        let cluster = "\u{1780}\u{17D2}\u{1780}\u{17B7}";
        let text = cluster.repeat(5);
        // Budget 30 holds three clusters, and a row never ends inside one.
        let rows = visual_rows_measured(&text, 30, 0, &widths);
        assert_eq!(rows.len(), 2);
        let first = &text[rows[0].0..rows[0].1];
        assert_eq!(first.chars().count(), 12);
    }

    /// The figure-space gap a drawn formula leaves is never split over two
    /// rows: it moves to the next row whole.
    #[test]
    fn formula_gaps_are_never_split_across_rows() {
        let widths = CharWidths::uniform();
        let gap = "\u{2007}".repeat(6);
        for text in [
            format!("intro{gap} after"),
            format!("é intro words{gap}"),
            format!("éé{gap}{gap} tail"),
            format!("a b\u{00A0}c{gap}"),
        ] {
            for wrap_cols in 3..text.chars().count() + 2 {
                let rows = visual_rows_measured(&text, wrap_cols, 0, &widths);
                for &(s, e) in &rows {
                    let starts_inside = s > 0
                        && text[..s].ends_with('\u{2007}')
                        && text[s..].starts_with('\u{2007}');
                    if starts_inside {
                        // Only a gap wider than a whole row may be split.
                        let row = &text[rows.iter().find(|r| r.1 == s).unwrap().0..s];
                        assert!(
                            row.chars().all(|c| c == '\u{2007}'),
                            "{text:?} at {wrap_cols}: gap split after {row:?}"
                        );
                    }
                    assert!(s <= e);
                }
            }
        }
        // A gap that fits on the next row moves there whole.
        let text = format!("abc{gap}");
        assert_eq!(
            visual_rows_measured(&text, 7, 0, &widths),
            vec![(0, 3), (3, text.len())]
        );
        // No-break spaces are not break points either.
        assert_eq!(
            visual_rows_measured("ab\u{00A0}cd é", 5, 0, &widths),
            vec![(0, 6), (6, 9)]
        );
    }

    #[test]
    fn uniform_widths_wrap_like_columns() {
        let widths = CharWidths::uniform();
        assert_eq!(
            visual_rows_measured("hello world test", 8, 0, &widths),
            visual_rows("hello world test", 8)
        );
    }

    #[test]
    fn wide_non_ascii_chars_count_double() {
        let widths = narrow_i_wide_w();
        assert_eq!(widths.width('字'), 20);
        assert_eq!(widths.width('é'), 10);
    }

    #[test]
    fn visual_rows_strip_crlf_and_split_lone_cr() {
        // CRLF line whose visible text equals wrap_cols must not wrap a phantom "\r" row.
        assert_eq!(visual_rows("hello\r\nworld", 5), vec![(0, 5), (7, 12)]);
        assert_eq!(visual_row_count("hello\r\nworld", 5), 2);
        assert_eq!(visual_rows("ab\r\n", usize::MAX), vec![(0, 2), (4, 4)]);
        assert_eq!(visual_row_count("ab\r\n", usize::MAX), 2);

        // Lone CR files split into lines consistently with source_lines/line_col.
        assert_eq!(visual_rows("hello\rworld", 80), vec![(0, 5), (6, 11)]);
        assert_eq!(visual_row_count("hello\rworld", 80), 2);
        assert_eq!(
            visual_rows("a\rb\r", usize::MAX),
            vec![(0, 1), (2, 3), (4, 4)]
        );
        assert_eq!(visual_row_count("a\rb\r", usize::MAX), 3);

        // Mixed endings match row count across widths.
        let mixed = "a\r\nb\rc\nd\r\n\r\n";
        for cols in [0, 1, 2, 5, usize::MAX] {
            assert_eq!(
                visual_row_count_tabbed(mixed, cols, 4),
                visual_rows_tabbed(mixed, cols, 4).len(),
                "cols={cols}"
            );
        }
    }

    #[test]
    fn range_utf16_matches_single_endpoint_conversions() {
        let sample = "a😀éカ\r\n🔥z";
        for s in 0..=sample.len() + 2 {
            for e in 0..=sample.len() + 2 {
                assert_eq!(
                    range_to_utf16(sample, &(s..e)),
                    offset_to_utf16(sample, s)..offset_to_utf16(sample, e),
                    "range_to_utf16({s}..{e})"
                );
            }
        }
        let max_u16 = offset_to_utf16(sample, sample.len());
        for s in 0..=max_u16 + 2 {
            for e in 0..=max_u16 + 2 {
                assert_eq!(
                    range_from_utf16(sample, &(s..e)),
                    offset_from_utf16(sample, s)..offset_from_utf16(sample, e),
                    "range_from_utf16({s}..{e})"
                );
            }
        }
    }
}

#[cfg(test)]
mod emptied_group_tests {
    use super::*;

    #[test]
    fn an_emptied_span_group_gives_back_its_undo_bytes() {
        let mut h = UndoHistory::default();
        h.push_span_opening(DiffEdit::new(0, String::new(), "ab".into()));
        h.push(DiffEdit::new(0, "ab".into(), String::new()));
        assert_eq!(h.stored_bytes(), 0);
    }
}

#[cfg(test)]
mod update_matches_tests {
    use super::*;

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self, n: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((self.0 >> 33) as usize) % n
        }
    }

    fn random_text(rng: &mut Lcg, len: usize, alphabet: &[&str]) -> String {
        (0..len)
            .map(|_| alphabet[rng.next(alphabet.len())])
            .collect()
    }

    #[test]
    fn incremental_matches_equal_a_fresh_search() {
        let alphabets: [&[&str]; 3] = [
            &["a", "b", "İ", "\r", "\n"],
            &["a", "A", "K", "k", "i", "I", "İ"],
            &["a", "a", "a", "b"],
        ];
        let terms = ["aa", "aba", "i", "a", "k", "ab", "İ", "aaa"];
        let mut rng = Lcg(7);
        for round in 0..4000 {
            let alphabet = alphabets[round % alphabets.len()];
            let len = rng.next(40);
            let before = random_text(&mut rng, len, alphabet);
            let term = terms[rng.next(terms.len())];
            let match_case = rng.next(2) == 0;
            // A random edit on char boundaries.
            let bounds: Vec<usize> = before
                .char_indices()
                .map(|(i, _)| i)
                .chain([before.len()])
                .collect();
            let a = bounds[rng.next(bounds.len())];
            let b = bounds[rng.next(bounds.len())];
            let (a, b) = (a.min(b), a.max(b));
            let len = rng.next(6);
            let inserted = random_text(&mut rng, len, alphabet);
            let mut after = before.clone();
            after.replace_range(a..b, &inserted);
            let old = find_matches(&before, term, match_case);
            let got = update_matches(&old, &after, term, match_case, a..b, inserted.len());
            assert_eq!(
                got,
                find_matches(&after, term, match_case),
                "{before:?} -> {after:?} edit {a}..{b} {inserted:?} term {term:?} case {match_case}"
            );
        }
    }

    #[test]
    fn single_line_wrap_fast_paths_match_visual_rows_measured() {
        let cases = [
            "",
            "short",
            "abcdefgh",
            "abc\tdef\tghi",
            "abcd\u{0301}efgh", // combining mark immediately after ASCII wrap boundary
            "abcd\u{17B7}efgh", // Khmer combining vowel right after ASCII wrap boundary
            "hello world សួស្តី កម្ពុជា",
            "日本語テストabcdef",
            "   leading spaces and trailing   ",
            "a\tb\tc\td\te\tf",
        ];
        let widths = CharWidths::default();
        for &line in &cases {
            for wrap_cols in [0, 1, 3, 4, 5, 8, 12, 80, usize::MAX] {
                for tab_width in [2, 4, 8] {
                    let expected = visual_rows_measured(line, wrap_cols, tab_width, &widths);
                    assert_eq!(
                        visual_row_count_single_line_measured(line, wrap_cols, tab_width, &widths),
                        expected.len(),
                        "count mismatch for {line:?} wrap={wrap_cols} tab={tab_width}"
                    );
                    let wrapped =
                        visual_rows_single_line_if_wrapped(line, wrap_cols, tab_width, &widths);
                    if expected.len() <= 1 {
                        assert!(
                            wrapped.is_none(),
                            "expected None for single-row {line:?} wrap={wrap_cols} tab={tab_width}, got {wrapped:?}"
                        );
                    } else {
                        assert_eq!(
                            wrapped.as_deref(),
                            Some(expected.as_slice()),
                            "rows mismatch for {line:?} wrap={wrap_cols} tab={tab_width}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn is_caseless_exact_char_matches_all_unicode_scalars() {
        let mut from_other = std::collections::HashSet::new();
        for c in '\0'..='\u{10FFFF}' {
            let low: Vec<char> = c.to_lowercase().collect();
            if low.len() != 1 || low[0] != c {
                for &lc in &low {
                    from_other.insert(lc);
                }
            }
        }
        for c in '\0'..='\u{10FFFF}' {
            if is_caseless_exact_char(c) {
                assert!(
                    !from_other.contains(&c),
                    "U+{:04X} ({c:?}) is produced by lowercasing another scalar",
                    c as u32
                );
            }
        }
    }

    #[test]
    fn caseless_non_ascii_search_matches_naive_scan() {
        let text = "Hello world 日本語 កម្ពុជា ÜBER über İstanbul i\u{0307}straße 🚀 日本語";
        for term in [
            "日本語",
            "កម្ពុជា",
            "über",
            "ÜBER",
            "i\u{0307}",
            "🚀",
            "straße",
        ] {
            let needle = term.to_lowercase();
            let mut naive = Vec::new();
            let mut pos = 0;
            while pos < text.len() {
                let rest = &text[pos..];
                if let Some(len) = caseless_match_len(rest, &needle) {
                    naive.push(pos..pos + len);
                    pos += len;
                } else {
                    pos += rest.chars().next().map_or(1, char::len_utf8);
                }
            }
            assert_eq!(
                find_matches(text, term, false),
                naive,
                "find_matches {term:?}"
            );
            let matcher = Matcher::new(term, false).unwrap();
            let mut via_matcher = Vec::new();
            let mut at = 0;
            while let Some(hit) = matcher.next(text, at) {
                at = hit.end;
                via_matcher.push(hit);
            }
            assert_eq!(via_matcher, naive, "Matcher::next {term:?}");
        }
    }

    #[test]
    #[ignore = "timing"]
    fn plan_fix_bench_non_ascii_caseless_search() {
        let mut mixed_2mb = "The quick brown fox jumps over the lazy dog.\n".repeat(45_000);
        mixed_2mb.push_str("Target: 日本語 កម្ពុជា über hello\n");
        for term in ["hello", "日本語", "កម្ពុជា", "über"] {
            let t0 = std::time::Instant::now();
            let hits = find_matches(&mixed_2mb, term, false);
            println!(
                "[B5d-search] 2 MB note, term={term:?} (caseless): took={:?}, hits={}",
                t0.elapsed(),
                hits.len()
            );
            assert_eq!(hits.len(), 1);
        }
    }
}

#[cfg(test)]
mod m8_undo_tests;
