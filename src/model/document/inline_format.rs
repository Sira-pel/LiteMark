//! Inline format toggles (bold, italic, code, links) on the selection or caret.

use super::*;

impl DocumentTab {
    #[cfg(test)]
    pub fn apply_format(&mut self, cmd: &str) {
        self.apply_format_in_mode(cmd, ViewMode::Raw);
    }

    pub fn apply_format_in_mode(&mut self, cmd: &str, mode: ViewMode) {
        // The hint is for this press only, whatever happens to it.
        let link_url = self.link_url_hint.take();
        if self.is_read_only() || !self.file_type.supports_markdown_features() {
            return;
        }
        // A format toggle is an undo boundary: pending span typing groups end
        // here so text typed after the toggle starts a new step.
        self.history.seal();

        // A picture is not text: bold, links, headings and the like would
        // wrap its Markdown and turn it into raw text.
        // Line formats (headings, lists, quotes, code blocks) rewrite the whole
        // line, so they never apply to a picture line. Inline formats only
        // stop when the picture itself is selected: with the caret beside it
        // they set up the text typed next.
        let sel = self.selection_range();
        if mode == ViewMode::Wysiwyg {
            let on_picture = self
                .picture_block_at(sel.start)
                .is_some_and(|block| sel.end <= block.end);
            let line_format = matches!(
                cmd,
                "h1" | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "ul"
                    | "ol"
                    | "checklist"
                    | "quote"
                    | "codeblock"
                    | "hr"
            );
            if on_picture && (line_format || !sel.is_empty()) {
                return;
            }
        }

        // 1. Block-level formats: h1, h2, h3, ul, ol, checklist, quote
        let block_target = match cmd {
            "h1" => Some(BlockFormatTarget::Heading(1)),
            "h2" => Some(BlockFormatTarget::Heading(2)),
            "h3" => Some(BlockFormatTarget::Heading(3)),
            "h4" => Some(BlockFormatTarget::Heading(4)),
            "h5" => Some(BlockFormatTarget::Heading(5)),
            "h6" => Some(BlockFormatTarget::Heading(6)),
            "ul" => Some(BlockFormatTarget::BulletList),
            "ol" => Some(BlockFormatTarget::OrderedList),
            "checklist" => Some(BlockFormatTarget::TaskList),
            "quote" => Some(BlockFormatTarget::Blockquote),
            _ => None,
        };
        if let Some(target) = block_target {
            self.toggle_block_lines(target);
            return;
        }

        // 2. Code block toggle (Ctrl+Shift+C)
        if cmd == "codeblock" {
            self.toggle_code_block();
            return;
        }

        // 3. Inline styling & Link: bold, italic, underline, strike, code, link
        let link_suffix = match &link_url {
            Some(url) => format!("]({url})"),
            None => "](https://)".to_string(),
        };
        let inline_spec = match cmd {
            "bold" => Some((InlineTagKind::Bold, "**", "**", "bold text")),
            "italic" => Some((InlineTagKind::Italic, "*", "*", "italic text")),
            "underline" => Some((InlineTagKind::Underline, "<u>", "</u>", "underlined")),
            "strike" => Some((InlineTagKind::Strike, "~~", "~~", "strikethrough")),
            "highlight" => Some((InlineTagKind::Highlight, "==", "==", "highlighted")),
            "code" => Some((InlineTagKind::Code, "`", "`", "code")),
            "link" => Some((InlineTagKind::Link, "[", link_suffix.as_str(), "link")),
            _ => None,
        };

        if let Some((tag_kind, prefix, suffix, placeholder)) = inline_spec {
            let mut range = self.selection_range();
            let parsed = self.parsed();

            // If selection is empty, check if cursor is on/inside a word or enclosed by raw delimiters
            if range.is_empty() {
                let cursor = range.start;

                let word_start = crate::model::text_ops::word_left(&self.content, cursor);
                let word_end = crate::model::text_ops::word_right(&self.content, cursor);
                let line_s = home_offset(&self.content, cursor);
                let line_e = parsed
                    .resolve_line_at_offset(cursor, &self.content)
                    .map(|line| visible_line_end(&line, self.view_mode))
                    .unwrap_or_else(|| line_end(&self.content, cursor));
                let w_start = word_start.max(line_s);
                let w_end = word_end.min(line_e);
                let touching_word = cursor > w_start
                    && cursor < w_end
                    && self.content[..cursor]
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_')
                    && self.content[cursor..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_');
                if touching_word && w_start < w_end {
                    let extent = crate::model::text_ops::word_extent(&self.content, cursor);
                    if self.content[extent.clone()]
                        .chars()
                        .any(|c| c.is_alphanumeric() || c == '_')
                    {
                        range = extent;
                    }
                }

                if range.is_empty() {
                    // Check if cursor is strictly inside an existing InlinePair of `tag_kind`
                    // (including multi-line pairs like `**line 1\nline 2**`).
                    if let Some(pair) = pair_refs_at(&self.content, &parsed, range.start)
                        .iter()
                        .rev()
                        .find(|p| {
                            p.kind == tag_kind
                                && range.start > p.open_delim.start
                                && range.end < span_close_end(&parsed, p)
                        })
                        .cloned()
                    {
                        let inner_text = self.content[pair.inner.clone()].to_string();
                        let edit_range = pair.open_delim.start..pair.close_delim.end;
                        // If the inner text is just the default unmodified placeholder and the user immediately toggled off,
                        // remove the placeholder too so pressing Ctrl+B twice on an empty spot leaves it empty!
                        if inner_text == placeholder && range == pair.inner {
                            let pos = pair.open_delim.start;
                            self.edit(edit_range, "");
                            self.caret.move_to(pos);
                            self.pending_formats = ActiveFormats::default();
                            self.refresh_cursor();
                            return;
                        }
                        if mode == ViewMode::Wysiwyg && tag_kind != InlineTagKind::Link {
                            // Word-style exit: the span stays formatted and the
                            // caret moves past the whole closing run so further
                            // typing is plain in the toggled format. Other
                            // formats stacked around the caret stay armed for
                            // the next letter, and a second press of the same
                            // toggle then disarms them. Links unwrap instead.
                            let mut pending = pending_formats_at_with_multiline(
                                &self.content,
                                &parsed,
                                range.start,
                            );
                            match tag_kind {
                                InlineTagKind::Bold => pending.bold = false,
                                InlineTagKind::Italic => pending.italic = false,
                                InlineTagKind::Underline => pending.underline = false,
                                InlineTagKind::Strike => pending.strike = false,
                                InlineTagKind::Highlight => pending.highlight = false,
                                InlineTagKind::Code => pending.code = false,
                                InlineTagKind::Link => {}
                            }
                            if range.start == pair.inner.start {
                                // At the very start of the text: step back
                                // before the opener instead of teleporting
                                // to the far end of the span.
                                let open = span_open_start(&parsed, &pair);
                                self.caret.move_to(floor_boundary(&self.content, open));
                            } else if range.start > pair.open_delim.start {
                                let group_end = span_close_end(&parsed, &pair);
                                self.caret.move_to(floor_boundary(&self.content, group_end));
                            }
                            self.pending_formats = pending;
                            self.refresh_cursor();
                            return;
                        }
                        let new_start = pair.open_delim.start;
                        let between =
                            self.content[pair.open_delim.end..pair.close_delim.start].to_string();
                        self.edit(edit_range, &between);
                        let rel = range
                            .start
                            .saturating_sub(pair.open_delim.end)
                            .min(between.len());
                        self.caret
                            .move_to(floor_boundary(&self.content, new_start + rel));
                        self.pending_formats = ActiveFormats::default();
                        self.refresh_cursor();
                        return;
                    }

                    // Check empty delimiters right around cursor, e.g. `**|**`
                    if outer_is_delimited(&self.content, cursor, cursor, prefix, suffix) {
                        let edit_range = (cursor - prefix.len())..(cursor + suffix.len());
                        let pos = cursor - prefix.len();
                        self.edit(edit_range, "");
                        self.caret.move_to(pos);
                        self.pending_formats = ActiveFormats::default();
                        self.refresh_cursor();
                        return;
                    }

                    if outer_is_delimited(&self.content, word_start, word_end, prefix, suffix) {
                        let core = self.content[word_start..word_end].to_string();
                        let edit_range = (word_start - prefix.len())..(word_end + suffix.len());
                        let new_start = word_start - prefix.len();
                        let new_end = new_start + core.len();
                        self.edit(edit_range, &core);
                        self.caret.range = new_start..new_end;
                        self.caret.reversed = false;
                        self.pending_formats = ActiveFormats::default();
                        self.refresh_cursor();
                        return;
                    }
                }
            }

            if range.is_empty() {
                // Caret on the opener: unwrap the span (Left to offset 0 of
                // `**Hello**` or `**line 1\nline 2**` then Ctrl+B must drop the markers).
                if let Some(pair) = pair_refs_at(&self.content, &parsed, range.start)
                    .iter()
                    .rev()
                    .find(|p| p.kind == tag_kind && range.start == p.open_delim.start)
                    .cloned()
                {
                    let between =
                        self.content[pair.open_delim.end..pair.close_delim.start].to_string();
                    let edit_range = pair.open_delim.start..pair.close_delim.end;
                    self.edit(edit_range, &between);
                    self.caret.move_to(pair.open_delim.start);
                    self.pending_formats = ActiveFormats::default();
                    self.refresh_cursor();
                    return;
                }

                // In WYSIWYG mode, toggling bold/italic/underline/strike/code at an empty cursor toggles pending_formats!
                if mode == ViewMode::Wysiwyg && tag_kind != InlineTagKind::Link {
                    match tag_kind {
                        InlineTagKind::Bold => {
                            self.pending_formats.bold = !self.pending_formats.bold
                        }
                        InlineTagKind::Italic => {
                            self.pending_formats.italic = !self.pending_formats.italic
                        }
                        InlineTagKind::Underline => {
                            self.pending_formats.underline = !self.pending_formats.underline
                        }
                        InlineTagKind::Strike => {
                            self.pending_formats.strike = !self.pending_formats.strike
                        }
                        InlineTagKind::Highlight => {
                            self.pending_formats.highlight = !self.pending_formats.highlight
                        }
                        InlineTagKind::Code => {
                            self.pending_formats.code = !self.pending_formats.code
                        }
                        InlineTagKind::Link => {}
                    }
                    self.refresh_cursor();
                    return;
                }

                // In Raw mode (or for Link), insert placeholder and select inner placeholder so a second press unwraps/removes it
                let snippet = format!("{}{}{}", prefix, placeholder, suffix);
                // Beside a picture the placeholder goes on a line of its own, or
                // it would join the picture's Markdown and break the picture.
                let mut at = range.start;
                let beside = if mode == ViewMode::Wysiwyg && range.is_empty() {
                    self.picture_block_at(range.start)
                } else {
                    None
                };
                if let Some(block) = beside {
                    let nl = self.line_break(block.start);
                    if range.start == block.start {
                        self.edit(block.start..block.start, &format!("{snippet}{nl}"));
                    } else {
                        self.edit(block.end..block.end, &format!("{nl}{snippet}"));
                        at = block.end + nl.len();
                    }
                } else {
                    self.edit(range.clone(), &snippet);
                }
                let range = at..at;
                let start = floor_boundary(&self.content, range.start + prefix.len());
                let end = floor_boundary(&self.content, start + placeholder.len());
                self.caret.range = start..end;
                self.caret.reversed = false;
                self.refresh_cursor();
                return;
            }

            // Non-empty selection: collect parts across table cells or lines separately
            let orig_cursor = if self.caret.range.is_empty() {
                Some(self.caret.range.start)
            } else {
                None
            };
            let orig_sel = range.clone();
            struct InlinePartInfo {
                range: Range<usize>,
                has_format: bool,
                edit_range: Range<usize>,
                unwrapped_text: String,
                wrapped_text: String,
                /// For a partial unformat, the new range of the selection's
                /// text after the surrounding span was split.
                split_inner: Option<Range<usize>>,
            }

            let mut candidate_ranges: Vec<Range<usize>> = Vec::new();

            for pline in parsed.lines_overlapping(range.clone()) {
                let line_start = range.start.max(pline.source_start());
                let line_end = range.end.min(pline.source_end());
                if line_start >= line_end {
                    continue;
                }
                match pline.kind() {
                    // Code block bodies show markers literally, so a select-all
                    // toggle leaves them alone like the fences around them.
                    LineKind::TableDelimiter
                    | LineKind::CodeFence { .. }
                    | LineKind::CodeLine
                    | LineKind::HorizontalRule
                    | LineKind::Frontmatter { .. } => {
                        continue;
                    }
                    LineKind::TableRow { .. } => {
                        if let Some(row) = parsed.table_row_ref(pline) {
                            let cell_ranges = if row.raw_cells_rel.is_empty() {
                                row.cells_rel
                            } else {
                                row.raw_cells_rel
                            };
                            for rel in cell_ranges {
                                let c_range = rel.to_abs(row.line_start);
                                let c_start = range.start.max(c_range.start);
                                let c_end = range.end.min(c_range.end);
                                if c_start >= c_end {
                                    continue;
                                }
                                let slice = &self.content[c_start..c_end];
                                let trimmed = slice.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                let lead = slice.len() - slice.trim_start().len();
                                let trail = slice.len() - slice.trim_end().len();
                                let part_start = c_start + lead;
                                let part_end = c_end - trail;
                                candidate_ranges.push(part_start..part_end);
                            }
                        }
                    }
                    _ => {
                        let content_start = pline.prefix_end().max(pline.source_start());
                        // A heading's closing-hash run (`# Title #`) is hidden
                        // syntax; wrapping it would make the `#` visible text.
                        let content_end = match pline.kind() {
                            LineKind::Heading { .. } => {
                                let text =
                                    self.content[pline.source()].trim_end_matches(['\n', '\r']);
                                crate::markdown::parser::atx_content_range(text)
                                    .map_or(pline.source_end(), |c| pline.source_start() + c.end)
                            }
                            _ => pline.source_end(),
                        };
                        let l_start = range.start.max(content_start);
                        let l_end = range.end.min(content_end);
                        if l_start >= l_end {
                            continue;
                        }
                        let slice = &self.content[l_start..l_end];
                        let trimmed = slice.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let lead = slice.len() - slice.trim_start().len();
                        let trail = slice.len() - slice.trim_end().len();
                        let part_start = l_start + lead;
                        let part_end = l_end - trail;
                        candidate_ranges.push(part_start..part_end);
                    }
                }
            }

            if candidate_ranges.is_empty() {
                return;
            }

            if tag_kind != InlineTagKind::Link {
                // Rewrite each line (or table cell) on its own so markers never
                // cross list, task, or quote prefixes. When the selection touches
                // a multi-line inline pair (e.g. `**line 1\nline 2**`), pull in
                // every line spanned by that pair so opening/closing markers stay
                // balanced and toggling off cleanly strips cross-line delimiters.
                struct RewriteItem {
                    selected: Option<Range<usize>>,
                    ml_cover: Option<Range<usize>>,
                    ml_skips: Vec<Range<usize>>,
                    ml_group: Option<usize>,
                }

                let first_line = parsed
                    .line_index_at(candidate_ranges.first().unwrap().start)
                    .unwrap_or(0);
                let last_end = candidate_ranges.last().unwrap().end;
                let last_start = candidate_ranges.last().unwrap().start;
                let last_line = parsed
                    .line_index_at(last_end.saturating_sub(1).max(last_start))
                    .unwrap_or(first_line);
                let all_ml_pairs: Vec<InlinePair> = parsed
                    .multiline_inline_pairs_for_lines(&self.content, first_line..last_line + 1)
                    .into_iter()
                    .filter(|p| p.kind != InlineTagKind::Link)
                    .collect();

                let mut touched_ml_pairs: Vec<InlinePair> = Vec::new();
                let items: Vec<RewriteItem> = if all_ml_pairs.is_empty() {
                    candidate_ranges
                        .iter()
                        .cloned()
                        .map(|r| RewriteItem {
                            selected: Some(r),
                            ml_cover: None,
                            ml_skips: Vec::new(),
                            ml_group: None,
                        })
                        .collect()
                } else {
                    let overlaps_pair = |p: &InlinePair, r: &Range<usize>| {
                        p.open_delim.start < r.end && span_close_end(&parsed, p) > r.start
                    };
                    let mut touched = vec![false; all_ml_pairs.len()];
                    for (idx, p) in all_ml_pairs.iter().enumerate() {
                        if candidate_ranges.iter().any(|r| overlaps_pair(p, r)) {
                            touched[idx] = true;
                        }
                    }
                    loop {
                        let mut changed = false;
                        for j in 0..all_ml_pairs.len() {
                            if touched[j] {
                                continue;
                            }
                            let pj = &all_ml_pairs[j];
                            let pj_end = span_close_end(&parsed, pj);
                            let hits = (0..all_ml_pairs.len()).any(|i| {
                                touched[i]
                                    && pj.open_delim.start
                                        < span_close_end(&parsed, &all_ml_pairs[i])
                                    && pj_end > all_ml_pairs[i].open_delim.start
                            });
                            if hits {
                                touched[j] = true;
                                changed = true;
                            }
                        }
                        if !changed {
                            break;
                        }
                    }

                    // Connected component IDs among touched multi-line pairs so
                    // verification accepts or rejects each cross-line group atomically.
                    let touched_indices: Vec<usize> =
                        (0..all_ml_pairs.len()).filter(|&i| touched[i]).collect();
                    let mut comp: Vec<usize> = (0..touched_indices.len()).collect();
                    for a in 0..touched_indices.len() {
                        let pa = &all_ml_pairs[touched_indices[a]];
                        let pa_end = span_close_end(&parsed, pa);
                        for b in (a + 1)..touched_indices.len() {
                            let pb = &all_ml_pairs[touched_indices[b]];
                            let pb_end = span_close_end(&parsed, pb);
                            if pa.open_delim.start < pb_end && pa_end > pb.open_delim.start {
                                let old = comp[b];
                                let new = comp[a];
                                for c in &mut comp {
                                    if *c == old {
                                        *c = new;
                                    }
                                }
                            }
                        }
                    }
                    touched_ml_pairs = touched_indices
                        .iter()
                        .map(|&i| all_ml_pairs[i].clone())
                        .collect();

                    // Project each touched multi-line pair onto every line it spans.
                    struct MlLineProjection {
                        cover: Range<usize>,
                        skips: Vec<Range<usize>>,
                        group: usize,
                    }
                    let mut per_line: std::collections::BTreeMap<usize, MlLineProjection> =
                        std::collections::BTreeMap::new();
                    for (ti, &pair_idx) in touched_indices.iter().enumerate() {
                        let p = &all_ml_pairs[pair_idx];
                        let cid = comp[ti];
                        let p_end = span_close_end(&parsed, p);
                        let Some(open_line) = parsed.line_index_at(p.open_delim.start) else {
                            continue;
                        };
                        let close_line = parsed
                            .line_index_at(p_end.saturating_sub(1).max(p.open_delim.start))
                            .unwrap_or(open_line);
                        for k in open_line..=close_line.min(parsed.lines.len().saturating_sub(1)) {
                            let line = parsed.resolve_line(k, &self.content);
                            let body_start = line.prefix_end().max(line.source_start());
                            let body_end = (line.source_start() + line.content_end() as usize)
                                .min(line.source_end());
                            let seg_start = p.open_delim.start.max(body_start);
                            let seg_end = p_end.min(body_end);
                            if seg_start >= seg_end {
                                continue;
                            }
                            let entry = per_line.entry(k).or_insert_with(|| MlLineProjection {
                                cover: seg_start..seg_end,
                                skips: Vec::new(),
                                group: cid,
                            });
                            entry.cover.start = entry.cover.start.min(seg_start);
                            entry.cover.end = entry.cover.end.max(seg_end);
                            if p.open_delim.start >= body_start && p.open_delim.end <= body_end {
                                entry.skips.push(p.open_delim.clone());
                            }
                            if p.close_delim.start >= body_start && p.close_delim.end <= body_end {
                                entry.skips.push(p.close_delim.clone());
                            }
                        }
                    }

                    let mut out: Vec<RewriteItem> =
                        Vec::with_capacity(candidate_ranges.len() + per_line.len());
                    for r in &candidate_ranges {
                        let line_idx = parsed.line_index_at(r.start);
                        if let Some(proj) = line_idx.and_then(|k| per_line.remove(&k)) {
                            out.push(RewriteItem {
                                selected: Some(r.clone()),
                                ml_cover: Some(proj.cover),
                                ml_skips: proj.skips,
                                ml_group: Some(proj.group),
                            });
                        } else {
                            out.push(RewriteItem {
                                selected: Some(r.clone()),
                                ml_cover: None,
                                ml_skips: Vec::new(),
                                ml_group: None,
                            });
                        }
                    }
                    for (_k, proj) in per_line {
                        out.push(RewriteItem {
                            selected: None,
                            ml_cover: Some(proj.cover),
                            ml_skips: proj.skips,
                            ml_group: Some(proj.group),
                        });
                    }
                    out.sort_by_key(|it| {
                        it.selected
                            .as_ref()
                            .or(it.ml_cover.as_ref())
                            .map_or(0, |r| r.start)
                    });
                    out
                };

                let include_wraps = self.content[orig_sel.clone()].contains('\n');
                let is_selected: Vec<bool> = items.iter().map(|it| it.selected.is_some()).collect();
                let mut item_has_format: Vec<bool> = vec![false; items.len()];
                let rewrite = |on: bool,
                               mut has_fmt_out: Option<&mut [bool]>|
                 -> Vec<Option<InlineRewrite>> {
                    items
                        .iter()
                        .enumerate()
                        .map(|(item_idx, item)| {
                            let anchor = item.selected.as_ref().or(item.ml_cover.as_ref())?;
                            let p_range =
                                item.selected.clone().unwrap_or(anchor.start..anchor.start);
                            let p_start = p_range.start;
                            let p_end = p_range.end;
                            let pline =
                                parsed.resolve_line_at_offset(anchor.start, &self.content)?;
                            if let Some(out) = has_fmt_out.as_deref_mut() {
                                if let Some(sel) = item.selected.as_ref() {
                                    let mut segs = pline.abs_styled_segments().filter(|s| {
                                        s.source.start < sel.end
                                            && s.source.end > sel.start
                                            && !self.content[s.source.clone()].trim().is_empty()
                                    });
                                    let mut any = false;
                                    out[item_idx] = segs.all(|s| {
                                        any = true;
                                        segment_flags(&s).get(tag_kind)
                                    }) && any;
                                }
                            }
                            let pline_start = pline.source_start();
                            let pline_end = pline.source_end();

                            let seed = match &item.ml_cover {
                                Some(cover) if item.selected.is_some() => {
                                    p_start.min(cover.start)..p_end.max(cover.end)
                                }
                                Some(cover) => cover.clone(),
                                None => p_start..p_end,
                            };
                            let mut group_pairs =
                                if seed.start >= pline_start && seed.end <= pline_end {
                                    let mut gp = Vec::new();
                                    let mut seen = HashSet::new();
                                    expand_line_group_pairs(
                                        &pline,
                                        &parsed,
                                        seed.clone(),
                                        &mut gp,
                                        &mut seen,
                                    );
                                    gp
                                } else {
                                    collect_group_pairs(&parsed, &self.content, seed.clone())
                                };

                            let (mut replace_start, mut replace_end) = if group_pairs.is_empty() {
                                (seed.start, seed.end)
                            } else {
                                let r_start = group_pairs
                                    .iter()
                                    .map(|p| p.open_delim.start)
                                    .min()
                                    .unwrap()
                                    .min(seed.start);
                                let r_end = group_pairs
                                    .iter()
                                    .map(|p| span_close_end(&parsed, p))
                                    .max()
                                    .unwrap()
                                    .max(seed.end);
                                (r_start, r_end)
                            };
                            if item.selected.is_some() {
                                (replace_start, replace_end) = expand_replace_to_matching_neighbors(
                                    &self.content,
                                    &parsed,
                                    &pline,
                                    p_start..p_end,
                                    replace_start..replace_end,
                                    tag_kind,
                                    on,
                                );
                            }
                            // Neighbor expansion may pull in spans that did not overlap
                            // the selection (`aa` next to `**bb cc**`). Skip those
                            // delimiters so they are rewritten instead of kept as text.
                            if replace_start < seed.start || replace_end > seed.end {
                                if replace_start >= pline_start && replace_end <= pline_end {
                                    let mut seen: HashSet<(usize, usize, InlineTagKind)> =
                                        group_pairs.iter().map(pair_id).collect();
                                    for p in pline.inline_pairs() {
                                        if p.kind == InlineTagKind::Link {
                                            continue;
                                        }
                                        if p.open_delim.start >= replace_start
                                            && span_close_end(&parsed, &p) <= replace_end
                                            && seen.insert(pair_id(&p))
                                        {
                                            group_pairs.push(p);
                                        }
                                    }
                                } else {
                                    add_contained_pairs(
                                        &parsed,
                                        &self.content,
                                        replace_start..replace_end,
                                        &mut group_pairs,
                                    );
                                }
                            }

                            let simple_wrap = item.selected.is_some()
                                && item.ml_cover.is_none()
                                && item.ml_skips.is_empty()
                                && group_pairs.is_empty()
                                && replace_start == p_start
                                && replace_end == p_end;
                            let slices: Vec<StyledSlice> = if simple_wrap {
                                let mut flags = FormatFlags::default();
                                apply_toggle(&mut flags, tag_kind, on);
                                vec![StyledSlice {
                                    text: self.content[p_start..p_end].to_string(),
                                    flags,
                                    is_selected: true,
                                }]
                            } else {
                                let mut skip: Vec<Range<usize>> = group_pairs
                                    .iter()
                                    .flat_map(|p| [p.open_delim.clone(), p.close_delim.clone()])
                                    .collect();
                                skip.extend(item.ml_skips.iter().cloned());
                                let (segs, mut local_pairs): (
                                    Vec<AbsStyledSegment>,
                                    Vec<InlinePair>,
                                ) = if replace_start >= pline_start && replace_end <= pline_end {
                                    (
                                        pline.abs_styled_segments().collect(),
                                        pline.inline_pairs().collect(),
                                    )
                                } else {
                                    let mut segs: Vec<AbsStyledSegment> = Vec::new();
                                    for idx in
                                        parsed.overlapping_line_span(replace_start..replace_end, 0)
                                    {
                                        segs.extend(
                                            parsed
                                                .resolve_line(idx, &self.content)
                                                .abs_styled_segments(),
                                        );
                                    }
                                    let local_pairs = nearby_pair_refs(
                                        &parsed,
                                        &self.content,
                                        replace_start..replace_end,
                                    );
                                    (segs, local_pairs)
                                };
                                local_pairs.extend(touched_ml_pairs.iter().cloned());
                                let toggle = item.selected.is_some().then_some((tag_kind, on));
                                collect_rewrite_slices(
                                    &self.content,
                                    &local_pairs,
                                    &segs,
                                    replace_start..replace_end,
                                    p_start..p_end,
                                    &skip,
                                    toggle,
                                )
                            };
                            let glued_left = replace_start > 0
                                && self.content[..replace_start]
                                    .chars()
                                    .next_back()
                                    .is_some_and(|c| !c.is_whitespace());
                            let (rendered_str, sel_in_rendered) =
                                render_styled_slices_with_selection_opts(
                                    &slices,
                                    glued_left,
                                    include_wraps,
                                );
                            Some((
                                replace_start..replace_end,
                                rendered_str,
                                sel_in_rendered,
                                p_start,
                            ))
                        })
                        .collect()
                };

                let enforce_ml_atomicity = |ok: &mut [bool]| {
                    let mut failed_groups: HashSet<usize> = HashSet::new();
                    for (item, &passed) in items.iter().zip(ok.iter()) {
                        if let Some(g) = item.ml_group {
                            if !passed {
                                failed_groups.insert(g);
                            }
                        }
                    }
                    if !failed_groups.is_empty() {
                        for (item, passed) in items.iter().zip(ok.iter_mut()) {
                            if let Some(g) = item.ml_group {
                                if failed_groups.contains(&g) {
                                    *passed = false;
                                }
                            }
                        }
                    }
                };

                // Lines the parser cannot show in this format (a `~~~` fence it
                // reads as text, an indented line that drops `<u>`) are left
                // alone. Writing markers there would not render, and the next
                // press would wrap them again instead of toggling off.
                let trial_on = rewrite(true, Some(&mut item_has_format));
                let mut can_format = verify_inline_rewrites(
                    &self.content,
                    &parsed,
                    &trial_on,
                    &is_selected,
                    tag_kind,
                    true,
                );
                enforce_ml_atomicity(&mut can_format);
                if !items
                    .iter()
                    .zip(&can_format)
                    .any(|(it, ok)| it.selected.is_some() && *ok)
                {
                    return;
                }

                // Whitespace between two spans (`**a** **b**`) is unformatted
                // but invisible, so it must not make a second press re-apply
                // the format instead of removing it.
                let global_all_have_format = items
                    .iter()
                    .zip(&can_format)
                    .zip(&item_has_format)
                    .filter(|((it, ok), _)| **ok && it.selected.is_some())
                    .all(|(_, &has_fmt)| has_fmt);
                let should_turn_on = self.force_inline_toggle.unwrap_or(!global_all_have_format);

                let (results, ok) = if should_turn_on {
                    (trial_on, can_format)
                } else {
                    let off = rewrite(false, None);
                    let mut ok = verify_inline_rewrites(
                        &self.content,
                        &parsed,
                        &off,
                        &is_selected,
                        tag_kind,
                        false,
                    );
                    enforce_ml_atomicity(&mut ok);
                    (off, ok)
                };
                let mut candidate_results: Vec<InlineRewrite> = results
                    .into_iter()
                    .zip(ok)
                    .filter_map(|(result, ok)| if ok { result } else { None })
                    .collect();

                if items.len() == 1 && !candidate_results.is_empty() {
                    let (rep_range, rendered_str, sel_in_rendered, p_start) =
                        candidate_results.remove(0);
                    self.edit(rep_range.clone(), &rendered_str);

                    if let Some(cur) = orig_cursor {
                        let cursor_in_sel = cur.saturating_sub(p_start);
                        let target_pos = rep_range.start
                            + sel_in_rendered.start
                            + cursor_in_sel.min(sel_in_rendered.len());
                        self.caret
                            .move_to(floor_boundary(&self.content, target_pos));
                    } else {
                        let new_start = rep_range.start + sel_in_rendered.start;
                        let new_end = rep_range.start + sel_in_rendered.end;
                        self.caret.range = new_start..new_end;
                        self.caret.reversed = false;
                    }
                    self.pending_formats = ActiveFormats::default();
                    self.refresh_cursor();
                    return;
                }

                let edits: Vec<InlineRewrite> = candidate_results
                    .into_iter()
                    .filter(|(r, repl, _, _)| self.content[r.clone()] != *repl)
                    .collect();

                if edits.is_empty() {
                    return;
                }

                let min_start = edits.first().unwrap().0.start;
                let max_end = edits.last().unwrap().0.end;
                let span_range = min_start..max_end;

                let mut replacement = String::with_capacity(
                    max_end - min_start + edits.len() * (prefix.len() + suffix.len()),
                );
                let mut cursor = min_start;
                for (r, repl, _, _) in &edits {
                    if r.start > cursor {
                        replacement.push_str(&self.content[cursor..r.start]);
                    }
                    replacement.push_str(repl);
                    cursor = r.end;
                }
                if max_end > cursor {
                    replacement.push_str(&self.content[cursor..max_end]);
                }

                self.edit(span_range, &replacement);

                if let Some(cur) = orig_cursor {
                    let mut mapped = min_start;
                    let mut orig_pos = min_start;
                    let mut target_pos = None;
                    for (r, repl, sel, p_start) in &edits {
                        if cur < r.start {
                            target_pos = Some(mapped + (cur - orig_pos));
                            break;
                        }
                        mapped += r.start - orig_pos;
                        if cur <= r.end {
                            let cursor_in_sel = cur.saturating_sub(*p_start);
                            target_pos = Some(mapped + sel.start + cursor_in_sel.min(sel.len()));
                            break;
                        }
                        mapped += repl.len();
                        orig_pos = r.end;
                    }
                    let pos = target_pos.unwrap_or_else(|| {
                        if cur < min_start {
                            cur
                        } else {
                            mapped + cur.saturating_sub(orig_pos)
                        }
                    });
                    self.caret.move_to(floor_boundary(&self.content, pos));
                } else {
                    // A selection edge inside a rewritten span lands on the selected
                    // text's edge in the replacement, not at the end of the span.
                    let map_offset = |offset: usize, is_start: bool| -> usize {
                        if offset < min_start {
                            return offset;
                        }
                        let mut mapped = min_start;
                        let mut orig_cursor = min_start;
                        for (r, repl, sel, _) in &edits {
                            if offset < r.start {
                                mapped += offset - orig_cursor;
                                return mapped;
                            }
                            mapped += r.start - orig_cursor;
                            if offset <= r.end {
                                mapped += if is_start { sel.start } else { sel.end };
                                return mapped;
                            }
                            mapped += repl.len();
                            orig_cursor = r.end;
                        }
                        if offset > orig_cursor {
                            mapped += offset - orig_cursor;
                        }
                        mapped
                    };
                    let new_start = map_offset(orig_sel.start, true);
                    let new_end = map_offset(orig_sel.end, false);
                    let new_start = floor_boundary(&self.content, new_start);
                    let new_end = floor_boundary(&self.content, new_end);
                    self.caret.range = new_start..new_end;
                    self.caret.reversed = false;
                }
                self.pending_formats = ActiveFormats::default();
                self.refresh_cursor();
                return;
            }

            let mut parts: Vec<InlinePartInfo> = Vec::with_capacity(candidate_ranges.len());

            for p_range in candidate_ranges {
                let p_start = p_range.start;
                let p_end = p_range.end;
                let part_text = &self.content[p_start..p_end];

                let (has_format, edit_range, unwrapped_text, split_inner) =
                    if tag_kind == InlineTagKind::Link {
                        if let Some(inner) = is_single_link(part_text) {
                            (true, p_start..p_end, inner.to_string(), None)
                        } else if let Some(pair) = line_pair_refs(&parsed, &self.content, p_start)
                            .iter()
                            .find(|p| {
                                p.kind == InlineTagKind::Link
                                    && (p.inner == (p_start..p_end)
                                        || (p.open_delim.start == p_start
                                            && p.close_delim.end == p_end))
                            })
                        {
                            (
                                true,
                                pair.open_delim.start..pair.close_delim.end,
                                self.content[pair.inner.clone()].to_string(),
                                None,
                            )
                        } else if let Some((outer_range, inner)) =
                            unwrap_outer_link(&self.content, p_start, p_end)
                        {
                            (true, outer_range, inner, None)
                        } else {
                            (false, p_start..p_end, String::new(), None)
                        }
                    } else {
                        (false, p_start..p_end, String::new(), None)
                    };

                let wrapped_text = format!("{}{}{}", prefix, part_text, suffix);
                parts.push(InlinePartInfo {
                    range: p_range,
                    has_format,
                    edit_range,
                    unwrapped_text,
                    wrapped_text,
                    split_inner,
                });
            }

            let every_part_has_format = parts.iter().all(|p| p.has_format);
            let edits: Vec<(Range<usize>, String)> = if every_part_has_format {
                parts
                    .iter()
                    .map(|p| (p.edit_range.clone(), p.unwrapped_text.clone()))
                    .collect()
            } else {
                parts
                    .iter()
                    .filter(|p| !p.has_format)
                    .map(|p| (p.edit_range.clone(), p.wrapped_text.clone()))
                    .collect()
            };

            if edits.is_empty() {
                return;
            }

            let min_start = edits.first().unwrap().0.start;
            let max_end = edits.last().unwrap().0.end;
            let span_range = min_start..max_end;

            let mut replacement = String::with_capacity(
                max_end - min_start + edits.len() * (prefix.len() + suffix.len()),
            );
            let mut cursor = min_start;
            for (r, repl) in &edits {
                if r.start > cursor {
                    replacement.push_str(&self.content[cursor..r.start]);
                }
                replacement.push_str(repl);
                cursor = r.end;
            }
            if max_end > cursor {
                replacement.push_str(&self.content[cursor..max_end]);
            }

            self.edit(span_range, &replacement);

            if parts.len() == 1
                && (orig_sel == (parts[0].range.start..parts[0].range.end)
                    || orig_sel == (parts[0].edit_range.start..parts[0].edit_range.end))
            {
                if let (Some(cur), true) = (orig_cursor, every_part_has_format) {
                    let unwrapped_len = edits[0].1.len();
                    let rel = cur.saturating_sub(parts[0].range.start).min(unwrapped_len);
                    self.caret.move_to(min_start + rel);
                    self.caret.reversed = false;
                    self.pending_formats = ActiveFormats::default();
                    self.refresh_cursor();
                    return;
                }
                if let Some(split) = parts[0].split_inner.clone() {
                    self.caret.range = split;
                } else if every_part_has_format {
                    let unwrapped_len = edits[0].1.len();
                    self.caret.range = min_start..min_start + unwrapped_len;
                } else {
                    let inner_start = min_start + prefix.len();
                    let inner_end = inner_start + (parts[0].range.end - parts[0].range.start);
                    self.caret.range = inner_start..inner_end;
                }
                self.caret.reversed = false;
            } else {
                let map_offset = |offset: usize| -> usize {
                    if offset <= min_start {
                        return offset;
                    }
                    let mut mapped = min_start;
                    let mut orig_cursor = min_start;
                    for (r, repl) in &edits {
                        if offset <= r.start {
                            mapped += offset - orig_cursor;
                            return mapped;
                        }
                        mapped += r.start - orig_cursor;
                        if offset <= r.end {
                            mapped += repl.len();
                            return mapped;
                        }
                        mapped += repl.len();
                        orig_cursor = r.end;
                    }
                    if offset > orig_cursor {
                        mapped += offset - orig_cursor;
                    }
                    mapped
                };
                let new_start = map_offset(orig_sel.start);
                let new_end = map_offset(orig_sel.end);
                let new_start = floor_boundary(&self.content, new_start);
                let new_end = floor_boundary(&self.content, new_end).max(new_start);
                self.caret.range = new_start..new_end;
                self.caret.reversed = false;
            }
            self.pending_formats = ActiveFormats::default();
            self.refresh_cursor();
            return;
        }

        if cmd == "table" {
            let range = self.selection_range();
            let parsed = self.parsed();

            // Check if cursor is currently inside an existing table (O(log T)).
            let table_hit = parsed.line_index_at(range.start).and_then(|line_idx| {
                let tr_idx = parsed
                    .meta
                    .table_ranges
                    .partition_point(|r| r.end <= line_idx);
                let tr = parsed.meta.table_ranges.get(tr_idx)?;
                if line_idx < tr.start || line_idx >= tr.end {
                    return None;
                }
                parsed.lines[tr.clone()].iter().find_map(|l| {
                    let row = parsed.table_row_ref(l)?;
                    (range.start >= row.table_source.start && range.start <= row.table_source.end)
                        .then_some((row.col_count(), row.table_source.end))
                })
            });

            if let Some((cols, insert_pos)) = table_hit {
                let col_count = cols.max(2);
                let nl = self.line_break(insert_pos);
                let row_str = format!("{nl}|{}", "  |".repeat(col_count));
                self.edit(insert_pos..insert_pos, &row_str);
                let target_pos = (insert_pos + nl.len() + 2).min(self.content.len());
                self.caret
                    .move_to(floor_boundary(&self.content, target_pos));
                self.refresh_cursor();
                return;
            }

            // Outside table: insert clean standard 2-column table template
            let nl = self.line_break(range.start);
            let mut prefix = String::new();
            if range.start > 0 {
                let before = &self.content[..range.start];
                if let Some(c) = before.chars().next_back() {
                    if c != '\n' {
                        prefix.push_str(nl);
                        prefix.push_str(nl);
                    } else if !before.ends_with("\n\n") && !before.ends_with("\n\r\n") {
                        prefix.push_str(nl);
                    }
                }
            }
            let mut suffix = String::new();
            if range.end < self.content.len() {
                let after = &self.content[range.end..];
                if let Some(c) = after.chars().next() {
                    if c != '\n' && c != '\r' {
                        suffix.push_str(nl);
                        suffix.push_str(nl);
                    } else if !after.starts_with("\n\n")
                        && !after.starts_with("\n\r\n")
                        && !after.starts_with("\r\n\r\n")
                        && !after.starts_with("\r\n\n")
                    {
                        suffix.push_str(nl);
                    }
                }
            }
            let table_template =
                format!("| Column 1 | Column 2 |{nl}| :--- | :--- |{nl}| Item 1 | Item 2 |");
            let full_insert = format!("{}{}{}", prefix, table_template, suffix);
            self.edit(range.clone(), &full_insert);
            let col1_start = range.start + prefix.len() + 2;
            let col1_end = col1_start + "Column 1".len();
            self.caret.range = col1_start..col1_end;
            self.caret.reversed = false;
            self.refresh_cursor();
            return;
        }

        if cmd == "clear" {
            self.clear_inline_formats(mode);
            return;
        }

        // 4. Fallback for clear, hr, table
        let range = self.selection_range();
        let selected = self.content[range.clone()].to_string();
        let flags = line_start_flags(&self.content, range.start, &selected);
        let Some(replacement) = format_replacement(cmd, &selected, &flags) else {
            return;
        };
        let cursor_after_placeholder = cmd_selects_placeholder(cmd) && selected.is_empty();
        let prefix_len = placeholder_prefix_len(cmd);
        self.edit(range.clone(), &replacement);
        if cursor_after_placeholder {
            let start = floor_boundary(&self.content, range.start + prefix_len);
            let end = floor_boundary(&self.content, start + placeholder_len(cmd));
            self.caret.range = start..end;
            self.caret.reversed = false;
            self.refresh_cursor();
        }
    }

    /// True when any text in `range` carries the inline format `kind`.
    pub(super) fn range_has_format(&mut self, range: &Range<usize>, kind: InlineTagKind) -> bool {
        let parsed = self.parsed();
        parsed.overlapping_line_span(range.clone(), 0).any(|idx| {
            let line = parsed.resolve_line(idx, &self.content);
            let base = line.source_start();
            line.styled_segments().iter().any(|seg| {
                let src = seg.source(base);
                src.start < range.end
                    && src.end > range.start
                    && match kind {
                        InlineTagKind::Bold => seg.bold(),
                        InlineTagKind::Italic => seg.italic(),
                        InlineTagKind::Underline => seg.underline(),
                        InlineTagKind::Strike => seg.strike(),
                        InlineTagKind::Highlight => seg.highlight(),
                        InlineTagKind::Code => seg.code(),
                        InlineTagKind::Link => false,
                    }
            })
        })
    }

    /// Clear Formatting: removes bold, italic, underline, strikethrough and
    /// code from the selection (or the word at the caret), splitting spans
    /// that stick out of it. The work happens on a scratch copy and lands as
    /// one edit, so a single undo restores everything.
    pub(super) fn clear_inline_formats(&mut self, mode: ViewMode) {
        let mut range = self.selection_range();
        if range.is_empty() {
            let extent = crate::model::text_ops::word_extent(&self.content, range.start);
            if extent.is_empty()
                || !self.content[extent.clone()]
                    .chars()
                    .any(|c| c.is_alphanumeric() || c == '_')
            {
                return;
            }
            range = extent;
        }
        let all_frontmatter = {
            let parsed = self.parsed();
            let overlapping = parsed.lines_overlapping(range.clone());
            !overlapping.is_empty()
                && overlapping
                    .iter()
                    .all(|l| matches!(l.kind(), LineKind::Frontmatter { .. }))
        };
        if all_frontmatter {
            return;
        }
        let (win_start, win_end) = {
            let parsed = self.parsed();
            let first_idx = parsed.line_index_at(range.start).unwrap_or(0);
            let last_idx = parsed.soft_para_end(
                parsed
                    .line_index_at(range.end.saturating_sub(1).max(range.start))
                    .unwrap_or(first_idx),
            );
            let win_start = parsed.clean_slice_start(first_idx);
            let mut win_end = parsed
                .lines
                .get((last_idx + 1).min(parsed.lines.len().saturating_sub(1)))
                .map_or(self.content.len(), |l| l.source_end());
            if let Some(last_line) = parsed.lines.get(last_idx) {
                if let Some(row) = parsed.table_row_ref(last_line) {
                    win_end = win_end.max(row.table_source.end);
                }
            }
            if win_start == 0
                && parsed
                    .lines
                    .first()
                    .is_some_and(|l| matches!(l.kind(), LineKind::Frontmatter { .. }))
            {
                if let Some(fm_last) = parsed
                    .lines
                    .iter()
                    .take_while(|l| matches!(l.kind(), LineKind::Frontmatter { .. }))
                    .last()
                {
                    win_end = win_end.max(fm_last.source_end());
                }
            }
            (
                win_start.min(range.start),
                win_end.max(range.end).min(self.content.len()),
            )
        };
        // Prepend a blank line whenever slicing after line 0 so a leading
        // `---` horizontal rule in the window cannot be mistaken for YAML
        // frontmatter at line 0.
        let lead_pad = usize::from(win_start > 0);
        let slice = &self.content[win_start..win_end];
        let tmp_content = if lead_pad > 0 {
            format!("\n{slice}")
        } else {
            slice.to_string()
        };
        let mut tmp = DocumentTab::new("clear".into(), "clear.md".into(), tmp_content, None, None);
        tmp.view_mode = mode;
        tmp.force_inline_toggle = Some(false);
        tmp.caret.range = (range.start - win_start + lead_pad)..(range.end - win_start + lead_pad);

        let kinds = [
            (InlineTagKind::Bold, "bold"),
            (InlineTagKind::Italic, "italic"),
            (InlineTagKind::Underline, "underline"),
            (InlineTagKind::Strike, "strike"),
            (InlineTagKind::Highlight, "highlight"),
            (InlineTagKind::Code, "code"),
        ];
        for (kind, cmd) in kinds {
            let sel = tmp.selection_range();
            if tmp.range_has_format(&sel, kind) {
                tmp.apply_format_in_mode(cmd, mode);
            }
        }

        // Links and any markers wholly inside the selection (excluding YAML frontmatter).
        let sel = tmp.selection_range();
        let fm_end = tmp
            .parsed()
            .lines
            .iter()
            .take_while(|l| matches!(l.kind(), LineKind::Frontmatter { .. }))
            .last()
            .map_or(0, |l| l.source_end());
        let clear_start = sel.start.max(fm_end).min(sel.end);
        if clear_start < sel.end {
            let selected = tmp.content[clear_start..sel.end].to_string();
            let flags = line_start_flags(&tmp.content, clear_start, &selected);
            if let Some(replacement) = format_replacement("clear", &selected, &flags) {
                if replacement != selected {
                    tmp.edit(clear_start..sel.end, &replacement);
                    tmp.caret.range = sel.start..(clear_start + replacement.len());
                }
            }
        }

        let old = &self.content[win_start..win_end];
        let new = &tmp.content[lead_pad..];
        if old == new {
            return;
        }
        let mut prefix = old
            .bytes()
            .zip(new.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
            prefix -= 1;
        }
        let max_suffix = old.len().min(new.len()) - prefix;
        let mut suffix = old
            .bytes()
            .rev()
            .zip(new.bytes().rev())
            .take(max_suffix)
            .take_while(|(a, b)| a == b)
            .count();
        while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix)
        {
            suffix -= 1;
        }
        let replacement = new[prefix..new.len() - suffix].to_string();
        let target = tmp.selection_range();
        self.edit((win_start + prefix)..(win_end - suffix), &replacement);
        let target_end = target.end.saturating_sub(lead_pad);
        let target_start = target.start.saturating_sub(lead_pad);
        let end = floor_boundary(&self.content, win_start + target_end);
        let start = floor_boundary(&self.content, win_start + target_start).min(end);
        self.caret.range = start..end;
        self.caret.reversed = false;
        self.pending_formats = ActiveFormats::default();
        self.refresh_cursor();
    }
}

/// True when `from..to` is only whitespace and delimiter markup, so a
/// neighboring span with matching flags can merge across that gap.
pub(super) fn gap_is_ws_and_markers(
    content: &str,
    line_start: usize,
    hidden: &[LineRange],
    from: usize,
    to: usize,
) -> bool {
    if to < from {
        return false;
    }
    let mut i = from;
    while i < to {
        if content[i..].starts_with('\n') {
            return false;
        }
        if let Some(h) = hidden
            .iter()
            .map(|r| r.to_abs(line_start))
            .find(|r| i >= r.start && i < r.end)
        {
            if !is_delimiter_markup(&content[h.start..h.end]) {
                return false;
            }
            i = h.end;
            continue;
        }
        let Some(ch) = content[i..].chars().next() else {
            break;
        };
        if ch.is_whitespace() && ch != '\n' {
            i += ch.len_utf8();
            continue;
        }
        return false;
    }
    true
}

pub(super) fn is_delimiter_markup(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && (t.chars().all(|c| matches!(c, '*' | '_' | '~' | '`' | '='))
            || t.eq_ignore_ascii_case("<u>")
            || t.eq_ignore_ascii_case("</u>"))
}

pub(super) fn covering_span(
    parsed: &ParsedDocument,
    pline: &ResolvedLine,
    seg: &AbsStyledSegment,
) -> Option<(usize, usize)> {
    let overlapping: Vec<InlinePair> = pline
        .inline_pairs()
        .filter(|p| {
            p.kind != InlineTagKind::Link
                && p.inner.start <= seg.source.start
                && p.inner.end >= seg.source.end
        })
        .collect();
    if overlapping.is_empty() {
        // A formatted segment with no covering single-line pair belongs to a
        // multi-line inline span; do not merge a single-line rewrite into it.
        if segment_flags(seg).any_set() {
            return None;
        }
        return Some((seg.source.start, seg.source.end));
    }
    let open = overlapping
        .iter()
        .map(|p| span_open_start(parsed, p))
        .min()
        .unwrap_or(seg.source.start);
    let close = overlapping
        .iter()
        .map(|p| span_close_end(parsed, p))
        .max()
        .unwrap_or(seg.source.end);
    Some((open, close))
}

/// When turning a format on, extend the rewrite so a neighboring span that
/// already has the same flags is merged instead of emitting `**aa**** bb**`.
pub(super) fn expand_replace_to_matching_neighbors(
    content: &str,
    parsed: &ParsedDocument,
    pline: &ResolvedLine,
    p_range: Range<usize>,
    mut replace: Range<usize>,
    tag_kind: InlineTagKind,
    should_turn_on: bool,
) -> (usize, usize) {
    if !should_turn_on {
        return (replace.start, replace.end);
    }
    let p_start = p_range.start;
    let p_end = p_range.end;
    let overlapping: Vec<AbsStyledSegment> = pline
        .abs_styled_segments()
        .filter(|s| s.source.start < p_end && s.source.end > p_start)
        .collect();
    if overlapping
        .windows(2)
        .any(|w| segment_flags(&w[0]) != segment_flags(&w[1]))
    {
        return (replace.start, replace.end);
    }
    let mut target = overlapping.first().map(segment_flags).unwrap_or_default();
    match tag_kind {
        InlineTagKind::Bold => target.bold = true,
        InlineTagKind::Italic => target.italic = true,
        InlineTagKind::Underline => target.underline = true,
        InlineTagKind::Strike => target.strike = true,
        InlineTagKind::Highlight => target.highlight = true,
        InlineTagKind::Code => target.code = true,
        InlineTagKind::Link => return (replace.start, replace.end),
    }
    if !target.any_set() {
        return (replace.start, replace.end);
    }

    let line_start = pline.source_start();
    // The accessor also covers a `# `/`- ` prefix stored as `prefix_hidden`.
    let mut hidden_scratch = [LineRange::new(0, 0); 1];
    let hidden = pline.hidden_ranges_slice(&mut hidden_scratch);
    let mut left_front = p_start;
    let mut right_front = p_end;
    loop {
        let mut changed = false;
        for seg in pline.abs_styled_segments() {
            if segment_flags(&seg) != target {
                continue;
            }
            if seg.source.end <= left_front
                && gap_is_ws_and_markers(content, line_start, hidden, seg.source.end, left_front)
            {
                if let Some((open, close)) = covering_span(parsed, pline, &seg) {
                    if open < replace.start || close > replace.end || seg.source.start < left_front
                    {
                        replace.start = replace.start.min(open);
                        replace.end = replace.end.max(close);
                        left_front = left_front.min(seg.source.start);
                        changed = true;
                    }
                }
            }
            if seg.source.start >= right_front
                && gap_is_ws_and_markers(content, line_start, hidden, right_front, seg.source.start)
            {
                if let Some((open, close)) = covering_span(parsed, pline, &seg) {
                    if close > replace.end || open < replace.start || seg.source.end > right_front {
                        replace.start = replace.start.min(open);
                        replace.end = replace.end.max(close);
                        right_front = right_front.max(seg.source.end);
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    (replace.start, replace.end)
}

/// The end of the whole closing-marker run of the stacked group `pair`
/// belongs to (the non-link pairs sharing its content range), so inserted
/// spaces and exits clear every stacked closer (`***`, `~~**`).
pub(super) fn span_close_end(_parsed: &ParsedDocument, pair: &InlinePair) -> usize {
    pair.group_close_end
}

/// The start of the whole opening-marker run of the stacked group `pair`
/// belongs to, so whole-span edits cover every stacked opener (`***`, `<u>**`).
pub(super) fn span_open_start(_parsed: &ParsedDocument, pair: &InlinePair) -> usize {
    pair.group_open_start
}

pub(super) fn nearby_pair_refs(
    parsed: &ParsedDocument,
    content: &str,
    range: Range<usize>,
) -> Vec<InlinePair> {
    let mut out = Vec::new();
    for idx in parsed.overlapping_line_span(range, 1) {
        out.extend(parsed.resolve_line(idx, content).inline_pairs());
    }
    out
}

/// A code line that comes from indentation, not from inside a fence.
pub(super) fn is_indented_code(parsed: &ParsedDocument, line: &ParsedLine) -> bool {
    if !matches!(line.kind(), LineKind::CodeLine) {
        return false;
    }
    let start = line.source_start();
    let idx = parsed
        .code_blocks
        .partition_point(|(open, _)| (open.start as usize) <= start);
    if let Some((open, close)) = idx.checked_sub(1).and_then(|i| parsed.code_blocks.get(i)) {
        if start >= open.start as usize && start <= close.end as usize {
            return false;
        }
    }
    true
}

/// The indented code block around `offset`: its consecutive code lines plus
/// any run of blank lines between them (CommonMark example 117), or `None`
/// when `offset` is not on an indented code line.
pub(super) fn indented_code_block_at(
    parsed: &ParsedDocument,
    offset: usize,
) -> Option<&[ParsedLine]> {
    let at = parsed.line_index_at(offset)?;
    let lines = &parsed.lines;
    let code = |index: usize| is_indented_code(parsed, &lines[index]);
    if !code(at) {
        return None;
    }
    let blank = |index: usize| matches!(lines[index].kind(), LineKind::Empty);
    let mut first = at;
    let mut probe = at;
    while probe > 0 && (code(probe - 1) || blank(probe - 1)) {
        probe -= 1;
        if code(probe) {
            first = probe;
        }
    }
    let mut last = at;
    let mut probe = at;
    while probe + 1 < lines.len() && (code(probe + 1) || blank(probe + 1)) {
        probe += 1;
        if code(probe) {
            last = probe;
        }
    }
    Some(&lines[first..=last])
}

pub(super) fn line_pair_refs(
    parsed: &ParsedDocument,
    content: &str,
    offset: usize,
) -> Vec<InlinePair> {
    parsed
        .resolve_line_at_offset(offset, content)
        .map(|l| l.inline_pairs().collect())
        .unwrap_or_default()
}

/// Inline pairs covering `offset`: any enclosing multi-line pairs (outer-to-inner)
/// followed by the line's own single-line pairs, so `.rev().find(...)` prefers
/// innermost pairs while still seeing cross-line spans like `**line 1\nline 2**`.
pub(super) fn pair_refs_at(
    content: &str,
    parsed: &ParsedDocument,
    offset: usize,
) -> Vec<InlinePair> {
    let mut pairs: Vec<InlinePair> = parsed
        .multiline_inline_pairs_at(content, offset)
        .into_iter()
        .filter(|p| offset >= p.open_delim.start && offset <= span_close_end(parsed, p))
        .collect();
    pairs.extend(line_pair_refs(parsed, content, offset));
    pairs
}

pub(super) fn pair_id(p: &InlinePair) -> (usize, usize, InlineTagKind) {
    (p.open_delim.start, p.close_delim.end, p.kind)
}

/// Connected component of overlapping non-link pairs on one line. Pairs on
/// different lines have disjoint source ranges, so a document-wide expansion
/// is the union of per-line expansions.
pub(super) fn expand_line_group_pairs(
    line: &ResolvedLine,
    parsed: &ParsedDocument,
    range: Range<usize>,
    group_pairs: &mut Vec<InlinePair>,
    seen: &mut HashSet<(usize, usize, InlineTagKind)>,
) {
    let mut cands: Vec<InlinePair> = line
        .inline_pairs()
        .filter(|p| p.kind != InlineTagKind::Link)
        .collect();
    if cands.is_empty() {
        return;
    }
    cands.sort_by_key(|p| (p.open_delim.start, span_close_end(parsed, p)));
    let mut lo = range.start;
    let mut hi = range.end.max(range.start);
    loop {
        let lim = cands.partition_point(|p| p.open_delim.start < hi);
        let mut nlo = lo;
        let mut nhi = hi;
        for p in &cands[..lim] {
            let close = span_close_end(parsed, p);
            if close > nlo {
                nlo = nlo.min(p.open_delim.start);
                nhi = nhi.max(close);
            }
        }
        if nlo == lo && nhi == hi {
            break;
        }
        lo = nlo;
        hi = nhi;
    }
    group_pairs.reserve(cands.len());
    let lim = cands.partition_point(|p| p.open_delim.start < hi);
    for p in cands.into_iter().take(lim) {
        if span_close_end(parsed, &p) > lo && seen.insert(pair_id(&p)) {
            group_pairs.push(p);
        }
    }
}

pub(super) fn collect_group_pairs(
    parsed: &ParsedDocument,
    content: &str,
    range: Range<usize>,
) -> Vec<InlinePair> {
    let mut group_pairs = Vec::new();
    let mut seen = HashSet::new();
    for idx in parsed.overlapping_line_span(range.clone(), 1) {
        let line = parsed.resolve_line(idx, content);
        expand_line_group_pairs(&line, parsed, range.clone(), &mut group_pairs, &mut seen);
    }
    group_pairs
}

pub(super) fn add_contained_pairs(
    parsed: &ParsedDocument,
    content: &str,
    replace: Range<usize>,
    group_pairs: &mut Vec<InlinePair>,
) {
    let mut seen: HashSet<(usize, usize, InlineTagKind)> =
        group_pairs.iter().map(pair_id).collect();
    for idx in parsed.overlapping_line_span(replace.clone(), 1) {
        for p in parsed.resolve_line(idx, content).inline_pairs() {
            if p.kind == InlineTagKind::Link {
                continue;
            }
            if p.open_delim.start >= replace.start
                && span_close_end(parsed, &p) <= replace.end
                && seen.insert(pair_id(&p))
            {
                group_pairs.push(p);
            }
        }
    }
}

/// `line_col` answered from the parsed line table instead of rescanning the
/// text from the start.
pub(super) fn parsed_line_col(
    content: &str,
    parsed: &ParsedDocument,
    offset: usize,
) -> (usize, usize) {
    let offset = crate::model::text_ops::floor_char_boundary(content, offset.min(content.len()));
    let idx = parsed.lines.partition_point(|l| l.source_start() <= offset);
    let Some(line) = idx.checked_sub(1).map(|i| &parsed.lines[i]) else {
        return line_col(content, offset);
    };
    let end = offset.min(line.source_end());
    (idx, content[line.source_start()..end].chars().count() + 1)
}

/// The next source position at or after `pos` that is not inside a hidden
/// (WYSIWYG-invisible) range.
pub(super) fn next_visible_pos(parsed: &ParsedDocument, content: &str, mut pos: usize) -> usize {
    while let Some(r) = hidden_range_at(parsed, content, pos, |r| pos >= r.start && pos < r.end) {
        pos = r.end;
    }
    pos
}

/// First hidden range of the line containing `pos` that satisfies `pred`.
/// Hidden ranges never cover the newline, so the line is enough.
pub(super) fn hidden_range_at(
    parsed: &ParsedDocument,
    content: &str,
    pos: usize,
    pred: impl Fn(&std::ops::Range<usize>) -> bool,
) -> Option<std::ops::Range<usize>> {
    parsed
        .resolve_line_at_offset(pos, content)?
        .hidden_ranges_abs()
        .find(|r| pred(r))
}

pub(super) fn outer_is_delimited(
    content: &str,
    start: usize,
    end: usize,
    prefix: &str,
    suffix: &str,
) -> bool {
    if start > content.len() || end > content.len() || start > end {
        return false;
    }
    if !content.is_char_boundary(start) || !content.is_char_boundary(end) {
        return false;
    }
    if !content[..start].ends_with(prefix) || !content[end..].starts_with(suffix) {
        return false;
    }
    if prefix == "*" {
        let extra_before = start > 1 && content.as_bytes().get(start - 2) == Some(&b'*');
        let extra_after = content.as_bytes().get(end + 1) == Some(&b'*');
        let triple_before = start > 2 && content.as_bytes().get(start - 3) == Some(&b'*');
        let triple_after = content.as_bytes().get(end + 2) == Some(&b'*');
        let triple = extra_before && triple_before && extra_after && triple_after;
        let single = !extra_before && !extra_after;
        triple || single
    } else if prefix == "`" {
        let extra_before = start > 1 && content.as_bytes().get(start - 2) == Some(&b'`');
        let extra_after = content.as_bytes().get(end + 1) == Some(&b'`');
        !extra_before && !extra_after
    } else {
        true
    }
}

pub(super) fn is_single_link(text: &str) -> Option<&str> {
    if !text.starts_with('[') || !text.ends_with(')') || text.starts_with("[^") {
        return None;
    }
    let close_bracket = text.find("](")?;
    let inner = &text[1..close_bracket];
    if inner.contains('[') || inner.contains(']') {
        return None;
    }
    let url_part = &text[close_bracket + 2..text.len() - 1];
    if url_part.contains(')') {
        return None;
    }
    Some(inner)
}

pub(super) fn unwrap_outer_link(
    content: &str,
    start: usize,
    end: usize,
) -> Option<(Range<usize>, String)> {
    if start == 0 || end > content.len() || start > end {
        return None;
    }
    if !content.is_char_boundary(start) || !content.is_char_boundary(end) {
        return None;
    }
    if !content[..start].ends_with('[') || !content[end..].starts_with("](") {
        return None;
    }
    let rest = &content[end + 2..];
    let close_idx = rest.find(')')?;
    let url = &rest[..close_idx];
    if url.contains('\n') || url.contains('(') || url.contains(']') {
        return None;
    }
    let edit_start = start - 1;
    let edit_end = end + 2 + close_idx + 1;
    Some((edit_start..edit_end, content[start..end].to_string()))
}
