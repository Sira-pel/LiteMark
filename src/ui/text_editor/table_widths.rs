//! Column widths of a table, and what is kept of its measured cells, row
//! heights and wrapped lines between frames.

use std::ops::Range;
use std::rc::Rc;

use gpui::{px, Hsla, Pixels, ShapedLine};

use super::EditorColors;
use crate::markdown::{LineRange, ParsedDocument, ResolvedLine};

pub const WRAPPED_CELL_CACHE_MAX: usize = 2048;

pub type WrappedCellLines = Rc<[(usize, usize, Rc<ShapedLine>)]>;

/// Measured tables, keyed by `table_width_key` (the table's text and fonts).
/// Not keyed by byte range: an edit above a table moves its range without
/// changing it, and must not force it to be measured and shaped again.
#[derive(Clone, Default)]
pub struct TableWidthCache {
    /// A definition outside a table can change the text visible in its cells.
    reference_generation: u64,
    pub entries: std::collections::HashMap<u64, TableWidthEntry>,
    /// Measured width of one cell, keyed by `table_cell_key`. An edit in one
    /// cell changes the table's key but leaves every other cell's entry, so
    /// column widths are re-measured for the edited cell only.
    pub cell_widths: std::collections::HashMap<u64, Pixels>,
    /// Height of one row, keyed by `table_row_key` (its text and the column
    /// widths it was wrapped to). Lets rows away from the caret and outside
    /// the shaping band skip shaping even right after an edit.
    pub row_heights: std::collections::HashMap<u64, Pixels>,
    /// Cached wrapped lines of a table cell: `(d_start, d_end, Rc<ShapedLine>)`.
    /// Never stores `RowOffsetMap` (whose absolute offsets shift across edits
    /// above the table).
    pub wrapped_cells: std::collections::HashMap<u64, WrappedCellLines>,
    /// Environment hash `(fonts, font_size, scale_factor, colors)` for
    /// `wrapped_cells`; when it changes (theme toggle, zoom, DPI),
    /// `wrapped_cells` is cleared immediately so stale shaped lines are freed.
    pub wrapped_env: u64,
}

impl TableWidthCache {
    pub(super) fn keep_for(&mut self, doc: &ParsedDocument) {
        if self.reference_generation != doc.meta.reference_generation {
            self.clear_and_shrink();
            self.reference_generation = doc.meta.reference_generation;
        }
    }

    pub fn clear_and_shrink(&mut self) {
        if !self.entries.is_empty() || self.entries.capacity() > 0 {
            self.entries.clear();
            self.entries.shrink_to_fit();
        }
        if !self.cell_widths.is_empty() || self.cell_widths.capacity() > 0 {
            self.cell_widths.clear();
            self.cell_widths.shrink_to_fit();
        }
        if !self.row_heights.is_empty() || self.row_heights.capacity() > 0 {
            self.row_heights.clear();
            self.row_heights.shrink_to_fit();
        }
        if !self.wrapped_cells.is_empty() || self.wrapped_cells.capacity() > 0 {
            self.wrapped_cells.clear();
            self.wrapped_cells.shrink_to_fit();
        }
        self.wrapped_env = 0;
    }
}

/// Key for one cell's measured width: its text, the hidden markup inside it
/// (relative to the cell), and the font and size it's drawn in.
pub(super) fn table_cell_key(
    raw: &str,
    cell_start: usize,
    line_start: usize,
    hidden: &[LineRange],
    font: &str,
    mono_font: &str,
    font_size: Pixels,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    raw.hash(&mut hasher);
    let cell_end = cell_start + raw.len();
    for &h in hidden {
        let range = h.to_abs(line_start);
        if range.end > cell_start && range.start < cell_end {
            (
                range.start.saturating_sub(cell_start),
                range.end.min(cell_end) - cell_start,
            )
                .hash(&mut hasher);
        }
    }
    font.hash(&mut hasher);
    mono_font.hash(&mut hasher);
    f32::from(font_size).to_bits().hash(&mut hasher);
    hasher.finish()
}

/// Key for one row's height: its text and hidden markup (relative to the
/// row), the column widths it wraps to, and the font and size.
#[allow(clippy::too_many_arguments)]
pub(super) fn table_row_key(
    raw: &str,
    row_start: usize,
    line_start: usize,
    hidden: &[LineRange],
    col_widths: &[Pixels],
    font: &str,
    mono_font: &str,
    font_size: Pixels,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    table_cell_key(
        raw, row_start, line_start, hidden, font, mono_font, font_size,
    )
    .hash(&mut hasher);
    for width in col_widths {
        f32::from(*width).to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

pub(super) fn hash_hsla(c: Hsla, hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    [c.h.to_bits(), c.s.to_bits(), c.l.to_bits(), c.a.to_bits()].hash(hasher);
}

pub(super) fn table_wrapped_env_hash(
    font: &str,
    mono_font: &str,
    font_size: Pixels,
    scale_factor: f32,
    colors: &EditorColors,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    font.hash(&mut hasher);
    mono_font.hash(&mut hasher);
    f32::from(font_size).to_bits().hash(&mut hasher);
    scale_factor.to_bits().hash(&mut hasher);
    hash_hsla(colors.text_color, &mut hasher);
    hash_hsla(colors.strong_color, &mut hasher);
    hash_hsla(colors.muted_color, &mut hasher);
    hash_hsla(colors.h1_color, &mut hasher);
    hash_hsla(colors.h2_color, &mut hasher);
    hash_hsla(colors.code_color, &mut hasher);
    hash_hsla(colors.code_bg, &mut hasher);
    hash_hsla(colors.highlight_bg, &mut hasher);
    hash_hsla(colors.link_color, &mut hasher);
    hash_hsla(colors.border_color, &mut hasher);
    hasher.finish()
}

pub(super) fn table_wrapped_cell_key(
    raw: &str,
    cell_range: &Range<usize>,
    parsed_line: &ResolvedLine,
    is_header: bool,
    row_font_size: Pixels,
    avail_inner: Pixels,
    env_hash: u64,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    env_hash.hash(&mut hasher);
    is_header.hash(&mut hasher);
    f32::from(row_font_size).to_bits().hash(&mut hasher);
    f32::from(avail_inner).to_bits().hash(&mut hasher);
    raw.hash(&mut hasher);
    let line_start = parsed_line.source_start();
    let cell_start = cell_range.start;
    let cell_end = cell_range.end;
    let mut hidden_scratch = [LineRange::new(0, 0); 1];
    for &h in parsed_line.hidden_ranges_slice(&mut hidden_scratch) {
        let r = h.to_abs(line_start);
        if r.end > cell_start && r.start < cell_end {
            (
                r.start.saturating_sub(cell_start),
                r.end.min(cell_end) - cell_start,
            )
                .hash(&mut hasher);
        }
    }
    for seg in parsed_line.styled_segments() {
        let r = seg.source(line_start);
        if r.end > cell_start && r.start < cell_end {
            (
                r.start.saturating_sub(cell_start),
                r.end.min(cell_end) - cell_start,
                seg.flags,
            )
                .hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// Content width, column widths, and the row heights of the last frame that
/// shaped the whole table.
pub type TableWidthEntry = (Pixels, Vec<Pixels>, Vec<Pixels>);

/// Cache key for a table's measured column widths: they depend on the text
/// and on the fonts used to draw it. Hashed in place so a redraw does not
/// copy the table's text.
pub(super) fn table_width_key(
    table_text: &str,
    font: &str,
    mono_font: &str,
    font_size: Pixels,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    table_text.hash(&mut hasher);
    font.hash(&mut hasher);
    mono_font.hash(&mut hasher);
    f32::from(font_size).to_bits().hash(&mut hasher);
    hasher.finish()
}

/// Horizontal padding inside a table cell, on each side. Shared by column
/// sizing and cell drawing so the gap before and after the text stays equal.
pub const TABLE_CELL_PAD_X: Pixels = px(12.0);

/// Spare width added to a fitted column so float rounding never makes the
/// text just miss its own column and wrap.
const TABLE_FIT_SLACK: Pixels = px(0.5);

/// `measure` returns the real drawn text width of one cell of `line`.
pub fn compute_table_column_widths(
    parsed: &ParsedDocument,
    table_lines: &[usize],
    content_width: Pixels,
    measure: &mut dyn FnMut(usize, &Range<usize>) -> Pixels,
) -> Vec<Pixels> {
    if table_lines.is_empty() {
        return Vec::new();
    }
    let num_cols = table_lines
        .iter()
        .find_map(|&idx| {
            parsed
                .lines
                .get(idx)
                .and_then(|line| parsed.table_row_ref(line))
                .map(|row| row.col_count())
        })
        .unwrap_or(0);
    if num_cols == 0 {
        return Vec::new();
    }

    let target_table_w = content_width.max(px(1.0));
    let num_cols_f32 = num_cols as f32;
    // Start every column at an equal share of the editor width
    let equal_share = target_table_w / num_cols_f32;
    // Sensible min column width is 48px, but shrink as needed to keep table within editor width
    let min_col_w = (px(48.0)).min(equal_share);
    let pad_x = TABLE_CELL_PAD_X;

    // Measure natural content width for each column (minimum needed to avoid wrapping)
    let mut natural_w = vec![min_col_w; num_cols];
    for &idx in table_lines {
        if let Some(row) = parsed
            .lines
            .get(idx)
            .and_then(|line| parsed.table_row_ref(line))
        {
            for (col_idx, cell_range) in row.cells().enumerate().take(num_cols) {
                let text_w = measure(idx, &cell_range);
                let needed = (text_w + pad_x * 2.0 + TABLE_FIT_SLACK).max(min_col_w);
                if needed > natural_w[col_idx] {
                    natural_w[col_idx] = needed;
                }
            }
        }
    }

    // Start each column at equal share
    let mut widths = vec![equal_share; num_cols];

    // Identify expanding columns (content doesn't fit in equal share) and donor columns (spare room)
    // A column's floor is what its content needs (or min_col_w), but at most equal_share
    // A donor column can only shrink down to natural_w[c].max(min_col_w) without causing its content to wrap.
    let mut total_wanted = px(0.0);
    let mut total_spare = px(0.0);
    for &w in &natural_w {
        if w > equal_share {
            total_wanted += w - equal_share;
        } else {
            let floor = w.max(min_col_w);
            total_spare += equal_share - floor;
        }
    }

    if total_wanted > px(0.0) && total_spare > px(0.0) {
        let extra_to_transfer = total_wanted.min(total_spare);

        // 1. Take extra_to_transfer evenly from donor columns
        let mut remaining_reduction = extra_to_transfer;
        while remaining_reduction > px(0.01) {
            let active_donors: Vec<usize> = (0..num_cols)
                .filter(|&c| widths[c] > natural_w[c].max(min_col_w))
                .collect();
            if active_donors.is_empty() {
                break;
            }
            let fair_reduction = remaining_reduction / (active_donors.len() as f32);
            let mut reduced_this_round = px(0.0);
            for &c in &active_donors {
                let floor = natural_w[c].max(min_col_w);
                let can_give = widths[c] - floor;
                let take = fair_reduction.min(can_give).min(remaining_reduction);
                widths[c] -= take;
                reduced_this_round += take;
            }
            if reduced_this_round <= px(0.001) {
                break;
            }
            remaining_reduction = (remaining_reduction - reduced_this_round).max(px(0.0));
        }

        // 2. Give extra_to_transfer evenly to expanding columns
        let mut remaining_addition = extra_to_transfer;
        while remaining_addition > px(0.01) {
            let active_expanders: Vec<usize> = (0..num_cols)
                .filter(|&c| widths[c] < natural_w[c])
                .collect();
            if active_expanders.is_empty() {
                // If all expanders have reached natural_w, any remaining addition is split evenly among all expanders
                let extra_share = remaining_addition / (num_cols as f32);
                for w in &mut widths {
                    *w += extra_share;
                }
                break;
            }
            let fair_addition = remaining_addition / (active_expanders.len() as f32);
            let mut added_this_round = px(0.0);
            for &c in &active_expanders {
                let needed = natural_w[c] - widths[c];
                let give = fair_addition.min(needed).min(remaining_addition);
                widths[c] += give;
                added_this_round += give;
            }
            if added_this_round <= px(0.001) {
                break;
            }
            remaining_addition = (remaining_addition - added_this_round).max(px(0.0));
        }
    }

    // Ensure sum matches target_table_w exactly and no column is below min_col_w
    let sum_first_n_minus_1: Pixels = widths[..num_cols - 1]
        .iter()
        .copied()
        .fold(px(0.0), |acc, x| acc + x);
    let last_w = (target_table_w - sum_first_n_minus_1).max(min_col_w);
    widths[num_cols - 1] = last_w;

    // Final safety clamp: if sum exceeds target_table_w due to float precision, trim from largest
    let total_sum: Pixels = widths.iter().copied().fold(px(0.0), |acc, x| acc + x);
    if total_sum > target_table_w {
        let excess = total_sum - target_table_w;
        if let Some((max_idx, _)) = widths
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
        {
            widths[max_idx] = (widths[max_idx] - excess).max(min_col_w);
        }
    }

    widths
}

#[cfg(test)]
mod tests {
    use super::compute_table_column_widths;
    use crate::markdown::parse_document;
    use gpui::{px, Pixels};

    /// Proportional stand-in for the text system: narrow glyphs are cheaper than wide ones.
    fn fake_measure(content: &str) -> impl FnMut(usize, &std::ops::Range<usize>) -> Pixels + '_ {
        let content = content.to_string();
        move |_idx, range| {
            let text = content.get(range.clone()).unwrap_or("").trim();
            px(text
                .chars()
                .map(|c| match c {
                    'i' | 'l' | '1' | '.' | ' ' => 4.0,
                    c if crate::ui::str_display_width(&c.to_string()) == 2 => 16.0,
                    _ => 8.0,
                })
                .sum::<f32>())
        }
    }

    #[test]
    fn test_column_sizing_short_stays_narrow_long_shares_remaining() {
        let md = "| ID | Status | Description |\n| --- | --- | --- |\n| 1 | OK | A very long description text that needs much more space than the short ID or Status columns |";
        let doc = parse_document(md);
        let table_lines: Vec<usize> = (0..doc.lines.len()).collect();

        let widths =
            compute_table_column_widths(&doc, &table_lines, px(600.0), &mut fake_measure(md));
        assert_eq!(widths.len(), 3);

        // ID and Status columns should stay narrow (near minimum column width)
        assert!(
            widths[0] < px(80.0),
            "ID column should stay narrow, got {:?}",
            widths[0]
        );
        assert!(
            widths[1] < px(100.0),
            "Status column should stay narrow, got {:?}",
            widths[1]
        );

        // Description column should take the lion's share of the remaining width
        assert!(
            widths[2] > px(400.0),
            "Description column should take remaining width, got {:?}",
            widths[2]
        );

        // Total width matches target table width
        let total: Pixels = widths.iter().copied().fold(px(0.0), |acc, w| acc + w);
        assert!((total - px(600.0)).abs() < px(1.0));
    }

    #[test]
    fn test_column_sizing_cjk_emoji_and_empty() {
        let md = "| 姓名 | 状态 | 备注 | 空 |\n| --- | --- | --- | --- |\n| 张三 | 🚀🎉 | 中文内容与English | |";
        let doc = parse_document(md);
        let table_lines: Vec<usize> = (0..doc.lines.len()).collect();

        let widths =
            compute_table_column_widths(&doc, &table_lines, px(400.0), &mut fake_measure(md));
        assert_eq!(widths.len(), 4);

        // All columns should be at least minimum width (48px)
        for (i, w) in widths.iter().enumerate() {
            assert!(
                *w >= px(48.0),
                "Column {i} width {:?} is below min width",
                w
            );
        }

        // CJK/English column (备注) exceeds its 100px share and grows larger than short columns
        assert!(widths[2] > widths[0]);
        assert!(widths[0] >= widths[3]); // empty cell column is at minimum or floor
    }

    #[test]
    fn test_wide_table_many_columns_shrinks_minimum_and_stays_within_editor() {
        let mut header = String::from("|");
        let mut delim = String::from("|");
        let mut row = String::from("|");
        for i in 0..25 {
            header.push_str(&format!(" c{i} |"));
            delim.push_str("---|");
            row.push_str(&format!(" val{i} |"));
        }
        let md = format!("{header}\n{delim}\n{row}");
        let doc = parse_document(&md);
        let table_lines: Vec<usize> = (0..doc.lines.len()).collect();

        let target_w = px(500.0);
        let widths =
            compute_table_column_widths(&doc, &table_lines, target_w, &mut fake_measure(&md));
        assert_eq!(widths.len(), 25);

        // Sum of widths must not exceed editor width
        let total: Pixels = widths.iter().copied().fold(px(0.0), |acc, w| acc + w);
        assert!(
            (total - target_w).abs() < px(1.0),
            "Total table width {:?} should match editor width {:?}",
            total,
            target_w
        );

        // Minimum column width was shrunk from 48px to 20px so all 25 columns fit
        for (i, w) in widths.iter().enumerate() {
            assert!(
                *w <= px(30.0),
                "Column {i} width {:?} should be shrunk to fit within 500px",
                w
            );
        }
    }

    #[test]
    fn test_short_text_in_one_cell_does_not_move_borders() {
        let md_empty = "| | | |\n|---|---|---|\n| | | |";
        let doc_empty = parse_document(md_empty);
        let table_lines_empty: Vec<usize> = (0..doc_empty.lines.len()).collect();

        let target_w = px(600.0);
        let widths_empty = compute_table_column_widths(
            &doc_empty,
            &table_lines_empty,
            target_w,
            &mut fake_measure(md_empty),
        );
        assert_eq!(widths_empty.len(), 3);

        // Every column starts at an equal share (200px each)
        for (i, w) in widths_empty.iter().enumerate() {
            assert!(
                (*w - px(200.0)).abs() < px(1.0),
                "Empty table col {i} should be 200px, got {:?}",
                w
            );
        }

        // Typing short text ("Alice") in one cell fits within the 200px share,
        // so it does NOT move any column borders.
        let md_typed = "| Name | | |\n|---|---|---|\n| Alice | | |";
        let doc_typed = parse_document(md_typed);
        let table_lines_typed: Vec<usize> = (0..doc_typed.lines.len()).collect();

        let widths_typed = compute_table_column_widths(
            &doc_typed,
            &table_lines_typed,
            target_w,
            &mut fake_measure(md_typed),
        );
        assert_eq!(widths_typed.len(), 3);

        // Columns must still be exactly 200px each
        for (i, w) in widths_typed.iter().enumerate() {
            assert!(
                (*w - px(200.0)).abs() < px(1.0),
                "Short text in col 0 shouldn't move borders; col {i} should stay 200px, got {:?}",
                w
            );
        }
    }

    #[test]
    fn test_long_cell_grows_column_and_wraps_at_limit() {
        // Column 0 has very long text that cannot fit in the 200px share.
        // Columns 1 and 2 are empty.
        let long_text = "A".repeat(200);
        let md = format!("| {long_text} | | |\n|---|---|---|\n| val | | |");
        let doc = parse_document(&md);
        let table_lines: Vec<usize> = (0..doc.lines.len()).collect();

        let target_w = px(600.0);
        let widths =
            compute_table_column_widths(&doc, &table_lines, target_w, &mut fake_measure(&md));
        assert_eq!(widths.len(), 3);

        // Columns 1 and 2 gave up their spare room down to the minimum (48px)
        assert!(
            (widths[1] - px(48.0)).abs() < px(1.0),
            "Column 1 should shrink to min width (48px), got {:?}",
            widths[1]
        );
        assert!(
            (widths[2] - px(48.0)).abs() < px(1.0),
            "Column 2 should shrink to min width (48px), got {:?}",
            widths[2]
        );

        // Column 0 grew to take all remaining width (600 - 48 - 48 = 504px),
        // hitting the limit and staying within the editor width while wrapping.
        assert!(
            (widths[0] - px(504.0)).abs() < px(1.0),
            "Column 0 should grow to 504px, got {:?}",
            widths[0]
        );

        let total: Pixels = widths.iter().copied().fold(px(0.0), |acc, w| acc + w);
        assert!((total - target_w).abs() < px(1.0));
    }

    #[test]
    fn test_many_columns_still_fit() {
        // 30 columns on 600px width
        let mut header = String::from("|");
        let mut delim = String::from("|");
        let mut row = String::from("|");
        for i in 0..30 {
            header.push_str(&format!(" c{i} |"));
            delim.push_str("---|");
            row.push_str(&format!(" v{i} |"));
        }
        let md = format!("{header}\n{delim}\n{row}");
        let doc = parse_document(&md);
        let table_lines: Vec<usize> = (0..doc.lines.len()).collect();

        let target_w = px(600.0);
        let widths =
            compute_table_column_widths(&doc, &table_lines, target_w, &mut fake_measure(&md));
        assert_eq!(widths.len(), 30);

        // Each column gets equal share (600 / 30 = 20px)
        for (i, w) in widths.iter().enumerate() {
            assert!(
                (*w - px(20.0)).abs() < px(1.0),
                "Col {i} width should be 20px, got {:?}",
                w
            );
        }

        let total: Pixels = widths.iter().copied().fold(px(0.0), |acc, w| acc + w);
        assert!((total - target_w).abs() < px(1.0));
    }

    #[test]
    fn test_fitted_column_has_equal_gap_before_and_after_text() {
        // Column 1 outgrows its equal share; the others have spare room to donate.
        let md =
            "| a | A fairly long cell with some words | c |\n| --- | --- | --- |\n| x | y | z |";
        let doc = parse_document(md);
        let table_lines: Vec<usize> = (0..doc.lines.len()).collect();
        let target_w = px(500.0);
        let widths =
            compute_table_column_widths(&doc, &table_lines, target_w, &mut fake_measure(md));

        let mut measure = fake_measure(md);
        let mut widest = px(0.0);
        for &idx in &table_lines {
            if let Some(row) = doc.table_row_ref(&doc.lines[idx]) {
                widest = widest.max(measure(idx, &row.cell(1)));
            }
        }
        let equal_share = target_w / 3.0;
        assert!(
            widths[1] > equal_share,
            "column must have grown past its share"
        );

        let left_gap = super::TABLE_CELL_PAD_X;
        let right_gap = widths[1] - super::TABLE_CELL_PAD_X - widest;
        assert!(
            (f32::from(left_gap) - f32::from(right_gap)).abs() <= 1.0,
            "left gap {:?} and right gap {:?} must match",
            left_gap,
            right_gap
        );
        let total: Pixels = widths.iter().copied().fold(px(0.0), |a, b| a + b);
        assert!(total <= target_w + px(0.01));
    }
}
