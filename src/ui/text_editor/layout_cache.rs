//! What the editor keeps between frames: line heights, wrapped rows, shaped
//! lines and lines laid out around their formulas.

use std::ops::Range;
use std::rc::Rc;

use gpui::{Hsla, Pixels, ShapedLine, SharedString};

use super::{parsed_line_metrics, wysiwyg_line_wrap_cols};
use crate::markdown::{LineKind, ParsedDocument, ResolvedLine};
use crate::model::text_ops::{visual_row_count_single_line_measured, CharWidths, RawRowIndex};
use crate::ui::code_colors::{CodeColorCache, RawCodeColors};
use crate::ui::math_images::{MathKey, MathState};

/// Wrap budgets are counted in 1/8 px, so char widths stay whole numbers.
pub(super) const WIDTH_UNITS_PER_PX: f32 = 8.0;

/// One parsed line split into visual rows: the display range of each row,
/// for the wrap width it was split at. Relative to the line's display text,
/// so it stays right when an edit above moves the line.
pub struct LineRows {
    pub(super) wrap_cols: usize,
    pub(super) rows: Vec<(usize, usize)>,
}

/// Cached visual-row split for a single parsed line. Single-row lines (the
/// common case) store only the wrap budget with zero heap allocations.
#[derive(Clone)]
pub(super) enum CachedRows {
    Single { wrap_cols: u32 },
    Wrapped(Rc<LineRows>),
}

/// Per-line height index with chunked prefix sums (`BLOCK_SIZE = 128`), so
/// `request_layout` and `prepaint` cost `O(log N)` for visible-range lookup
/// and `O(edit)` on splices. Slots are quantized to 1/64 px (`u16`, 2 B/line,
/// exact up to `1023.95 px`), with rare taller lines stored in `overflow`.
#[derive(Clone, Default)]
pub(super) struct HeightEstimates {
    /// Estimated height per parsed line in 1/64 px (`UNSET` = not computed yet,
    /// `OVERFLOW` = exact `i32` value lives in `overflow`).
    slots: Vec<u16>,
    /// Rare lines whose quantized height does not fit in `0..OVERFLOW`
    /// (`>= 1023.95 px` or negative). Empty (zero allocation) for normal notes.
    overflow: std::collections::HashMap<usize, i32>,
    /// Sum of computed slots per `BLOCK_SIZE` chunk, in 1/64 px.
    block_sums: Vec<i64>,
    /// Exclusive prefix sum of `block_sums`, in 1/64 px.
    block_prefix: Vec<i64>,
    /// Sum of all computed slots, in 1/64 px.
    sum_q: i64,
    /// Slots that may still be uncomputed (a superset; `None` = all computed).
    stale: Option<Range<usize>>,
    blocks_dirty: bool,
    prefix_dirty: bool,
}

impl HeightEstimates {
    const SCALE: f32 = 64.0;
    const UNSET: u16 = u16::MAX;
    const OVERFLOW: u16 = u16::MAX - 1;
    const BLOCK_SIZE: usize = 128;
    /// Fewer lines than this are measured faster than a thread starts.
    const FILL_LINES_PER_THREAD: usize = 16_384;
    /// Lines a thread takes at a time.
    const FILL_CHUNK_LINES: usize = 4096;

    fn quantize(px: f32) -> i32 {
        (px * Self::SCALE)
            .round()
            .clamp((i32::MIN + 1) as f32, i32::MAX as f32) as i32
    }

    #[inline]
    fn slot_q(&self, i: usize) -> Option<i32> {
        match self.slots.get(i).copied()? {
            Self::UNSET => None,
            Self::OVERFLOW => self.overflow.get(&i).copied(),
            v => Some(i32::from(v)),
        }
    }

    #[inline]
    fn write_slot(&mut self, i: usize, q: i32) {
        if (0..i32::from(Self::OVERFLOW)).contains(&q) {
            if self.slots[i] == Self::OVERFLOW {
                self.overflow.remove(&i);
            }
            self.slots[i] = q as u16;
        } else {
            self.slots[i] = Self::OVERFLOW;
            self.overflow.insert(i, q);
        }
    }

    pub(super) fn len(&self) -> usize {
        self.slots.len()
    }

    /// Forget everything and size for `n` lines.
    pub(super) fn reset(&mut self, n: usize) {
        self.slots.clear();
        self.overflow.clear();
        if self.overflow.capacity() > 64 {
            self.overflow.shrink_to_fit();
        }
        // A far smaller document should not keep the old, larger buffers.
        if self.slots.capacity() > n.saturating_mul(2).max(1024) {
            self.slots.shrink_to(n);
            self.block_sums.shrink_to(n / Self::BLOCK_SIZE + 1);
            self.block_prefix.shrink_to(n / Self::BLOCK_SIZE + 2);
        }
        if self.slots.capacity() < n {
            self.slots.reserve_exact(n);
        }
        self.slots.resize(n, Self::UNSET);
        self.block_sums.clear();
        self.block_prefix.clear();
        self.sum_q = 0;
        self.stale = Some(0..n);
        self.blocks_dirty = true;
        self.prefix_dirty = true;
    }

    /// Mirror a parse splice: drop `removed` slots at `start`, add `inserted`
    /// uncomputed ones.
    fn splice(&mut self, start: usize, removed: usize, inserted: usize) {
        for offset in 0..removed {
            let idx = start + offset;
            if let Some(q32) = self.slot_q(idx) {
                let q = i64::from(q32);
                self.sum_q -= q;
                if removed == inserted && !self.blocks_dirty {
                    if let Some(bs) = self.block_sums.get_mut(idx / Self::BLOCK_SIZE) {
                        *bs -= q;
                    }
                }
            }
        }
        if !self.overflow.is_empty() {
            let end = start + removed;
            if removed == inserted {
                for idx in start..end {
                    self.overflow.remove(&idx);
                }
            } else {
                let delta = inserted as isize - removed as isize;
                let prev = std::mem::take(&mut self.overflow);
                for (idx, val) in prev {
                    if idx < start {
                        self.overflow.insert(idx, val);
                    } else if idx >= end {
                        self.overflow.insert((idx as isize + delta) as usize, val);
                    }
                }
            }
        }
        if removed == inserted {
            for slot in &mut self.slots[start..start + removed] {
                *slot = Self::UNSET;
            }
            self.prefix_dirty = true;
        } else {
            self.slots.splice(
                start..start + removed,
                std::iter::repeat_n(Self::UNSET, inserted),
            );
            self.blocks_dirty = true;
            self.prefix_dirty = true;
        }
        // A pending range from before the splice would have shifted; keep it simple.
        self.stale = match self.stale {
            Some(_) => Some(0..self.slots.len()),
            None => Some(start..start + inserted),
        };
    }

    /// Compute every uncomputed slot in the stale range with `estimate(line)`.
    fn fill_stale(&mut self, estimate: impl Fn(usize) -> f32 + Sync) {
        let Some(range) = self.stale.take() else {
            return;
        };
        let end = range.end.min(self.slots.len());
        let threads = crate::parallel::threads_for(
            end.saturating_sub(range.start),
            Self::FILL_LINES_PER_THREAD,
        );
        if threads > 1 {
            self.fill_on_threads(range.start..end, threads, estimate);
            return;
        }
        let mut changed = false;
        for i in range.start..end {
            if self.slots[i] == Self::UNSET {
                let q = Self::quantize(estimate(i));
                self.write_slot(i, q);
                let q64 = i64::from(q);
                self.sum_q += q64;
                if !self.blocks_dirty {
                    if let Some(bs) = self.block_sums.get_mut(i / Self::BLOCK_SIZE) {
                        *bs += q64;
                    }
                }
                changed = true;
            }
        }
        if changed {
            self.prefix_dirty = true;
        }
    }

    /// [`Self::fill_stale`] for a range long enough to share between threads:
    /// opening a big note, switching views, or a new width or font size.
    fn fill_on_threads(
        &mut self,
        range: Range<usize>,
        threads: usize,
        estimate: impl Fn(usize) -> f32 + Sync,
    ) {
        let first = range.start;
        let parts: Vec<_> = self.slots[range]
            .chunks_mut(Self::FILL_CHUNK_LINES)
            .enumerate()
            .collect();
        let filled = crate::parallel::map_ordered(parts, threads, |(part, slots)| {
            let base = first + part * Self::FILL_CHUNK_LINES;
            let mut sum_q = 0i64;
            let mut overflow = Vec::new();
            for (offset, slot) in slots.iter_mut().enumerate() {
                if *slot != Self::UNSET {
                    continue;
                }
                let q = Self::quantize(estimate(base + offset));
                sum_q += i64::from(q);
                if (0..i32::from(Self::OVERFLOW)).contains(&q) {
                    *slot = q as u16;
                } else {
                    *slot = Self::OVERFLOW;
                    overflow.push((base + offset, q));
                }
            }
            (sum_q, overflow)
        });
        for (sum_q, overflow) in filled {
            self.sum_q += sum_q;
            self.overflow.extend(overflow);
        }
        self.blocks_dirty = true;
        self.prefix_dirty = true;
    }

    /// Update one slot's exact height in `O(1)`.
    pub(super) fn set_slot(&mut self, i: usize, height_px: f32) {
        if i >= self.slots.len() {
            return;
        }
        let q = Self::quantize(height_px);
        let old = self.slot_q(i);
        if old == Some(q) {
            return;
        }
        let delta = i64::from(q) - i64::from(old.unwrap_or(0));
        self.write_slot(i, q);
        self.sum_q += delta;
        if !self.blocks_dirty {
            if let Some(bs) = self.block_sums.get_mut(i / Self::BLOCK_SIZE) {
                *bs += delta;
            }
        }
        self.prefix_dirty = true;
    }

    pub(super) fn slot_height(&self, i: usize) -> f32 {
        self.slot_q(i).map_or(0.0, |v| v as f32 / Self::SCALE)
    }

    pub(super) fn ensure_prefix(&mut self) {
        let num_blocks = self.slots.len().div_ceil(Self::BLOCK_SIZE);
        if self.blocks_dirty {
            self.block_sums.clear();
            self.block_sums.reserve(num_blocks);
            let has_overflow = !self.overflow.is_empty();
            for (blk_idx, chunk) in self.slots.chunks(Self::BLOCK_SIZE).enumerate() {
                let base = blk_idx * Self::BLOCK_SIZE;
                let mut sum = 0i64;
                if !has_overflow {
                    for &v in chunk {
                        if v != Self::UNSET {
                            sum += i64::from(v);
                        }
                    }
                } else {
                    for (off, &v) in chunk.iter().enumerate() {
                        match v {
                            Self::UNSET => {}
                            Self::OVERFLOW => {
                                if let Some(&q) = self.overflow.get(&(base + off)) {
                                    sum += i64::from(q);
                                }
                            }
                            _ => sum += i64::from(v),
                        }
                    }
                }
                self.block_sums.push(sum);
            }
            self.blocks_dirty = false;
            self.prefix_dirty = true;
        }
        if self.prefix_dirty {
            self.block_prefix.clear();
            self.block_prefix.reserve(self.block_sums.len());
            let mut acc = 0i64;
            for &bs in &self.block_sums {
                self.block_prefix.push(acc);
                acc += bs;
            }
            self.prefix_dirty = false;
        }
    }

    /// Vertical offset in px before `line_idx` (`0.0` for `line_idx == 0`).
    pub(super) fn y_before(&mut self, line_idx: usize) -> f32 {
        if line_idx == 0 || self.slots.is_empty() {
            return 0.0;
        }
        let clamped = line_idx.min(self.slots.len());
        if clamped == self.slots.len() {
            return self.total();
        }
        self.ensure_prefix();
        let b = clamped / Self::BLOCK_SIZE;
        let mut acc = self.block_prefix[b];
        let start = b * Self::BLOCK_SIZE;
        for (off, &v) in self.slots[start..clamped].iter().enumerate() {
            match v {
                Self::UNSET => {}
                Self::OVERFLOW => {
                    if let Some(&q) = self.overflow.get(&(start + off)) {
                        acc += i64::from(q);
                    }
                }
                _ => acc += i64::from(v),
            }
        }
        acc as f32 / Self::SCALE
    }

    /// Read-only version of `line_at_y` when prefix sums are already built.
    pub(super) fn line_at_y_ready(&self, y_px: f32) -> Option<(usize, f32)> {
        if self.slots.is_empty() || y_px <= 0.0 {
            return Some((0, 0.0));
        }
        if self.blocks_dirty || self.prefix_dirty {
            return None;
        }
        let target_q = (y_px * Self::SCALE).floor() as i64;
        if target_q >= self.sum_q {
            return Some((self.slots.len(), self.total()));
        }
        let b = self
            .block_prefix
            .partition_point(|&p| p <= target_q)
            .saturating_sub(1);
        let mut acc = self.block_prefix[b];
        let start = b * Self::BLOCK_SIZE;
        let end = (start + Self::BLOCK_SIZE).min(self.slots.len());
        for (off, &v) in self.slots[start..end].iter().enumerate() {
            let i = start + off;
            let h = match v {
                Self::UNSET => 0,
                Self::OVERFLOW => i64::from(self.overflow.get(&i).copied().unwrap_or(0)),
                _ => i64::from(v),
            };
            if acc + h > target_q {
                return Some((i, acc as f32 / Self::SCALE));
            }
            acc += h;
        }
        Some((end, acc as f32 / Self::SCALE))
    }

    /// First line whose bottom is strictly greater than `y_px` (or `slots.len()`),
    /// and the `y_before` of that line in px.
    pub(super) fn line_at_y(&mut self, y_px: f32) -> (usize, f32) {
        if self.slots.is_empty() || y_px <= 0.0 {
            return (0, 0.0);
        }
        self.ensure_prefix();
        self.line_at_y_ready(y_px).unwrap_or((0, 0.0))
    }

    /// The total estimate in px (once nothing is stale).
    pub(super) fn total(&self) -> f32 {
        self.sum_q as f32 / Self::SCALE
    }
}

pub const SHAPED_LINE_CACHE_MAX: usize = 512;

/// Bounded ping-pong cache of shaped editor lines (`current` + `previous`
/// frames), keyed on a hash of text, font/size/DPI/colors, and inline style
/// spans. Hits are checked against the line's text; see [`Self::get_or_shape`].
/// The key functions use [`crate::fxhash::FxHasher::seeded`], so a document
/// can't carry two lines prepared to share a key and swap styling.
#[derive(Clone, Default)]
pub struct ShapedLineCache {
    env_hash: u64,
    current: crate::fxhash::IdentityHashMap<u64, Rc<ShapedLine>>,
    previous: crate::fxhash::IdentityHashMap<u64, Rc<ShapedLine>>,
}

impl ShapedLineCache {
    pub(super) fn begin_frame(&mut self, env_hash: u64) {
        if self.env_hash != env_hash {
            self.current.clear();
            self.previous.clear();
            self.env_hash = env_hash;
        } else {
            self.previous = std::mem::take(&mut self.current);
        }
    }

    /// Returns the cached shaped line for `key`, or shapes and caches a new one.
    ///
    /// `key` comes from a fast, non-cryptographic hash, so two different lines
    /// can be made to share a key on purpose. A hit is only used when the
    /// cached line's text equals `text`, the exact string `build` would shape,
    /// so a collision costs a reshape but can never show the wrong words.
    pub(super) fn get_or_shape(
        &mut self,
        key: u64,
        text: &str,
        build: impl FnOnce() -> ShapedLine,
    ) -> Rc<ShapedLine> {
        let same_text = |line: &Rc<ShapedLine>| line.text.as_ref() == text;
        if let Some(hit) = self.current.get(&key).filter(|l| same_text(l)) {
            return hit.clone();
        }
        if let Some(hit) = self.previous.remove(&key).filter(same_text) {
            if self.current.len() < SHAPED_LINE_CACHE_MAX {
                self.current.insert(key, hit.clone());
            }
            return hit;
        }
        let built = Rc::new(build());
        if self.current.len() < SHAPED_LINE_CACHE_MAX {
            self.current.insert(key, built.clone());
        }
        built
    }
}

/// Room for any `u64` in decimal (20 digits) plus a short suffix.
pub(super) const NUMBER_LABEL_MAX: usize = 24;

/// Writes `n` and then `suffix` into `buf` and returns them as text, without
/// allocating. Line numbers and list markers are looked up in the shaped-line
/// cache on every paint, so the label is only turned into an owned string
/// when the cache has to shape it.
pub(super) fn number_label<'b>(
    buf: &'b mut [u8; NUMBER_LABEL_MAX],
    n: u64,
    suffix: &str,
) -> &'b str {
    let suffix = &suffix.as_bytes()[..suffix.len().min(NUMBER_LABEL_MAX - 20)];
    let end = NUMBER_LABEL_MAX - suffix.len();
    buf[end..].copy_from_slice(suffix);
    let mut start = end;
    let mut rest = n;
    loop {
        start -= 1;
        buf[start] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    std::str::from_utf8(&buf[start..]).unwrap_or_default()
}

pub(super) fn raw_shaped_key(slice: &str, is_empty: bool, font_size: Pixels) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = crate::fxhash::FxHasher::seeded();
    0u8.hash(&mut h);
    is_empty.hash(&mut h);
    f32::from(font_size).to_bits().hash(&mut h);
    slice.hash(&mut h);
    h.finish()
}

pub(super) fn gutter_shaped_key(line_number: usize, is_current: bool, font_size: Pixels) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = crate::fxhash::FxHasher::seeded();
    1u8.hash(&mut h);
    line_number.hash(&mut h);
    is_current.hash(&mut h);
    f32::from(font_size).to_bits().hash(&mut h);
    h.finish()
}

pub(super) fn ordered_marker_shaped_key(number: u32, font_size: Pixels) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = crate::fxhash::FxHasher::seeded();
    3u8.hash(&mut h);
    number.hash(&mut h);
    f32::from(font_size).to_bits().hash(&mut h);
    h.finish()
}

fn wysiwyg_kind_tag(kind: &LineKind) -> u16 {
    match kind {
        LineKind::Heading { level } => 100 + u16::from(*level),
        LineKind::CodeLine | LineKind::CodeFence { .. } => 2,
        LineKind::Blockquote => 3,
        LineKind::TableRow { .. } => 4,
        LineKind::ListItem {
            task: Some(true), ..
        } => 5,
        LineKind::Frontmatter { delimiter: true } => 6,
        LineKind::Frontmatter { delimiter: false } => 7,
        _ => 1,
    }
}

pub(super) fn wysiwyg_shaped_key(
    parsed_line: &ResolvedLine,
    slice: &str,
    disp_range: Range<usize>,
    row_font_size: Pixels,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = crate::fxhash::FxHasher::seeded();
    2u8.hash(&mut h);
    (disp_range.end == disp_range.start).hash(&mut h);
    wysiwyg_kind_tag(&parsed_line.kind()).hash(&mut h);
    f32::from(row_font_size).to_bits().hash(&mut h);
    slice.hash(&mut h);
    let line_start = parsed_line.source_start();
    for seg in parsed_line.styled_segments() {
        let seg_src = seg.source(line_start);
        let seg_disp_start = parsed_line.source_to_display(seg_src.start);
        let seg_disp_end = parsed_line.source_to_display(seg_src.end);
        if seg_disp_end <= disp_range.start || seg_disp_start >= disp_range.end {
            continue;
        }
        let s = seg_disp_start.max(disp_range.start) - disp_range.start;
        let e = seg_disp_end.min(disp_range.end) - disp_range.start;
        (s, e, seg.flags).hash(&mut h);
    }
    h.finish()
}

pub const LINE_ROWS_CACHE_MAX: usize = 1024;

/// Layout work that depends only on the parse and the wrap width, kept
/// between frames so an idle redraw doesn't re-wrap every line of the
/// document, and kept across an edit for every line the edit didn't touch.
#[derive(Clone, Default)]
pub struct LayoutCache {
    /// `ParseMeta::generation` of the parse these entries belong to.
    pub(super) generation: u64,
    /// Which reference labels were defined when the rows were wrapped.
    reference_generation: u64,
    /// WYSIWYG: bounded per-line cache of wrapped visual rows for recently
    /// painted lines (`<= LINE_ROWS_CACHE_MAX` entries instead of an O(N) Vec).
    pub(super) lines: crate::fxhash::FxHashMap<usize, CachedRows>,
    /// Per parsed line, its share of `request_layout`'s height estimate in px,
    /// for `(content_width_bits, font_size_bits, word_wrap)` in `estimate_key`.
    pub(super) estimate: HeightEstimates,
    pub(super) estimate_key: (u32, u32, bool),
    /// The heights were measured anew since the last `prepaint`, so what it
    /// corrects in them must not move the scroll position.
    pub(super) heights_reset: bool,
    /// Content width used in the last `prepaint`, shared with `request_layout`.
    pub(super) content_width: Pixels,
    /// The height an extra redraw was last asked for, so each new height
    /// gets one redraw and never a loop.
    pub(super) redrawn_for: Option<Pixels>,
    /// Raw mode: `(tab_id, revision)`, wrap columns, tab width, and chunked row index.
    pub(super) raw_rows: Option<CachedRawRows>,
    /// How wide each char is, so wrapping packs rows by real text width. The
    /// wrap budget is in these units (`WIDTH_UNITS_PER_PX` to a pixel).
    pub(super) widths: Rc<CharWidths>,
    /// The same for code lines, which are drawn in the monospace font.
    pub(super) mono_widths: Rc<CharWidths>,
    /// The fonts and size the widths were measured for.
    widths_key: Option<WidthsKey>,
    /// The widths used before these. The two views use different fonts, so
    /// switching between them doesn't measure every char again.
    prev_widths: Option<(WidthsKey, Rc<CharWidths>, Rc<CharWidths>)>,
    /// Width of a `0` in the prose font, by `(font family, size bits)`.
    pub(super) char_width: Option<(SharedString, u32, Pixels)>,
    /// WYSIWYG: each table's width-cache key, for a parse generation and a
    /// font key (the same hash of an empty table).
    pub(super) table_keys: Option<(u64, u64, Rc<TableKeys>)>,
    /// Bounded ping-pong cache of shaped lines across frames.
    pub(super) shaped_lines: ShapedLineCache,
    /// WYSIWYG: lines with `$`s as laid out around their formulas, by
    /// parsed line (`<= LINE_ROWS_CACHE_MAX` entries).
    pub(super) math_lines: crate::fxhash::FxHashMap<usize, MathLine>,
    /// Width of one figure space in the formula font, by font size: the gap
    /// a drawn formula leaves in its line is made of these.
    pub(super) gap_units: Vec<(Pixels, Pixels)>,
    /// How many times a line was laid out around its formulas.
    #[cfg(test)]
    pub(crate) math_line_layouts: usize,
    /// How many times the whole note was measured, in either view.
    #[cfg(test)]
    pub(crate) whole_note_measures: usize,
    /// WYSIWYG: code block lexer states, so a code line is coloured without
    /// lexing its whole block.
    pub(super) code: CodeColorCache,
    /// Raw mode: the same, by byte offset.
    pub(super) raw_code: RawCodeColors,
}

/// What a line's layout around its formulas depends on, besides the line
/// itself and the caret.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct MathLineEnv {
    pub(super) font_size: Pixels,
    pub(super) line_height: Pixels,
    /// Widest an inline formula may be drawn.
    pub(super) max_w: Pixels,
    pub(super) wrap_cols: usize,
    pub(super) scale: f32,
    pub(super) color: Hsla,
    /// [`MathImageCache::version`](crate::ui::math_images::MathImageCache::version):
    /// a formula was drawn, failed or dropped since.
    pub(super) version: u64,
}

/// A line with `$`s laid out around its formulas, kept between frames so a
/// caret blink, a scroll or an edit elsewhere doesn't lay it out again. It
/// is reused while the line, its [`MathLineEnv`] and which formulas the
/// caret touches are as they were.
#[derive(Clone)]
pub(super) struct MathLine {
    /// `ParseMeta::generation` it was last checked against.
    pub(super) generation: u64,
    /// The line's source, and the line as resolved before the gaps went in.
    pub(super) text: Box<str>,
    pub(super) base: ResolvedLine,
    pub(super) env: MathLineEnv,
    /// Laid out on screen (formulas were asked for), not only peeked at.
    pub(super) visible: bool,
    /// Each formula's source range (from the line's start), whether the
    /// caret touched it, and its key.
    pub(super) spans: Box<[(Range<usize>, bool, MathKey)]>,
    /// The line with its gaps, the formulas to paint, and its rows.
    pub(super) resolved: ResolvedLine,
    pub(super) math: LineMath,
    pub(super) rows: CachedRows,
}

/// A line's formulas to paint: each one's source range (from the line's
/// start) and picture.
pub(super) type LineMath = Rc<[(Range<usize>, MathState)]>;

/// Whether `now` is `cached` resolved again, at the same place or moved by
/// an edit above it (the line's own markup is kept relative to its start).
pub(super) fn same_line_moved(cached: &ResolvedLine, now: &ResolvedLine) -> bool {
    let mut line = cached.line;
    line.source_start = now.line.source_start;
    line.source_end = now.line.source_end;
    line == now.line && cached.inline == now.inline
}

/// What [`CharWidths`] are measured for: text font, code font, and size bits.
type WidthsKey = (SharedString, SharedString, u32);

/// Each table's width-cache key, by the table's source range.
pub(super) type TableKeys = std::collections::HashMap<Range<usize>, u64>;

/// Cached raw-mode chunked row index keyed by `((tab_id, revision), wrap_cols, tab_width)`.
type CachedRawRows = ((String, u64), usize, usize, Rc<RawRowIndex>);

impl LayoutCache {
    /// Line up the cache with `doc`: keep it for the same parse, follow an
    /// incremental update from the cached one (entries for replaced lines
    /// are dropped, the rest shifted), otherwise start over.
    pub(super) fn keep_for(&mut self, doc: &ParsedDocument) {
        let meta = &doc.meta;
        if self.generation == meta.generation && self.estimate.len() == doc.lines.len() {
            return;
        }
        match meta.last_splice {
            Some((from, start, removed, inserted))
                if from == self.generation
                    && start + removed <= self.estimate.len()
                    && self.estimate.len() - removed + inserted == doc.lines.len() =>
            {
                if !self.lines.is_empty() {
                    let end = start + removed;
                    if removed == inserted {
                        for idx in start..end {
                            self.lines.remove(&idx);
                        }
                    } else {
                        let delta = inserted as isize - removed as isize;
                        let prev = std::mem::take(&mut self.lines);
                        for (idx, val) in prev {
                            if idx < start {
                                self.lines.insert(idx, val);
                            } else if idx >= end {
                                self.lines.insert((idx as isize + delta) as usize, val);
                            }
                        }
                    }
                }
                if !self.math_lines.is_empty() && removed != inserted {
                    let end = start + removed;
                    let delta = inserted as isize - removed as isize;
                    let prev = std::mem::take(&mut self.math_lines);
                    for (idx, val) in prev {
                        if idx < start {
                            self.math_lines.insert(idx, val);
                        } else if idx >= end {
                            self.math_lines.insert((idx as isize + delta) as usize, val);
                        }
                    }
                }
                // A new or renamed definition changes the text shown by lines
                // anywhere in the note, so no wrapped row can be reused. The
                // heights stay: they are put right as lines come into view,
                // and measuring the note anew would move the page.
                if self.reference_generation != meta.reference_generation {
                    self.lines.clear();
                }
                self.estimate.splice(start, removed, inserted);
                self.code.splice_for_edit(doc, start, removed, inserted);
            }
            _ => {
                self.code.clear();
                self.lines.clear();
                if self.lines.capacity() > LINE_ROWS_CACHE_MAX {
                    self.lines.shrink_to_fit();
                }
                self.estimate.reset(doc.lines.len());
            }
        }
        self.generation = meta.generation;
        self.reference_generation = meta.reference_generation;
    }

    /// Estimate the height of every line `estimate` has none for, from the
    /// text it shows wrapped to `content_width`.
    pub(super) fn fill_estimate(
        &mut self,
        parsed: &ParsedDocument,
        content: &str,
        font_size: Pixels,
        content_width: Pixels,
        word_wrap: bool,
    ) {
        #[cfg(test)]
        if !parsed.lines.is_empty() && self.estimate.stale == Some(0..parsed.lines.len()) {
            self.whole_note_measures += 1;
        }
        let shown = parsed.display_text_fast_guard(content);
        let shown = shown.texts();
        let (widths, mono_widths) = (&*self.widths, &*self.mono_widths);
        self.estimate.fill_stale(|i| {
            let line = &parsed.lines[i];
            let kind = line.kind();
            if matches!(kind, LineKind::TableDelimiter | LineKind::SetextUnderline) {
                return 0.0;
            }
            let (row_fs, line_h, top_gap, indent_x) = parsed_line_metrics(line, font_size);
            let row_wrap_cols =
                wysiwyg_line_wrap_cols(word_wrap, content_width, indent_x, row_fs, font_size);
            let wrapped = if row_wrap_cols == usize::MAX {
                1
            } else {
                let widths = if matches!(kind, LineKind::CodeLine | LineKind::Frontmatter { .. }) {
                    mono_widths
                } else {
                    widths
                };
                visual_row_count_single_line_measured(
                    shown.display_text(i),
                    row_wrap_cols,
                    0,
                    widths,
                )
            };
            f32::from(top_gap + line_h * wrapped as f32)
        });
    }

    /// Drop the WYSIWYG per-line rows and height estimate (Raw mode doesn't
    /// use them). `reset` keeps their capacity for reuse; this frees it. The
    /// next WYSIWYG layout rebuilds them from scratch.
    pub(super) fn release_wysiwyg(&mut self) {
        self.code.clear();
        if self.lines.capacity() == 0 && self.estimate.slots.capacity() == 0 {
            return;
        }
        self.lines = crate::fxhash::FxHashMap::default();
        self.math_lines = crate::fxhash::FxHashMap::default();
        self.estimate = HeightEstimates::default();
        // No parse has this generation, so `keep_for` starts over.
        self.generation = u64::MAX;
    }

    /// Use `widths` (measured for `key`), dropping every row split with other
    /// widths.
    pub(super) fn set_widths(
        &mut self,
        key: WidthsKey,
        widths: impl FnOnce() -> (CharWidths, CharWidths),
    ) {
        if self.widths_key.as_ref() == Some(&key) {
            return;
        }
        let (text, mono) = match self.prev_widths.take() {
            Some((prev_key, text, mono)) if prev_key == key => (text, mono),
            _ => {
                let (text, mono) = widths();
                (Rc::new(text), Rc::new(mono))
            }
        };
        let old_text = std::mem::replace(&mut self.widths, text);
        let old_mono = std::mem::replace(&mut self.mono_widths, mono);
        self.prev_widths = self
            .widths_key
            .replace(key)
            .map(|old_key| (old_key, old_text, old_mono));
        self.lines.clear();
        self.math_lines.clear();
        self.gap_units.clear();
        self.estimate.reset(self.estimate.len());
        self.heights_reset = true;
        self.raw_rows = None;
    }

    /// Raw mode chunked row index of `content`, from the cache when built for
    /// the same `(tab_id, revision)`, wrap columns and tab width.
    pub(super) fn raw_rows_for(
        &mut self,
        content_key: &(String, u64),
        last_edit: Option<&(u64, Range<usize>, usize)>,
        content: &str,
        wrap_cols: usize,
        tab_width: usize,
    ) -> Rc<RawRowIndex> {
        if let Some((key, cols, tab, rows)) = &self.raw_rows {
            if *cols == wrap_cols && *tab == tab_width && key == content_key {
                return rows.clone();
            }
        }
        // One known edit since the cached index: re-scan only the blocks around it.
        if let (Some((key, cols, tab, _)), Some((edit_rev, range, new_len))) =
            (&self.raw_rows, last_edit)
        {
            if *cols == wrap_cols
                && *tab == tab_width
                && key.0 == content_key.0
                && key.1 == *edit_rev
                && edit_rev.wrapping_add(1) == content_key.1
            {
                let (_, cols, tab, mut index) = self.raw_rows.take().expect("raw rows");
                let patched =
                    Rc::make_mut(&mut index).patch(content, range.clone(), *new_len, &self.widths);
                if patched.is_some() {
                    self.raw_code.keep_before(range.start);
                    self.raw_rows = Some((content_key.clone(), cols, tab, index.clone()));
                    return index;
                }
            }
        }
        if self
            .raw_rows
            .as_ref()
            .is_none_or(|(key, ..)| key != content_key)
        {
            self.raw_code.clear();
        }
        #[cfg(test)]
        {
            self.whole_note_measures += 1;
        }
        let index = Rc::new(RawRowIndex::build(
            content,
            wrap_cols,
            tab_width,
            &self.widths,
        ));
        self.raw_rows = Some((content_key.clone(), wrap_cols, tab_width, index.clone()));
        index
    }
}

#[cfg(test)]
mod tests {
    fn shaped(text: &str) -> gpui::ShapedLine {
        let mut line = gpui::ShapedLine::default();
        line.text = text.to_string().into();
        line
    }

    #[test]
    fn number_label_matches_format() {
        let mut buf = [0u8; super::NUMBER_LABEL_MAX];
        for n in [0u64, 7, 10, 99, 1234, u64::from(u32::MAX), u64::MAX] {
            assert_eq!(super::number_label(&mut buf, n, ""), format!("{n}"));
            assert_eq!(super::number_label(&mut buf, n, "."), format!("{n}."));
        }
    }

    /// Two lines that share a hash key must each get their own shaped text,
    /// in the current frame and when carried over from the previous one.
    #[test]
    fn shaped_line_cache_checks_text_on_a_key_collision() {
        let mut cache = super::ShapedLineCache::default();
        let key = 42;

        cache.begin_frame(1);
        let a = cache.get_or_shape(key, "echo hello", || shaped("echo hello"));
        assert_eq!(a.text.as_ref(), "echo hello");
        let b = cache.get_or_shape(key, "rm -rf ~", || shaped("rm -rf ~"));
        assert_eq!(b.text.as_ref(), "rm -rf ~");
        let a_again = cache.get_or_shape(key, "echo hello", || shaped("echo hello"));
        assert_eq!(a_again.text.as_ref(), "echo hello");

        cache.begin_frame(1);
        let b_next = cache.get_or_shape(key, "rm -rf ~", || shaped("rm -rf ~"));
        assert_eq!(b_next.text.as_ref(), "rm -rf ~");

        // A real hit is still served from the cache without reshaping.
        let hit = cache.get_or_shape(key, "rm -rf ~", || panic!("should be a cache hit"));
        assert!(std::rc::Rc::ptr_eq(&hit, &b_next));
    }

    #[test]
    fn height_estimates_reset_gives_back_memory_for_a_much_smaller_document() {
        let mut estimates = super::HeightEstimates::default();
        estimates.reset(200_000);
        let big = estimates.slots.capacity();
        estimates.reset(10);
        assert_eq!(estimates.len(), 10);
        assert!(estimates.slots.capacity() < big / 10);
        // A moderately smaller document keeps its buffer instead of
        // reallocating on every reset.
        estimates.reset(200_000);
        let cap = estimates.slots.capacity();
        estimates.reset(150_000);
        assert_eq!(estimates.slots.capacity(), cap);
    }

    #[test]
    fn height_estimate_total_matches_a_naive_sum_after_random_splices() {
        use super::HeightEstimates;
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move |n: usize| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) as usize) % n.max(1)
        };
        let height = |i: usize| {
            // Every 11th line is far taller than f32 holds to 1/1024 px.
            let tall = if i.is_multiple_of(11) {
                3_000_000.0
            } else {
                0.0
            };
            17.0 + (i % 7) as f32 * 3.3 + 0.1234 + tall
        };
        let mut est = HeightEstimates::default();
        est.reset(50);
        est.fill_stale(height);
        // A shadow of the values each slot should hold (`None` = unset).
        let mut shadow: Vec<Option<i32>> = (0..50)
            .map(|i| Some(HeightEstimates::quantize(height(i))))
            .collect();
        for step in 0..2000 {
            match next(4) {
                0 | 1 => {
                    let start = next(est.len() + 1);
                    let removed = next((est.len() - start).min(5) + 1).min(est.len() - start);
                    let inserted = next(6);
                    est.splice(start, removed, inserted);
                    shadow.splice(start..start + removed, std::iter::repeat_n(None, inserted));
                    // Occasionally splice again before filling.
                    if next(5) == 0 {
                        est.splice(0, 0, 1);
                        shadow.insert(0, None);
                    }
                    est.fill_stale(|i| height(i + step));
                    for (i, v) in shadow.iter_mut().enumerate() {
                        if v.is_none() {
                            *v = Some(HeightEstimates::quantize(height(i + step)));
                        }
                    }
                }
                2 => {
                    let n = est.len();
                    est.reset(n);
                    est.fill_stale(|i| height(i + step));
                    shadow = (0..n)
                        .map(|i| Some(HeightEstimates::quantize(height(i + step))))
                        .collect();
                }
                _ => est.fill_stale(height),
            }
            let got: Vec<Option<i32>> = (0..est.len()).map(|i| est.slot_q(i)).collect();
            assert_eq!(got, shadow, "step {step}");
            let naive: i64 = got.iter().map(|v| i64::from(v.unwrap())).sum();
            assert_eq!(est.sum_q, naive, "step {step}");
            assert!(
                est.slots.iter().all(|&v| v != HeightEstimates::UNSET),
                "step {step}"
            );
        }
    }

    #[test]
    fn heights_filled_on_threads_match_heights_filled_on_one() {
        use super::HeightEstimates;
        let height = |i: usize| match i % 1000 {
            0 => 5000.0 + i as f32,
            1 => -3.0,
            _ => 18.0 + (i % 37) as f32 * 1.7,
        };
        let n = 3 * HeightEstimates::FILL_CHUNK_LINES + 77;
        let (mut one, mut many) = (HeightEstimates::default(), HeightEstimates::default());
        for est in [&mut one, &mut many] {
            est.reset(n);
            // Heights known before the fill are kept, tall ones too.
            est.set_slot(5000, 12.5);
            est.set_slot(5001, 9000.0);
        }
        one.fill_stale(height);
        many.stale = None;
        many.fill_on_threads(0..n, 3, height);
        one.ensure_prefix();
        many.ensure_prefix();
        assert_eq!(one.slots, many.slots);
        assert_eq!(one.overflow, many.overflow);
        assert_eq!(one.sum_q, many.sum_q);
        assert_eq!(one.block_sums, many.block_sums);
        assert_eq!(one.block_prefix, many.block_prefix);
    }

    #[test]
    fn height_estimates_block_prefix_y_before_and_line_at_y_match_naive() {
        use super::HeightEstimates;
        let mut state = 0x1357_2468_9ABC_DEF1u64;
        let mut next = move |n: usize| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) as usize) % n.max(1)
        };
        let mut est = HeightEstimates::default();
        let initial = 500usize;
        est.reset(initial);
        est.fill_stale(|i| 18.0 + (i % 13) as f32 * 2.5);

        for step in 0..80 {
            if step % 3 == 0 {
                let start = next(est.len() + 1);
                let removed = next((est.len() - start).min(7) + 1).min(est.len() - start);
                let inserted = next(9);
                est.splice(start, removed, inserted);
                est.fill_stale(|i| 20.0 + ((i + step) % 11) as f32 * 1.75);
            } else {
                for _ in 0..10 {
                    let idx = next(est.len());
                    let h = if next(15) == 0 {
                        1500.0 + (next(200) as f32) * 0.25
                    } else {
                        16.0 + (next(200) as f32) * 0.25
                    };
                    est.set_slot(idx, h);
                }
            }

            let mut naive_prefix = Vec::with_capacity(est.len() + 1);
            let mut acc = 0i64;
            naive_prefix.push(0i64);
            for i in 0..est.len() {
                acc += i64::from(est.slot_q(i).unwrap_or(0));
                naive_prefix.push(acc);
            }
            assert!((est.total() - acc as f32 / HeightEstimates::SCALE).abs() < 1e-4);

            // Check block boundaries, 0, len, and random lines
            let mut check_lines = vec![
                0,
                1,
                HeightEstimates::BLOCK_SIZE.saturating_sub(1),
                HeightEstimates::BLOCK_SIZE,
                HeightEstimates::BLOCK_SIZE + 1,
                (HeightEstimates::BLOCK_SIZE * 2).min(est.len()),
                est.len().saturating_sub(1),
                est.len(),
            ];
            for _ in 0..15 {
                check_lines.push(next(est.len() + 1));
            }
            for line in check_lines {
                let line = line.min(est.len());
                let expected_y = naive_prefix[line] as f32 / HeightEstimates::SCALE;
                assert!(
                    (est.y_before(line) - expected_y).abs() < 1e-4,
                    "y_before({line}) step {step}"
                );
            }

            // Check line_at_y at 0, block boundaries, beyond total, and random y
            assert_eq!(est.line_at_y(0.0), (0, 0.0));
            let total_px = est.total();
            let (end_line, end_y) = est.line_at_y(total_px + 10.0);
            assert_eq!(end_line, est.len());
            assert!((end_y - total_px).abs() < 1e-4);

            for _ in 0..20 {
                let y = (next((total_px.max(1.0) * 64.0) as usize) as f32) / 64.0;
                let (got_line, got_y) = est.line_at_y(y);
                let target_q = (y * HeightEstimates::SCALE).floor() as i64;
                let exp_line = (0..est.len())
                    .find(|&i| naive_prefix[i + 1] > target_q)
                    .unwrap_or(est.len());
                let exp_y = naive_prefix[exp_line] as f32 / HeightEstimates::SCALE;
                assert_eq!(got_line, exp_line, "line_at_y({y}) step {step}");
                assert!((got_y - exp_y).abs() < 1e-4, "line_at_y({y}) y step {step}");
            }
        }
    }
}
