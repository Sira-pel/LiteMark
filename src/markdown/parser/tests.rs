use super::*;

#[test]
fn setext_underline_edits_reparse_the_title_across_a_checkpoint() {
    let mut text = "\n".repeat(CHECKPOINT_EVERY - 1);
    text.push_str("Title\n===\n\nTail");
    let mut doc = parse_document(&text);
    let title_idx = CHECKPOINT_EVERY - 1;
    assert!(matches!(
        doc.lines[title_idx].kind(),
        LineKind::Heading { level: 1 }
    ));
    assert_eq!(
        doc.visible_text(&text, 0..text.len()),
        format!("{}Title\n\nTail", "\n".repeat(title_idx))
    );

    let marker = text.find("===").unwrap();
    for replacement in ["plain", "---", "==="] {
        let end = marker + text[marker..].find('\n').unwrap();
        text.replace_range(marker..end, replacement);
        doc.apply_edit(&text, marker..end, replacement.len());
        assert_eq!(doc.lines, parse_document(&text).lines);
    }
}

#[test]
fn plain_inline_shortcut_matches_pulldown() {
    let named = [
        "Plain prose, with commas; colons: and (parens).",
        "Smoke  test with  double spaces",
        "a 1. b",
        "1. item",
        " lead",
        "trail ",
        "# h",
        "Q&A",
        "- x",
        "word #tag and x = y",
        "a -- b - c + d",
        "see http://example.com/path?q=1 or www.example.com",
        "e.g. this \"quoted\" and 'single' text",
        "Ünïcödé text with ß and 😀 emoji",
        "tail ends with a period.",
        "a",
        "x | y > z & ! ]",
    ];
    let mut s1 = InlineScratch::default();
    let mut s2 = InlineScratch::default();
    let empty_refs = RefIndex::default();
    let mut checked = 0usize;
    for text in named {
        assert!(is_plain_inline(text), "{text:?} should take the shortcut");
        for base in [0, 7] {
            parse_inline_syntax(text, base, &empty_refs, &mut s1);
            s2.clear_inline();
            parse_inline_with_pulldown(text, base, false, false, &empty_refs, &mut s2);
            assert_eq!(
                (&s1.raw_hidden, &s1.inline_pairs, &s1.styled_segments),
                (&s2.raw_hidden, &s2.inline_pairs, &s2.styled_segments),
                "{text:?}"
            );
            parse_inline_syntax_cell(text, base, &empty_refs, &mut s1);
            s2.clear_inline();
            parse_inline_with_pulldown(text, base, true, false, &empty_refs, &mut s2);
            assert_eq!(
                (&s1.raw_hidden, &s1.inline_pairs, &s1.styled_segments),
                (&s2.raw_hidden, &s2.inline_pairs, &s2.styled_segments),
                "cell {text:?}"
            );
        }
        checked += 1;
    }

    let alphabet: Vec<char> =
        "aZ 09.,;:-+#=()/?'\"$%^{}@é😀ßhtp:w1)]>&!|\t\u{a0}\u{3000}\u{2003}\u{c}\u{b}"
            .chars()
            .collect();
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    for _ in 0..200_000 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let len = 1 + (seed % 24) as usize;
        let mut text = String::new();
        let mut s = seed;
        for _ in 0..len {
            s = s
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            text.push(alphabet[(s >> 33) as usize % alphabet.len()]);
        }
        if is_plain_inline(&text) {
            parse_inline_syntax(&text, 3, &empty_refs, &mut s1);
            s2.clear_inline();
            parse_inline_with_pulldown(&text, 3, false, false, &empty_refs, &mut s2);
            assert_eq!(
                (&s1.raw_hidden, &s1.inline_pairs, &s1.styled_segments),
                (&s2.raw_hidden, &s2.inline_pairs, &s2.styled_segments),
                "{text:?}"
            );
            parse_inline_syntax_cell(&text, 3, &empty_refs, &mut s1);
            s2.clear_inline();
            parse_inline_with_pulldown(&text, 3, true, false, &empty_refs, &mut s2);
            assert_eq!(
                (&s1.raw_hidden, &s1.inline_pairs, &s1.styled_segments),
                (&s2.raw_hidden, &s2.inline_pairs, &s2.styled_segments),
                "cell {text:?}"
            );
            checked += 1;
        }
    }
    assert!(
        checked > 10_000,
        "only {checked} inputs exercised the shortcut"
    );

    for text in [
        "*a*", "a_b", "x\\y", "<b>", "[l](u)", "~~s~~", "`c`", "==h==",
    ] {
        assert!(!is_plain_inline(text), "{text:?} must use pulldown");
    }
    assert!(is_plain_inline("~10 to ~20"), "single tilde stays plain");
}

#[test]
fn line_at_offset_matches_linear_scan() {
    let md = "aa\n\nbb **c**\n# h\n";
    let parsed = parse_document(md);
    for off in 0..=md.len() {
        let binary = parsed.line_at_offset(off).map(|l| l.source());
        let linear = parsed
            .lines
            .iter()
            .find(|l| off >= l.source_start() && off <= l.source_end())
            .map(|l| l.source());
        assert_eq!(binary, linear, "offset {off}");
    }
    let pairs = parsed.all_inline_pairs(md);
    for pair in &pairs {
        if pair.kind == InlineTagKind::Link {
            continue;
        }
        let naive_close = pairs
            .iter()
            .filter(|p| p.kind != InlineTagKind::Link && p.inner == pair.inner)
            .map(|p| p.close_delim.end)
            .max()
            .unwrap_or(pair.close_delim.end);
        let naive_open = pairs
            .iter()
            .filter(|p| p.kind != InlineTagKind::Link && p.inner == pair.inner)
            .map(|p| p.open_delim.start)
            .min()
            .unwrap_or(pair.open_delim.start);
        assert_eq!(pair.group_close_end, naive_close);
        assert_eq!(pair.group_open_start, naive_open);
    }
}

#[test]
fn test_in_list_or_quote_tracker_exhaustive() {
    let sample_kinds = [
        LineKind::Paragraph,
        LineKind::Empty,
        LineKind::ListItem {
            ordered: false,
            number: 1,
            task: None,
            indent_cols: 0,
            checkbox_offset: u16::MAX,
        },
        LineKind::Blockquote,
        LineKind::TableRow {
            is_header: false,
            row_index: 0,
        },
    ];

    fn check_all(
        kinds: &[LineKind],
        seq: &mut Vec<ParsedLine>,
        tracker: InListOrQuoteTracker,
        depth: usize,
    ) {
        assert_eq!(
            tracker.is_in_list_or_quote(),
            in_list_or_quote(seq),
            "Mismatch for sequence: {:?}",
            seq.iter()
                .map(|l| match l.kind() {
                    LineKind::Empty => "E",
                    LineKind::ListItem { .. } => "L",
                    LineKind::Blockquote => "B",
                    _ => "O",
                })
                .collect::<Vec<_>>()
        );
        if depth >= 8 {
            return;
        }
        for kind in kinds {
            let mut next_tracker = tracker;
            next_tracker.push(*kind);
            seq.push(ParsedLine::new(0..0, 0, 0, 0, false, false, *kind, 0));
            check_all(kinds, seq, next_tracker, depth + 1);
            seq.pop();
        }
    }

    let mut seq = Vec::new();
    check_all(&sample_kinds, &mut seq, InListOrQuoteTracker::default(), 0);
}

#[test]
// Wall-clock limit: flaky on slow CI runners. CI runs it on its own (allowed to fail).
#[ignore = "timing"]
fn test_20000_row_table_parse_fast() {
    use std::fmt::Write;
    let mut md = String::with_capacity(20002 * 20);
    md.push_str("| col1 | col2 |\n| --- | --- |\n");
    for i in 0..20000 {
        let _ = writeln!(md, "| cell_{i}_1 | cell_{i}_2 |");
    }

    let start = std::time::Instant::now();
    let doc = parse_document(&md);
    let elapsed = start.elapsed();

    assert_eq!(doc.lines.len(), 20003);
    let max_allowed_ms = if cfg!(debug_assertions) { 1000 } else { 100 };
    assert!(
        elapsed.as_millis() < max_allowed_ms,
        "Parsing 20,000 table rows took too long: {elapsed:?}"
    );
}

#[test]
fn test_headings_and_hr() {
    let md = "# Title\n## Subtitle\n### Section\n---";
    let doc = parse_document(md);
    let kinds: Vec<_> = doc.lines.iter().map(|l| l.kind()).collect();
    assert_eq!(
        kinds,
        [
            LineKind::Heading { level: 1 },
            LineKind::Heading { level: 2 },
            LineKind::Heading { level: 3 },
            LineKind::HorizontalRule,
        ]
    );
}

#[test]
fn test_spans_formatting() {
    let input = "Normal **bold** *italic* <u>underlined</u> ~~strike~~ `code`";
    let doc = parse_document(input);
    let line = doc.resolve_line(0, input);
    let segs = line.styled_segments();
    let styled = |word: &str, pick: fn(&StyledSegment) -> bool| {
        segs.iter()
            .any(|s| pick(s) && input[s.source(line.source_start())].contains(word))
    };
    assert!(styled("bold", StyledSegment::bold), "Expected bold span");
    assert!(
        styled("italic", StyledSegment::italic),
        "Expected italic span"
    );
    assert!(
        styled("underlined", StyledSegment::underline),
        "Expected underline span"
    );
    assert!(
        styled("strike", StyledSegment::strike),
        "Expected strike span"
    );
    assert!(styled("code", StyledSegment::code), "Expected code span");
}

#[test]
fn test_link_hits_precomputed_per_line() {
    let md = "see [site](https://a.example) now\nplain";
    let doc = parse_document(md);
    let line0 = doc.resolve_line(0, md);
    let line1 = doc.resolve_line(1, md);
    assert_eq!(line0.link_hits().len(), 1);
    assert_eq!(line0.link_hits()[0].1.as_ref(), "https://a.example");
    assert!(line1.link_hits().is_empty());
}

#[test]
fn test_styled_segments_bold() {
    let input = "Normal **bold** text";
    let doc = parse_document(input);
    assert_eq!(doc.lines.len(), 1);
    let line = doc.resolve_line(0, input);
    println!("display: {:?}", line.display_text(input));
    println!("segments: {:?}", line.styled_segments());
    let bold_seg = line.styled_segments().iter().find(|s| s.bold());
    assert!(bold_seg.is_some(), "Expected bold styled segment");
}

#[test]
fn test_task_list() {
    let md = "- [ ] Task to do\n- [x] Completed task";
    let doc = parse_document(md);
    let tasks: Vec<_> = doc
        .lines
        .iter()
        .map(|l| match l.kind() {
            LineKind::ListItem { task, .. } => task,
            other => panic!("Expected task item, got {other:?}"),
        })
        .collect();
    assert_eq!(tasks, [Some(false), Some(true)]);
}

#[test]
fn escaped_pipe_is_not_a_column_break() {
    assert_eq!(
        split_table_cells(r"| a \| b | c |"),
        vec!["a \\| b".to_string(), "c".to_string()]
    );
    assert_eq!(table_column_align("---"), TableColumnAlign::None);
    assert_eq!(table_column_align(":---"), TableColumnAlign::Left);
    assert_eq!(table_column_align(":---:"), TableColumnAlign::Center);
    assert_eq!(table_column_align("---:"), TableColumnAlign::Right);

    let md = "| a \\| b | c |\n| --- | --- |\n| d | e |";
    let doc = parse_document(md);
    let row = doc
        .table_row_ref(&doc.lines[0])
        .expect("expected a table row");
    assert_eq!(row.col_count(), 2);
    assert_eq!(&md[row.cell(0)], "a \\| b");
    assert_eq!(&md[row.cell(1)], "c");
    assert_eq!(
        &row.alignments[..],
        &[TableColumnAlign::None, TableColumnAlign::None]
    );
}

#[test]
fn test_table_parsing() {
    let md = "| Col 1 | Col 2 |\n| :--- | :--- |\n| Val A | Val B |";
    let doc = parse_document(md);
    let cell_texts = |line: &ParsedLine| {
        let row = doc.table_row_ref(line).expect("Expected table row");
        row.cells().map(|c| md[c].to_string()).collect::<Vec<_>>()
    };
    assert_eq!(doc.lines.len(), 3);
    assert_eq!(cell_texts(&doc.lines[0]), ["Col 1", "Col 2"]);
    assert!(matches!(doc.lines[1].kind(), LineKind::TableDelimiter));
    assert_eq!(cell_texts(&doc.lines[2]), ["Val A", "Val B"]);
}

#[test]
fn test_parse_document_table() {
    let md = "| **Col 1** | Col 2 |\n| :--- | :--- |\n| Val A | ~~Val B~~ |";
    let doc = parse_document(md);
    assert_eq!(doc.lines.len(), 3);
    assert!(matches!(
        doc.lines[0].kind(),
        LineKind::TableRow {
            is_header: true,
            ..
        }
    ));
    assert!(matches!(doc.lines[1].kind(), LineKind::TableDelimiter));
    assert!(matches!(
        doc.lines[2].kind(),
        LineKind::TableRow {
            is_header: false,
            ..
        }
    ));
    let line0 = doc.resolve_line(0, md);
    assert_eq!(line0.display_text(md), "| **Col 1** | Col 2 |");
    // Verify Col 1 is bold (via **), and Col 2 is not forced bold
    let bold_segs: Vec<_> = line0
        .styled_segments()
        .iter()
        .filter(|s| s.bold())
        .collect();
    assert!(!bold_segs.is_empty());
    let col2_start = md.find("Col 2").unwrap();
    let base0 = line0.source_start();
    let col2_bold = line0.styled_segments().iter().any(|s| {
        let src = s.source(base0);
        s.bold() && src.start < col2_start + 5 && src.end > col2_start
    });
    assert!(!col2_bold);
}

#[test]
fn rendered_click_maps_to_source_and_strike_is_marked() {
    let md = "# Hi\n\n~~gone~~";
    let doc = parse_document(md);
    // Display column 1 of the heading ("Hi" without "# ") is the "i".
    let line0 = doc.resolve_line(0, md);
    let offset = line0.display_to_source(1);
    assert_eq!(&md[offset..offset + 1], "i");
    let line2 = doc.resolve_line(2, md);
    let base2 = line2.source_start();
    let strike = line2
        .styled_segments()
        .iter()
        .find(|s| md[s.source(base2)].contains("gone"));
    assert!(strike.unwrap().strike());

    let bullet_md = "- alpha";
    let bullet_doc = parse_document(bullet_md);
    let bullet = bullet_doc.resolve_line(0, bullet_md).display_to_source(0);
    assert_eq!(&bullet_md[bullet..bullet + 1], "a");
}

#[test]
fn test_row_offset_map_roundtrip_and_multibyte() {
    let md = "# Hello **world** and [LiteMark](https://example.com) 😀កខ";
    let parsed = parse_document(md);
    assert_eq!(parsed.lines.len(), 1);
    let line = parsed.resolve_line(0, md);
    assert_eq!(line.display_text(md), "Hello world and LiteMark 😀កខ");

    // Display offset 0 -> 'H' at source byte 2 (after "# ")
    assert_eq!(line.display_to_source(0), 2);
    assert_eq!(line.source_to_display(2), 0);

    // Display offset 6 -> 'w' in "**world**" (source byte 10)
    assert_eq!(line.display_to_source(6), 10);
    assert_eq!(line.source_to_display(10), 6);

    // Display offset 16 -> 'L' in "[LiteMark]" (source byte 23)
    assert_eq!(line.display_to_source(16), 23);
    assert_eq!(line.source_to_display(23), 16);

    // Check every char boundary in display_text maps to a valid char boundary in md
    for (disp_idx, ch) in line.display_text(md).char_indices() {
        let src_idx = line.display_to_source(disp_idx);
        assert!(md.is_char_boundary(src_idx));
        assert_eq!(md[src_idx..].chars().next(), Some(ch));
        assert_eq!(line.source_to_display(src_idx), disp_idx);
    }
}

struct LeafExpect {
    kind: &'static str,
    display: &'static str,
    source: &'static str,
    marks: &'static str,
    links: &'static str,
}

fn leaf(kind: &'static str, display: &'static str, source: &'static str) -> LeafExpect {
    LeafExpect {
        kind,
        display,
        source,
        marks: "-",
        links: "-",
    }
}

fn leaf_marks(
    kind: &'static str,
    display: &'static str,
    source: &'static str,
    marks: &'static str,
) -> LeafExpect {
    LeafExpect {
        kind,
        display,
        source,
        marks,
        links: "-",
    }
}

fn leaf_link(
    kind: &'static str,
    display: &'static str,
    source: &'static str,
    links: &'static str,
) -> LeafExpect {
    LeafExpect {
        kind,
        display,
        source,
        marks: "-",
        links,
    }
}

fn leaf_kind_token(line: &ParsedLine, md: &str) -> String {
    match line.kind() {
        LineKind::Empty => "empty".to_string(),
        LineKind::Paragraph => "p".to_string(),
        LineKind::Heading { level } => format!("h{level}"),
        LineKind::Blockquote => "quote".to_string(),
        LineKind::ListItem {
            ordered,
            number,
            task,
            indent_cols,
            ..
        } => match (ordered, task) {
            (false, None) => format!("ul:{indent_cols}"),
            (true, None) => format!("ol:{number}:{indent_cols}"),
            (false, Some(false)) => format!("task:{indent_cols}"),
            (false, Some(true)) => format!("task-x:{indent_cols}"),
            (true, Some(_)) => format!("ol-task:{number}:{indent_cols}"),
        },
        LineKind::CodeFence { opening: true, .. } => match line.fence_language(md) {
            Some(language) => format!("fence-open:{language}"),
            None => "fence-open".to_string(),
        },
        LineKind::CodeFence { opening: false, .. } => "fence-close".to_string(),
        LineKind::CodeLine => "code".to_string(),
        LineKind::HorizontalRule => "hr".to_string(),
        LineKind::Frontmatter { delimiter: true } => "fm-delim".to_string(),
        LineKind::Frontmatter { delimiter: false } => "fm".to_string(),
        LineKind::TableDelimiter => "tdelim".to_string(),
        LineKind::SetextUnderline => "setext".to_string(),
        LineKind::TableRow { .. } => "row".to_string(),
    }
}

fn leaf_dump(md: &str) -> Result<String, String> {
    let doc = parse_document(md);
    let mut out = String::new();
    for i in 0..doc.lines.len() {
        let line = doc.resolve_line(i, md);
        for (idx, ch) in line.display_text(md).char_indices() {
            let src = line.display_to_source(idx);
            if !md.is_char_boundary(src) || !md[src..].starts_with(ch) {
                return Err(format!(
                    "map display {ch:?} at {idx} -> source {src} in {:?}",
                    line.display_text(md)
                ));
            }
        }
        let mut marks = Vec::new();
        let mut links = Vec::new();
        let disp = line.display_text(md);
        if matches!(line.kind(), LineKind::CodeLine) && !disp.is_empty() {
            marks.push(format!("C:{disp}"));
        }
        for segment in line.styled_segments() {
            let mut flags = String::new();
            if segment.bold() {
                flags.push('B');
            }
            if segment.italic() {
                flags.push('I');
            }
            if segment.code() {
                flags.push('C');
            }
            if segment.strike() {
                flags.push('S');
            }
            let text = md.get(segment.source(line.source_start())).unwrap_or("");
            if !flags.is_empty() && !text.is_empty() {
                marks.push(format!("{flags}:{text}"));
            }
            if let Some(url) = line.segment_link_url(segment) {
                links.push(url.to_string());
            }
        }
        let marks = if marks.is_empty() {
            "-".to_string()
        } else {
            marks.join(",")
        };
        let links = if links.is_empty() {
            "-".to_string()
        } else {
            links.join(",")
        };
        let source = &md[line.source()];
        out.push_str(&format!(
            "{}\tdisplay={:?}\tsource={:?}\tmarks={marks}\tlinks={links}\n",
            leaf_kind_token(&line, md),
            line.display_text(md),
            source,
        ));
    }
    Ok(out)
}

fn expect_dump(lines: &[LeafExpect]) -> String {
    let mut out = String::new();
    for line in lines {
        out.push_str(&format!(
            "{}\tdisplay={:?}\tsource={:?}\tmarks={}\tlinks={}\n",
            line.kind, line.display, line.source, line.marks, line.links,
        ));
    }
    out
}

#[test]
fn unclosed_fence_spans_to_eof() {
    let md = "```\naaa\n";
    let doc = parse_document(md);
    assert_eq!(doc.code_blocks.len(), 1);
    let (open, close) = &doc.code_blocks[0];
    assert_eq!(open.start, 0);
    assert!(open.end > open.start);
    assert_eq!(close.start as usize, md.len());
    assert_eq!(close.end as usize, md.len());
}

/// CommonMark 0.31.2 leaf blocks this parser keeps: ATX headings, thematic
/// breaks, and top-level backtick fences. Each case compares the whole
/// kind, display, source, mark, and link record.
#[test]
fn leaf_blocks_match_commonmark_examples() {
    let cases: Vec<(&str, &str, Vec<LeafExpect>)> = leaf_block_cases();
    let mut failures = Vec::new();
    for (name, md, expected) in &cases {
        let want = expect_dump(expected);
        match leaf_dump(md) {
            Ok(actual) if actual == want => {}
            Ok(actual) => failures.push(format!("CASE {name}\nexpected:\n{want}actual:\n{actual}")),
            Err(err) => failures.push(format!("CASE {name} {err}")),
        }
    }
    assert!(
        failures.is_empty(),
        "{} leaf-block case(s) failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[allow(clippy::too_many_lines)]
fn leaf_block_cases() -> Vec<(&'static str, &'static str, Vec<LeafExpect>)> {
    vec![
        (
            "ex43-hr",
            "***\n---\n___",
            vec![
                leaf("hr", "", "***"),
                leaf("hr", "", "---"),
                leaf("hr", "", "___"),
            ],
        ),
        ("ex44-not-hr", "+++", vec![leaf("p", "+++", "+++")]),
        ("ex45-equals-not-hr", "===", vec![leaf("p", "===", "===")]),
        (
            "ex46-too-short",
            "--\n**\n__",
            vec![
                leaf("p", "--", "--"),
                leaf("p", "**", "**"),
                leaf("p", "__", "__"),
            ],
        ),
        (
            "ex47-hr-indent",
            " ***\n  ***\n   ***",
            vec![
                leaf("hr", "", " ***"),
                leaf("hr", "", "  ***"),
                leaf("hr", "", "   ***"),
            ],
        ),
        (
            "ex50-hr-long",
            "_____________________________________",
            vec![leaf("hr", "", "_____________________________________")],
        ),
        ("ex51-hr-spaced", " - - -", vec![leaf("hr", "", " - - -")]),
        (
            "ex52-hr-stars",
            " **  * ** * ** * **",
            vec![leaf("hr", "", " **  * ** * ** * **")],
        ),
        (
            "ex53-hr-spaced-dashes",
            "-     -      -      -",
            vec![leaf("hr", "", "-     -      -      -")],
        ),
        (
            "ex54-hr-trailing-space",
            "- - - -    ",
            vec![leaf("hr", "", "- - - -    ")],
        ),
        (
            "ex55-not-hr",
            "_ _ _ _ a\n\na------\n\n---a---",
            vec![
                leaf("p", "_ _ _ _ a", "_ _ _ _ a"),
                leaf("empty", "", ""),
                leaf("p", "a------", "a------"),
                leaf("empty", "", ""),
                leaf("p", "---a---", "---a---"),
            ],
        ),
        (
            "ex56-mixed-not-hr",
            " *-*",
            vec![leaf_marks("p", " -", " *-*", "I:-")],
        ),
        (
            "ex57-hr-between-lists",
            "- foo\n***\n- bar",
            vec![
                leaf("ul:0", "foo", "- foo"),
                leaf("hr", "", "***"),
                leaf("ul:0", "bar", "- bar"),
            ],
        ),
        (
            "ex58-hr-not-setext",
            "Foo\n***\nbar",
            vec![
                leaf("p", "Foo", "Foo"),
                leaf("hr", "", "***"),
                leaf("p", "bar", "bar"),
            ],
        ),
        (
            "ex60-hr-vs-list",
            "* Foo\n* * *\n* Bar",
            vec![
                leaf("ul:0", "Foo", "* Foo"),
                leaf("hr", "", "* * *"),
                leaf("ul:0", "Bar", "* Bar"),
            ],
        ),
        (
            "ex62-atx-levels",
            "# foo\n## foo\n### foo\n#### foo\n##### foo\n###### foo",
            vec![
                leaf("h1", "foo", "# foo"),
                leaf("h2", "foo", "## foo"),
                leaf("h3", "foo", "### foo"),
                leaf("h4", "foo", "#### foo"),
                leaf("h5", "foo", "##### foo"),
                leaf("h6", "foo", "###### foo"),
            ],
        ),
        (
            "ex63-seven-hashes",
            "####### foo",
            vec![leaf("p", "####### foo", "####### foo")],
        ),
        (
            "audit-seven-hashes",
            "####### no",
            vec![leaf("p", "####### no", "####### no")],
        ),
        (
            "ex64-atx-needs-space",
            "#5 bolt\n\n#hashtag",
            vec![
                leaf("p", "#5 bolt", "#5 bolt"),
                leaf("empty", "", ""),
                leaf("p", "#hashtag", "#hashtag"),
            ],
        ),
        (
            // The WYSIWYG display hides escape backslashes, so the
            // display shows the escaped characters unescaped.
            "ex65-escaped-atx",
            "\\## foo",
            vec![leaf("p", "## foo", "\\## foo")],
        ),
        (
            "ex66-atx-inline",
            "# foo *bar* \\*baz\\*",
            vec![leaf_marks(
                "h1",
                "foo bar *baz*",
                "# foo *bar* \\*baz\\*",
                "I:bar",
            )],
        ),
        (
            // CommonMark 0.31.2 ex67 trims the trailing run, but the
            // WYSIWYG display keeps it so typing spaces at the end of a
            // heading does not swallow them until the next letter.
            "ex67-atx-trim",
            "#                  foo                     ",
            vec![leaf(
                "h1",
                "foo                     ",
                "#                  foo                     ",
            )],
        ),
        (
            "ex68-atx-indent",
            " ### foo\n  ## foo\n   # foo",
            vec![
                leaf("h3", "foo", " ### foo"),
                leaf("h2", "foo", "  ## foo"),
                leaf("h1", "foo", "   # foo"),
            ],
        ),
        (
            "ex69-four-spaces-is-code",
            "    # foo",
            vec![leaf_marks("code", "# foo", "    # foo", "C:# foo")],
        ),
        (
            "ex71-closing-hash",
            "## foo ##\n  ###   bar    ###",
            vec![
                leaf("h2", "foo", "## foo ##"),
                leaf("h3", "bar", "  ###   bar    ###"),
            ],
        ),
        (
            "ex72-closing-hash-run",
            "# foo ##################################\n##### foo ##",
            vec![
                leaf("h1", "foo", "# foo ##################################"),
                leaf("h5", "foo", "##### foo ##"),
            ],
        ),
        (
            "ex73-closing-hash-spaces",
            "### foo ###     ",
            vec![leaf("h3", "foo", "### foo ###     ")],
        ),
        (
            "ex74-hash-not-closer",
            "### foo ### b",
            vec![leaf("h3", "foo ### b", "### foo ### b")],
        ),
        (
            "ex75-hash-needs-space",
            "# foo#",
            vec![leaf("h1", "foo#", "# foo#")],
        ),
        (
            "ex76-escaped-closer",
            "### foo \\###\n## foo #\\##\n# foo \\#",
            vec![
                leaf("h3", "foo ###", "### foo \\###"),
                leaf("h2", "foo ###", "## foo #\\##"),
                leaf("h1", "foo #", "# foo \\#"),
            ],
        ),
        (
            "ex77-four-stars",
            "****\n## foo\n****",
            vec![
                leaf("hr", "", "****"),
                leaf("h2", "foo", "## foo"),
                leaf("hr", "", "****"),
            ],
        ),
        (
            "ex78-atx-interrupts",
            "Foo bar\n# baz\nBar foo",
            vec![
                leaf("p", "Foo bar", "Foo bar"),
                leaf("h1", "baz", "# baz"),
                leaf("p", "Bar foo", "Bar foo"),
            ],
        ),
        (
            "ex79-empty-atx",
            "## \n#\n### ###",
            vec![
                leaf("h2", "", "## "),
                leaf("h1", "", "#"),
                leaf("h3", "", "### ###"),
            ],
        ),
        (
            "ex88-not-setext",
            "Foo\n= =\n\nFoo\n--- -",
            vec![
                leaf("p", "Foo", "Foo"),
                leaf("p", "= =", "= ="),
                leaf("empty", "", ""),
                leaf("p", "Foo", "Foo"),
                leaf("hr", "", "--- -"),
            ],
        ),
        (
            "ex92-quote-then-hr",
            "> Foo\n---",
            vec![leaf("quote", "Foo", "> Foo"), leaf("hr", "", "---")],
        ),
        (
            "ex94-list-then-hr",
            "- Foo\n---",
            vec![leaf("ul:0", "Foo", "- Foo"), leaf("hr", "", "---")],
        ),
        (
            "ex97-equals-after-blank",
            "\n====",
            vec![leaf("empty", "", ""), leaf("p", "====", "====")],
        ),
        (
            "ex98-two-hrs",
            "---\n---",
            vec![leaf("hr", "", "---"), leaf("hr", "", "---")],
        ),
        (
            "ex119-backtick-fence",
            "```\n<\n >\n```",
            vec![
                leaf("fence-open", "", "```"),
                leaf_marks("code", "<", "<", "C:<"),
                leaf_marks("code", " >", " >", "C: >"),
                leaf("fence-close", "", "```"),
            ],
        ),
        (
            "ex122-tilde-inside-backticks",
            "```\naaa\n~~~\n```",
            vec![
                leaf("fence-open", "", "```"),
                leaf_marks("code", "aaa", "aaa", "C:aaa"),
                leaf_marks("code", "~~~", "~~~", "C:~~~"),
                leaf("fence-close", "", "```"),
            ],
        ),
        (
            "ex124-fence-len",
            "````\naaa\n```\n``````",
            vec![
                leaf("fence-open", "", "````"),
                leaf_marks("code", "aaa", "aaa", "C:aaa"),
                leaf_marks("code", "```", "```", "C:```"),
                leaf("fence-close", "", "``````"),
            ],
        ),
        (
            "ex126-open-fence",
            "```",
            vec![leaf("fence-open", "", "```")],
        ),
        (
            "ex127-unclosed-fence",
            "`````\n\n```\naaa",
            vec![
                leaf("fence-open", "", "`````"),
                leaf("code", "", ""),
                leaf_marks("code", "```", "```", "C:```"),
                leaf_marks("code", "aaa", "aaa", "C:aaa"),
            ],
        ),
        (
            "ex129-fence-blanks",
            "```\n\n  \n```",
            vec![
                leaf("fence-open", "", "```"),
                leaf("code", "", ""),
                leaf_marks("code", "  ", "  ", "C:  "),
                leaf("fence-close", "", "```"),
            ],
        ),
        (
            "ex130-empty-fence",
            "```\n```",
            vec![
                leaf("fence-open", "", "```"),
                leaf("fence-close", "", "```"),
            ],
        ),
        (
            "ex131-fence-indent-1",
            " ```\n aaa\naaa\n```",
            vec![
                leaf("fence-open", "", " ```"),
                leaf_marks("code", "aaa", " aaa", "C:aaa"),
                leaf_marks("code", "aaa", "aaa", "C:aaa"),
                leaf("fence-close", "", "```"),
            ],
        ),
        (
            "ex132-fence-indent-2",
            "  ```\naaa\n  aaa\naaa\n  ```",
            vec![
                leaf("fence-open", "", "  ```"),
                leaf_marks("code", "aaa", "aaa", "C:aaa"),
                leaf_marks("code", "aaa", "  aaa", "C:aaa"),
                leaf_marks("code", "aaa", "aaa", "C:aaa"),
                leaf("fence-close", "", "  ```"),
            ],
        ),
        (
            "ex133-fence-indent-3",
            "   ```\n   aaa\n    aaa\n  aaa\n   ```",
            vec![
                leaf("fence-open", "", "   ```"),
                leaf_marks("code", "aaa", "   aaa", "C:aaa"),
                leaf_marks("code", " aaa", "    aaa", "C: aaa"),
                leaf_marks("code", "aaa", "  aaa", "C:aaa"),
                leaf("fence-close", "", "   ```"),
            ],
        ),
        (
            "ex135-closer-indent",
            "```\naaa\n  ```",
            vec![
                leaf("fence-open", "", "```"),
                leaf_marks("code", "aaa", "aaa", "C:aaa"),
                leaf("fence-close", "", "  ```"),
            ],
        ),
        (
            "ex136-opener-indent-3",
            "   ```\naaa\n  ```",
            vec![
                leaf("fence-open", "", "   ```"),
                leaf_marks("code", "aaa", "aaa", "C:aaa"),
                leaf("fence-close", "", "  ```"),
            ],
        ),
        (
            "ex137-closer-indent-4",
            "```\naaa\n    ```",
            vec![
                leaf("fence-open", "", "```"),
                leaf_marks("code", "aaa", "aaa", "C:aaa"),
                leaf_marks("code", "    ```", "    ```", "C:    ```"),
            ],
        ),
        (
            "ex138-backtick-in-info",
            "``` ```\naaa",
            vec![
                leaf_marks("p", " ", "``` ```", "C: "),
                leaf("p", "aaa", "aaa"),
            ],
        ),
        (
            "ex140-fence-interrupts",
            "foo\n```\nbar\n```\nbaz",
            vec![
                leaf("p", "foo", "foo"),
                leaf("fence-open", "", "```"),
                leaf_marks("code", "bar", "bar", "C:bar"),
                leaf("fence-close", "", "```"),
                leaf("p", "baz", "baz"),
            ],
        ),
        (
            "ex142-fence-info",
            "```ruby\ndef foo(x)\n  return 3\nend\n```",
            vec![
                leaf("fence-open:ruby", "", "```ruby"),
                leaf_marks("code", "def foo(x)", "def foo(x)", "C:def foo(x)"),
                leaf_marks("code", "  return 3", "  return 3", "C:  return 3"),
                leaf_marks("code", "end", "end", "C:end"),
                leaf("fence-close", "", "```"),
            ],
        ),
        (
            "ex144-info-semicolon",
            "````;\n````",
            vec![
                leaf("fence-open:;", "", "````;"),
                leaf("fence-close", "", "````"),
            ],
        ),
        (
            "ex145-backtick-info-not-fence",
            "``` aa ```\nfoo",
            vec![
                leaf_marks("p", "aa", "``` aa ```", "C:aa"),
                leaf("p", "foo", "foo"),
            ],
        ),
        (
            "ex147-closer-info",
            "```\n``` aaa\n```",
            vec![
                leaf("fence-open", "", "```"),
                leaf_marks("code", "``` aaa", "``` aaa", "C:``` aaa"),
                leaf("fence-close", "", "```"),
            ],
        ),
        (
            "bold-closing-hash",
            "## **foo** ##",
            vec![leaf_marks("h2", "foo", "## **foo** ##", "B:foo")],
        ),
        (
            "heading-link",
            "# [Foo](/url)",
            vec![leaf_link("h1", "Foo", "# [Foo](/url)", "/url")],
        ),
        (
            "nested-list-not-code",
            "- foo\n    - bar",
            vec![
                leaf("ul:0", "foo", "- foo"),
                leaf("ul:4", "bar", "    - bar"),
            ],
        ),
        (
            "quote-indent-3",
            "   > foo",
            vec![leaf("quote", "foo", "   > foo")],
        ),
        (
            "tab-list-not-code",
            "\t- foo",
            vec![leaf("ul:4", "foo", "\t- foo")],
        ),
        (
            "double-tilde-not-fence",
            "~~Hi~~",
            vec![leaf_marks("p", "Hi", "~~Hi~~", "S:Hi")],
        ),
        (
            "blank-spaces-not-code",
            "    ",
            vec![leaf("empty", "    ", "    ")],
        ),
        (
            "spaced-dashes-after-paragraph",
            "Foo\n- - -",
            vec![leaf("p", "Foo", "Foo"), leaf("hr", "", "- - -")],
        ),
        (
            "four-dashes-after-paragraph-make-setext-headings",
            "Foo\n ----\nFoo\n   ----      ",
            vec![
                leaf("h2", "Foo", "Foo"),
                leaf("setext", "", " ----"),
                leaf("h2", "Foo", "Foo"),
                leaf("setext", "", "   ----      "),
            ],
        ),
        (
            "four-dashes-at-top-are-hr",
            "----",
            vec![leaf("hr", "", "----")],
        ),
        (
            "table-unchanged",
            "| a | b |\n| --- | --- |\n| c | d |",
            vec![
                leaf("row", "| a | b |", "| a | b |"),
                leaf("tdelim", "", "| --- | --- |"),
                leaf("row", "| c | d |", "| c | d |"),
            ],
        ),
        (
            "fence-tabs",
            "```\n\tkeep\tme\n```",
            vec![
                leaf("fence-open", "", "```"),
                leaf_marks("code", "\tkeep\tme", "\tkeep\tme", "C:\tkeep\tme"),
                leaf("fence-close", "", "```"),
            ],
        ),
        (
            "top-fence-keeps-shorter-backticks-as-code",
            "`````\naaa\n```\nbar",
            vec![
                leaf("fence-open", "", "`````"),
                leaf_marks("code", "aaa", "aaa", "C:aaa"),
                leaf_marks("code", "```", "```", "C:```"),
                leaf_marks("code", "bar", "bar", "C:bar"),
            ],
        ),
        (
            "list-fence-closes-on-three-backticks",
            "- foo\n````\ncode\n```\nbar",
            vec![
                leaf("ul:0", "foo", "- foo"),
                leaf("fence-open:`", "", "````"),
                leaf_marks("code", "code", "code", "C:code"),
                leaf("fence-close", "", "```"),
                leaf("p", "bar", "bar"),
            ],
        ),
        (
            "tilde-fence",
            "~~~\ncode\n~~~",
            vec![
                leaf("fence-open", "", "~~~"),
                leaf_marks("code", "code", "code", "C:code"),
                leaf("fence-close", "", "~~~"),
            ],
        ),
        (
            "ex119-tilde-fence",
            "~~~\n<\n >\n~~~",
            vec![
                leaf("fence-open", "", "~~~"),
                leaf_marks("code", "<", "<", "C:<"),
                leaf_marks("code", " >", " >", "C: >"),
                leaf("fence-close", "", "~~~"),
            ],
        ),
        (
            "ex122-backticks-do-not-close-tilde",
            "~~~\naaa\n```\n~~~",
            vec![
                leaf("fence-open", "", "~~~"),
                leaf_marks("code", "aaa", "aaa", "C:aaa"),
                leaf_marks("code", "```", "```", "C:```"),
                leaf("fence-close", "", "~~~"),
            ],
        ),
        (
            "ex124-shorter-tilde-run-is-code",
            "~~~~\naaa\n~~~\n~~~~",
            vec![
                leaf("fence-open", "", "~~~~"),
                leaf_marks("code", "aaa", "aaa", "C:aaa"),
                leaf_marks("code", "~~~", "~~~", "C:~~~"),
                leaf("fence-close", "", "~~~~"),
            ],
        ),
        (
            "ex146-tilde-info-may-hold-backticks",
            "~~~ aa ``` ~~~\nfoo\n~~~",
            vec![
                leaf("fence-open:aa ``` ~~~", "", "~~~ aa ``` ~~~"),
                leaf_marks("code", "foo", "foo", "C:foo"),
                leaf("fence-close", "", "~~~"),
            ],
        ),
        (
            "tilde-fence-unclosed-runs-to-end",
            "~~~\nfoo",
            vec![
                leaf("fence-open", "", "~~~"),
                leaf_marks("code", "foo", "foo", "C:foo"),
            ],
        ),
        (
            "ex107-indented-code",
            "    a simple\n      indented code block",
            vec![
                leaf_marks("code", "a simple", "    a simple", "C:a simple"),
                leaf_marks(
                    "code",
                    "  indented code block",
                    "      indented code block",
                    "C:  indented code block",
                ),
            ],
        ),
        (
            "ex110-indented-code-cannot-interrupt-paragraph",
            "Foo\n    bar",
            vec![leaf("p", "Foo", "Foo"), leaf("p", "    bar", "    bar")],
        ),
        (
            "ex111-paragraph-ends-indented-code",
            "    foo\nbar",
            vec![
                leaf_marks("code", "foo", "    foo", "C:foo"),
                leaf("p", "bar", "bar"),
            ],
        ),
        (
            "indented-code-after-heading",
            "# Heading\n    foo",
            vec![
                leaf("h1", "Heading", "# Heading"),
                leaf_marks("code", "foo", "    foo", "C:foo"),
            ],
        ),
        (
            "ex113-indent-past-four-is-kept",
            "        foo\n    bar",
            vec![
                leaf_marks("code", "    foo", "        foo", "C:    foo"),
                leaf_marks("code", "bar", "    bar", "C:bar"),
            ],
        ),
        (
            "ex117-blank-line-inside-indented-code",
            "    chunk1\n\n    chunk2",
            vec![
                leaf_marks("code", "chunk1", "    chunk1", "C:chunk1"),
                leaf("empty", "", ""),
                leaf_marks("code", "chunk2", "    chunk2", "C:chunk2"),
            ],
        ),
        (
            "backtick-line-inside-indented-code-stays-code",
            "    x\n    ```\n    y",
            vec![
                leaf_marks("code", "x", "    x", "C:x"),
                leaf_marks("code", "```", "    ```", "C:```"),
                leaf_marks("code", "y", "    y", "C:y"),
            ],
        ),
        (
            "backtick-line-after-blank-in-indented-code-stays-code",
            "    x\n\n    ```\ny",
            vec![
                leaf_marks("code", "x", "    x", "C:x"),
                leaf("empty", "", ""),
                leaf_marks("code", "```", "    ```", "C:```"),
                leaf("p", "y", "y"),
            ],
        ),
        (
            "list-content-is-not-indented-code",
            "- foo\n\n    bar",
            vec![
                leaf("ul:0", "foo", "- foo"),
                leaf("empty", "", ""),
                leaf("p", "    bar", "    bar"),
            ],
        ),
        (
            "four-space-continuation-parses-inline",
            "foo\n    **bar** `c`",
            vec![
                leaf("p", "foo", "foo"),
                leaf_marks("p", "    bar c", "    **bar** `c`", "B:bar,C:c"),
            ],
        ),
        (
            "quote-blank-then-fence-info-stays-fence",
            "> foo\n\n    ``` aa ```",
            vec![
                leaf("quote", "foo", "> foo"),
                leaf("empty", "", ""),
                leaf("fence-open:aa ```", "", "    ``` aa ```"),
            ],
        ),
        (
            "tab-fence-is-indented-code",
            "\t```\ncode",
            vec![
                leaf_marks("code", "```", "\t```", "C:```"),
                leaf("p", "code", "code"),
            ],
        ),
    ]
}

fn kind_report(md: &str, doc: &ParsedDocument, line: &ParsedLine) -> String {
    match line.kind() {
        LineKind::Empty => "Empty".to_string(),
        LineKind::Paragraph => "Paragraph".to_string(),
        LineKind::Heading { level } => format!("Heading level={level}"),
        LineKind::Blockquote => "Blockquote".to_string(),
        LineKind::ListItem {
            ordered,
            number,
            task,
            indent_cols,
            checkbox_offset,
        } => {
            let task = match task {
                None => "none",
                Some(false) => "unchecked",
                Some(true) => "checked",
            };
            let checkbox = if checkbox_offset != u16::MAX {
                let start = line.source_start() + checkbox_offset as usize;
                format!("{:?}", &md[start..start + 3])
            } else {
                "-".to_string()
            };
            format!(
                "ListItem ordered={ordered} number={number} task={task} indent={indent_cols} checkbox={checkbox}"
            )
        }
        LineKind::CodeFence { opening, .. } => {
            let language = line.fence_language(md);
            format!("CodeFence opening={opening} language={language:?}")
        }
        LineKind::CodeLine => "CodeLine".to_string(),
        LineKind::HorizontalRule => "HorizontalRule".to_string(),
        LineKind::Frontmatter { delimiter } => format!("Frontmatter delimiter={delimiter}"),
        LineKind::TableDelimiter => "TableDelimiter".to_string(),
        LineKind::SetextUnderline => "SetextUnderline".to_string(),
        LineKind::TableRow { is_header, .. } => {
            let col_count = doc.table_row_ref(line).map_or(0, |r| r.col_count());
            format!("TableRow header={is_header} cells={col_count}")
        }
    }
}

fn strike_report(md: &str, line: &ResolvedLine) -> String {
    let mut parts = Vec::new();
    for segment in line.styled_segments() {
        if segment.strike() {
            parts.push(format!("{:?}", &md[segment.source(line.source_start())]));
        }
    }
    if parts.is_empty() {
        "-".to_string()
    } else {
        parts.join(",")
    }
}

fn link_report(line: &ResolvedLine) -> String {
    let mut urls = Vec::new();
    for segment in line.styled_segments() {
        if let Some(url) = line.segment_link_url(segment) {
            urls.push(format!("{url:?}"));
        }
    }
    if urls.is_empty() {
        "-".to_string()
    } else {
        urls.join(",")
    }
}

fn map_status(md: &str, line: &ResolvedLine) -> String {
    for (idx, ch) in line.display_text(md).char_indices() {
        let src = line.display_to_source(idx);
        if !md.is_char_boundary(src) {
            return format!("fail boundary {src}");
        }
        match md[src..].chars().next() {
            Some(got) if got == ch => {}
            other => {
                return format!("fail display {ch:?}@{idx} source {other:?}@{src}");
            }
        }
    }
    "ok".to_string()
}

fn observe_line(md: &str, index: usize) -> String {
    let doc = parse_document(md);
    let line = doc.resolve_line(index, md);
    format!(
        "{} display={:?} strike={} link={} map={}",
        kind_report(md, &doc, &line),
        line.display_text(md),
        strike_report(md, &line),
        link_report(&line),
        map_status(md, &line),
    )
}

fn observe_doc(label: &str, md: &str) -> String {
    let doc = parse_document(md);
    let mut out = String::new();
    for index in 0..doc.lines.len() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(&format!("{label}[{index}] {}", observe_line(md, index)));
    }
    out
}

/// CommonMark examples 265, 266, 283, 296, and 302, plus GFM ordered tasks.
#[test]
fn markers_match_gfm() {
    let observed = format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        observe_doc("cm302", "1. foo\n2. bar\n3) baz"),
        observe_doc("cm296", "10) foo\n    - bar"),
        observe_doc("cm266", "1234567890. not ok"),
        observe_doc("cm265", "123456789. ok"),
        observe_doc("task", "1. [ ] first\n2. [x] second"),
        observe_doc("ex283", "1. foo\n2.\n3. bar"),
        observe_doc("eol_dot", "1."),
        observe_doc("eol_paren", "1)"),
        observe_doc("tab_dot", "1.\tfoo"),
        observe_doc("tab_paren", "1)\tfoo"),
        observe_doc("task_tab", "1. [ ]\tfoo"),
        observe_doc("task_eol", "1. [ ]"),
        observe_doc("task_x_eol", "1. [x]"),
        observe_doc("task_sp_eol", "1. [ ] "),
        observe_doc("task_tight", "1. [ ]foo"),
        observe_doc("task_gap", "1.  [ ] foo"),
        observe_doc("bullet_gap", "-  [ ] foo"),
        observe_doc("task_spaces", "1. [ ]  foo"),
        observe_doc("task_tabs", "1. [ ]\t\tbar"),
    );
    let expected = "\
cm302[0] ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"foo\" strike=- link=- map=ok
cm302[1] ListItem ordered=true number=2 task=none indent=0 checkbox=- display=\"bar\" strike=- link=- map=ok
cm302[2] ListItem ordered=true number=3 task=none indent=0 checkbox=- display=\"baz\" strike=- link=- map=ok
cm296[0] ListItem ordered=true number=10 task=none indent=0 checkbox=- display=\"foo\" strike=- link=- map=ok
cm296[1] ListItem ordered=false number=0 task=none indent=4 checkbox=- display=\"bar\" strike=- link=- map=ok
cm266[0] Paragraph display=\"1234567890. not ok\" strike=- link=- map=ok
cm265[0] ListItem ordered=true number=123456789 task=none indent=0 checkbox=- display=\"ok\" strike=- link=- map=ok
task[0] ListItem ordered=true number=1 task=unchecked indent=0 checkbox=\"[ ]\" display=\"first\" strike=- link=- map=ok
task[1] ListItem ordered=true number=2 task=checked indent=0 checkbox=\"[x]\" display=\"second\" strike=- link=- map=ok
ex283[0] ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"foo\" strike=- link=- map=ok
ex283[1] ListItem ordered=true number=2 task=none indent=0 checkbox=- display=\"\" strike=- link=- map=ok
ex283[2] ListItem ordered=true number=3 task=none indent=0 checkbox=- display=\"bar\" strike=- link=- map=ok
eol_dot[0] ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"\" strike=- link=- map=ok
eol_paren[0] ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"\" strike=- link=- map=ok
tab_dot[0] ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"foo\" strike=- link=- map=ok
tab_paren[0] ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"foo\" strike=- link=- map=ok
task_tab[0] ListItem ordered=true number=1 task=unchecked indent=0 checkbox=\"[ ]\" display=\"foo\" strike=- link=- map=ok
task_eol[0] ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"[ ]\" strike=- link=- map=ok
task_x_eol[0] ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"[x]\" strike=- link=- map=ok
task_sp_eol[0] ListItem ordered=true number=1 task=unchecked indent=0 checkbox=\"[ ]\" display=\"\" strike=- link=- map=ok
task_tight[0] ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"[ ]foo\" strike=- link=- map=ok
task_gap[0] ListItem ordered=true number=1 task=unchecked indent=0 checkbox=\"[ ]\" display=\"foo\" strike=- link=- map=ok
bullet_gap[0] ListItem ordered=false number=0 task=unchecked indent=0 checkbox=\"[ ]\" display=\"foo\" strike=- link=- map=ok
task_spaces[0] ListItem ordered=true number=1 task=unchecked indent=0 checkbox=\"[ ]\" display=\"foo\" strike=- link=- map=ok
task_tabs[0] ListItem ordered=true number=1 task=unchecked indent=0 checkbox=\"[ ]\" display=\"bar\" strike=- link=- map=ok";
    assert_eq!(observed, expected);
}

#[test]
fn task_eol_is_not_a_task() {
    for (source, line) in [
        (
            "1. [ ]",
            "ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"[ ]\" strike=- link=- map=ok",
        ),
        (
            "1. [x]",
            "ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"[x]\" strike=- link=- map=ok",
        ),
        (
            "1. [X]",
            "ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"[X]\" strike=- link=- map=ok",
        ),
        (
            "1) [ ]",
            "ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"[ ]\" strike=- link=- map=ok",
        ),
        (
            "- [ ]",
            "ListItem ordered=false number=0 task=none indent=0 checkbox=- display=\"[ ]\" strike=- link=- map=ok",
        ),
        (
            "1. [ ] ",
            "ListItem ordered=true number=1 task=unchecked indent=0 checkbox=\"[ ]\" display=\"\" strike=- link=- map=ok",
        ),
        (
            "1. [ ]\t",
            "ListItem ordered=true number=1 task=unchecked indent=0 checkbox=\"[ ]\" display=\"\" strike=- link=- map=ok",
        ),
    ] {
        assert_eq!(observe_line(source, 0), line, "{source:?}");
    }
}

#[test]
fn list_padding_is_one_to_four_columns() {
    for (source, ordered, task) in [
        ("1.  foo", true, "none"),
        ("1.   foo", true, "none"),
        ("1.    foo", true, "none"),
        ("1)  foo", true, "none"),
        ("1. \tfoo", true, "none"),
        ("1.  [ ] foo", true, "unchecked"),
        ("1.   [ ] foo", true, "unchecked"),
        ("1.    [ ] foo", true, "unchecked"),
        ("-  [ ] foo", false, "unchecked"),
    ] {
        let checkbox = if task == "none" {
            "-".to_string()
        } else {
            "\"[ ]\"".to_string()
        };
        let number = usize::from(ordered);
        assert_eq!(
            observe_line(source, 0),
            format!(
                "ListItem ordered={ordered} number={number} task={task} indent=0 checkbox={checkbox} display=\"foo\" strike=- link=- map=ok"
            ),
            "{source:?}"
        );
    }
    assert_eq!(
        observe_line("1.     foo", 0),
        "ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"    foo\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_line("1.     [ ] foo", 0),
        "ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"    [ ] foo\" strike=- link=- map=ok"
    );
}

/// A CR LF ending is not part of the line text. The marker scan still
/// treats that ending as the end of the marker, so these stay list items
/// and the display is the text before the CR.
#[test]
fn trailing_cr_stays_in_the_editor_line() {
    assert_eq!(
        observe_line("1.\r\n", 0),
        "ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_line("1)\r\n", 0),
        "ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_line("1. foo\r\n", 0),
        "ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"foo\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_line("1. [ ]\r\n", 0),
        "ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"[ ]\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_line("1. [ ] \r\n", 0),
        "ListItem ordered=true number=1 task=unchecked indent=0 checkbox=\"[ ]\" display=\"\" strike=- link=- map=ok"
    );
}

#[test]
fn unordered_task_uses_task_marker() {
    assert_eq!(
        observe_line("- [ ]\tfoo", 0),
        "ListItem ordered=false number=0 task=unchecked indent=0 checkbox=\"[ ]\" display=\"foo\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_line("- [ ]  foo", 0),
        "ListItem ordered=false number=0 task=unchecked indent=0 checkbox=\"[ ]\" display=\"foo\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_line("* [x] bar", 0),
        "ListItem ordered=false number=0 task=checked indent=0 checkbox=\"[x]\" display=\"bar\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_line("+ [ ] baz", 0),
        "ListItem ordered=false number=0 task=unchecked indent=0 checkbox=\"[ ]\" display=\"baz\" strike=- link=- map=ok"
    );
}

#[test]
fn task_bracket_accepts_tab_vt_ff() {
    for (source, checkbox) in [
        ("1. [\t] foo", "\"[\\t]\""),
        ("1. [\u{b}] foo", "\"[\\u{b}]\""),
        ("1. [\u{c}] foo", "\"[\\u{c}]\""),
    ] {
        assert_eq!(
            observe_line(source, 0),
            format!(
                "ListItem ordered=true number=1 task=unchecked indent=0 checkbox={checkbox} display=\"foo\" strike=- link=- map=ok"
            ),
            "{source:?}"
        );
    }
    assert_eq!(
        observe_line("1. [ ]\u{a0}foo", 0),
        "ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"[ ]\\u{a0}foo\" strike=- link=- map=ok"
    );
}

/// Examples 285 and 367: an empty marker does not interrupt a paragraph.
#[test]
fn empty_marker_does_not_interrupt_paragraph() {
    let ex285 = observe_doc("ex285", "foo\n*\n\nfoo\n1.\n");
    assert_eq!(
        ex285,
        "\
ex285[0] Paragraph display=\"foo\" strike=- link=- map=ok
ex285[1] Paragraph display=\"*\" strike=- link=- map=ok
ex285[2] Empty display=\"\" strike=- link=- map=ok
ex285[3] Paragraph display=\"foo\" strike=- link=- map=ok
ex285[4] Paragraph display=\"1.\" strike=- link=- map=ok
ex285[5] Empty display=\"\" strike=- link=- map=ok"
    );
    let ex367 = observe_doc("ex367", "*foo bar\n*\n");
    assert_eq!(
        ex367,
        "\
ex367[0] Paragraph display=\"*foo bar\" strike=- link=- map=ok
ex367[1] Paragraph display=\"*\" strike=- link=- map=ok
ex367[2] Empty display=\"\" strike=- link=- map=ok"
    );
    let dash = observe_doc("dash", "foo\n-\n");
    assert_eq!(
        dash,
        "\
dash[0] Paragraph display=\"foo\" strike=- link=- map=ok
dash[1] Paragraph display=\"-\" strike=- link=- map=ok
dash[2] Empty display=\"\" strike=- link=- map=ok"
    );
}

/// Example 304: after paragraph text, only an ordered marker with start 1 interrupts.
#[test]
fn ordered_marker_interrupts_only_when_start_is_one() {
    let paren = observe_doc(
        "paren304",
        "The number of windows in my house is\n14)  The number of doors is 6.\n",
    );
    assert_eq!(
        paren,
        "\
paren304[0] Paragraph display=\"The number of windows in my house is\" strike=- link=- map=ok
paren304[1] Paragraph display=\"14)  The number of doors is 6.\" strike=- link=- map=ok
paren304[2] Empty display=\"\" strike=- link=- map=ok"
    );
    let dot = observe_doc(
        "ex304",
        "The number of windows in my house is\n14.  The number of doors is 6.\n",
    );
    assert_eq!(
        dot,
        "\
ex304[0] Paragraph display=\"The number of windows in my house is\" strike=- link=- map=ok
ex304[1] Paragraph display=\"14.  The number of doors is 6.\" strike=- link=- map=ok
ex304[2] Empty display=\"\" strike=- link=- map=ok"
    );
    let start = observe_doc(
        "ex305",
        "The number of windows in my house is\n1.  The number of doors is 6.\n",
    );
    assert_eq!(
        start,
        "\
ex305[0] Paragraph display=\"The number of windows in my house is\" strike=- link=- map=ok
ex305[1] ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"The number of doors is 6.\" strike=- link=- map=ok
ex305[2] Empty display=\"\" strike=- link=- map=ok"
    );
    let start_paren = observe_doc(
        "paren305",
        "The number of windows in my house is\n1)  The number of doors is 6.\n",
    );
    assert_eq!(
        start_paren,
        "\
paren305[0] Paragraph display=\"The number of windows in my house is\" strike=- link=- map=ok
paren305[1] ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"The number of doors is 6.\" strike=- link=- map=ok
paren305[2] Empty display=\"\" strike=- link=- map=ok"
    );
}

/// A marker at column 4 or later is not a list item unless a parent item
/// contains it: at document level the line is indented code.
#[test]
fn marker_at_column_four_is_not_a_list_item() {
    let tabbed = observe_doc("tab", " \t63.\tnot\n");
    assert_eq!(
        tabbed,
        "\
tab[0] CodeLine display=\"63.\\tnot\" strike=- link=- map=ok
tab[1] Empty display=\"\" strike=- link=- map=ok"
    );
    let indented = observe_doc("code", "    - code\n");
    assert_eq!(
        indented,
        "\
code[0] CodeLine display=\"- code\" strike=- link=- map=ok
code[1] Empty display=\"\" strike=- link=- map=ok"
    );
    let nested = observe_doc("nest", "10) foo\n    - bar\n");
    assert_eq!(
        nested,
        "\
nest[0] ListItem ordered=true number=10 task=none indent=0 checkbox=- display=\"foo\" strike=- link=- map=ok
nest[1] ListItem ordered=false number=0 task=none indent=4 checkbox=- display=\"bar\" strike=- link=- map=ok
nest[2] Empty display=\"\" strike=- link=- map=ok"
    );
}

#[test]
fn checkbox_click_ticks_tab_vt_ff_and_unticks() {
    fn click(source: &str) -> String {
        let doc = parse_document(source);
        let Some(range) = doc.lines[0].checkbox_source() else {
            panic!("no checkbox in {source:?}");
        };
        let replacement = checkbox_click_replacement(&source[range.clone()]);
        let mut out = source.to_string();
        out.replace_range(range.clone(), replacement);
        out
    }

    assert_eq!(click("1. [\t] a"), "1. [x] a");
    assert_eq!(click("1. [\u{b}] a"), "1. [x] a");
    assert_eq!(click("1. [\u{c}] a"), "1. [x] a");
    assert_eq!(click("1) [\t] a"), "1) [x] a");
    assert_eq!(click("- [\t] a"), "- [x] a");
    assert_eq!(click("1. [ ] a"), "1. [x] a");
    assert_eq!(click("1. [x] a"), "1. [ ] a");
    assert_eq!(click("1. [X] a"), "1. [ ] a");
    assert_eq!(click(&click("1. [\t] a")), "1. [ ] a");
    assert_eq!(click(&click("1. [\u{b}] a")), "1. [ ] a");
    assert_eq!(click(&click("1. [\u{c}] a")), "1. [ ] a");
}

/// CommonMark list items, exception 1 (spec lines 4123–4129): an empty
/// marker, or an ordered marker whose start is not 1, does not interrupt
/// paragraph continuation text. That includes the paragraph inside a
/// parent item. A blank line ends the paragraph, and a start of 1 with
/// text still opens a nested list.
#[test]
fn nested_marker_does_not_interrupt_item_paragraph() {
    assert_eq!(
        observe_doc("star", "- foo\n  *\n"),
        "\
star[0] ListItem ordered=false number=0 task=none indent=0 checkbox=- display=\"foo\" strike=- link=- map=ok
star[1] Paragraph display=\"  *\" strike=- link=- map=ok
star[2] Empty display=\"\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_doc("one", "- foo\n  1.\n"),
        "\
one[0] ListItem ordered=false number=0 task=none indent=0 checkbox=- display=\"foo\" strike=- link=- map=ok
one[1] Paragraph display=\"  1.\" strike=- link=- map=ok
one[2] Empty display=\"\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_doc("two", "- foo\n  bar\n  2) baz\n"),
        "\
two[0] ListItem ordered=false number=0 task=none indent=0 checkbox=- display=\"foo\" strike=- link=- map=ok
two[1] Paragraph display=\"  bar\" strike=- link=- map=ok
two[2] Paragraph display=\"  2) baz\" strike=- link=- map=ok
two[3] Empty display=\"\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_doc("fourteen", "- parent\n  14) a\n"),
        "\
fourteen[0] ListItem ordered=false number=0 task=none indent=0 checkbox=- display=\"parent\" strike=- link=- map=ok
fourteen[1] Paragraph display=\"  14) a\" strike=- link=- map=ok
fourteen[2] Empty display=\"\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_doc("checked", "- parent\n  14) [x] a\n"),
        "\
checked[0] ListItem ordered=false number=0 task=none indent=0 checkbox=- display=\"parent\" strike=- link=- map=ok
checked[1] Paragraph display=\"  14) [x] a\" strike=- link=- map=ok
checked[2] Empty display=\"\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_doc("blank", "- parent\n\n  *\n"),
        "\
blank[0] ListItem ordered=false number=0 task=none indent=0 checkbox=- display=\"parent\" strike=- link=- map=ok
blank[1] Empty display=\"\" strike=- link=- map=ok
blank[2] ListItem ordered=false number=0 task=none indent=2 checkbox=- display=\"\" strike=- link=- map=ok
blank[3] Empty display=\"\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_doc("start", "- foo\n  1. x\n"),
        "\
start[0] ListItem ordered=false number=0 task=none indent=0 checkbox=- display=\"foo\" strike=- link=- map=ok
start[1] ListItem ordered=true number=1 task=none indent=2 checkbox=- display=\"x\" strike=- link=- map=ok
start[2] Empty display=\"\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_doc("after", "- parent\n\n  14) a\n"),
        "\
after[0] ListItem ordered=false number=0 task=none indent=0 checkbox=- display=\"parent\" strike=- link=- map=ok
after[1] Empty display=\"\" strike=- link=- map=ok
after[2] ListItem ordered=true number=14 task=none indent=2 checkbox=- display=\"a\" strike=- link=- map=ok
after[3] Empty display=\"\" strike=- link=- map=ok"
    );
}

/// Laziness (spec lines 4814–4821): `bar` continues the item, and `2. baz`
/// then starts a new list. `foo` then `2. baz` stays one paragraph
/// (example 304).
#[test]
fn ordered_marker_after_dedent_stays_list() {
    assert_eq!(
        observe_doc("lazy", "- foo\nbar\n2. baz\n"),
        "\
lazy[0] ListItem ordered=false number=0 task=none indent=0 checkbox=- display=\"foo\" strike=- link=- map=ok
lazy[1] Paragraph display=\"bar\" strike=- link=- map=ok
lazy[2] ListItem ordered=true number=2 task=none indent=0 checkbox=- display=\"baz\" strike=- link=- map=ok
lazy[3] Empty display=\"\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_doc("para", "foo\n2. baz\n"),
        "\
para[0] Paragraph display=\"foo\" strike=- link=- map=ok
para[1] Paragraph display=\"2. baz\" strike=- link=- map=ok
para[2] Empty display=\"\" strike=- link=- map=ok"
    );
}

/// Example 283 with CR LF: `2.\r` is an empty item, so `3. bar` stays item 3.
#[test]
fn crlf_empty_item_does_not_drop_next_item() {
    assert_eq!(
        observe_doc("crlf", "1. foo\r\n2.\r\n3. bar"),
        "\
crlf[0] ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"foo\" strike=- link=- map=ok
crlf[1] ListItem ordered=true number=2 task=none indent=0 checkbox=- display=\"\" strike=- link=- map=ok
crlf[2] ListItem ordered=true number=3 task=none indent=0 checkbox=- display=\"bar\" strike=- link=- map=ok"
    );
    assert_eq!(
        observe_doc("bare", "1.\rfoo"),
        "\
bare[0] ListItem ordered=true number=1 task=none indent=0 checkbox=- display=\"\" strike=- link=- map=ok
bare[1] Paragraph display=\"foo\" strike=- link=- map=ok"
    );
}

/// Exact `---`, `***`, and `___` are rules, including after HTML, which is
/// BASE (no HTML-block guard). Every other shape is the paragraph or list
/// BASE already parses.
#[test]
fn extended_rules_inside_html_stay_visible_text() {
    let outside_src = "Foo\n****\n";
    let outside = parse_document(outside_src);
    assert!(matches!(outside.lines[1].kind(), LineKind::HorizontalRule));
    assert_eq!(
        outside
            .resolve_line(1, outside_src)
            .display_text(outside_src),
        ""
    );
    assert_eq!(&outside_src[outside.lines[1].source()], "****");
    let kept = "- item\n<br>\n---\n";
    let list_rule = parse_document(kept);
    assert!(matches!(
        list_rule.lines[2].kind(),
        LineKind::HorizontalRule
    ));
    assert_eq!(list_rule.resolve_line(2, kept).display_text(kept), "");
    assert_eq!(&kept[list_rule.lines[2].source()], "---");
    let indented = "- item\n  <div>\n---\n";
    let indented_rule = parse_document(indented);
    assert!(matches!(
        indented_rule.lines[2].kind(),
        LineKind::HorizontalRule
    ));
    assert_eq!(
        indented_rule
            .resolve_line(2, indented)
            .display_text(indented),
        ""
    );
    assert_eq!(&indented[indented_rule.lines[2].source()], "---");
    let indented_blank = "- item\n\n  <div>\n---\n";
    let blank_rule = parse_document(indented_blank);
    assert!(matches!(
        blank_rule.lines[3].kind(),
        LineKind::HorizontalRule
    ));
    assert_eq!(
        blank_rule
            .resolve_line(3, indented_blank)
            .display_text(indented_blank),
        ""
    );
    assert_eq!(&indented_blank[blank_rule.lines[3].source()], "---");
    let div_rule = "<div>\n---\n";
    let div_doc = parse_document(div_rule);
    assert_eq!(&div_rule[div_doc.lines[1].source()], "---");
    assert_eq!(div_doc.resolve_line(1, div_rule).display_text(div_rule), "");
    assert!(matches!(div_doc.lines[1].kind(), LineKind::HorizontalRule));

    let cases = [
        ("<pre>\n****\n", 1, "****"),
        ("<div>\n****\n", 1, "****"),
        ("<!--\n****\n", 1, "****"),
        ("<script>\n****\n", 1, "****"),
        ("<pre>\n____\n", 1, "____"),
        ("<pre>\n_ _ _\n", 1, "_ _ _"),
        ("<pre>\n\n****\n", 2, "****"),
        ("Para\n<pre>\n****\n", 2, "****"),
        ("<pre>\n   ****\n", 1, "   ****"),
        ("<pre>\r****\r", 1, "****"),
        ("<pre>\n* * *\n", 1, "* * *"),
        ("<pre>\n- - -\n", 1, "- - -"),
        ("<pre>\n*\t*\t*\n", 1, "*\t*\t*"),
    ];
    for (src, index, raw) in cases {
        let doc = parse_document(src);
        let line = doc.resolve_line(index, src);
        assert_eq!(&src[line.source()], raw, "{src:?}");
        assert_eq!(line.display_text(src), "", "{src:?}");
        assert!(
            matches!(line.kind(), LineKind::HorizontalRule),
            "{src:?} kind {:?}",
            line.kind()
        );
    }
}

/// R6-9. Four spaces before `---` is indented code once a bare CR is a
/// line break, never a rule. Pulldown, which does not split CR,
/// returns one code block for the unsplit bytes. The editor shows `---`
/// as a code line, then paragraph `next`.
#[test]
fn four_space_dash_rule_after_bare_cr_is_code() {
    let src = "    ---\rnext\r";
    let doc = parse_document(src);
    assert!(
        !matches!(doc.lines[0].kind(), LineKind::HorizontalRule),
        "kind {:?}",
        doc.lines[0].kind()
    );
    assert!(matches!(doc.lines[0].kind(), LineKind::CodeLine));
    assert_eq!(doc.resolve_line(0, src).display_text(src), "---");
    assert_eq!(&src[doc.lines[0].source()], "    ---");
    assert!(matches!(doc.lines[1].kind(), LineKind::Paragraph));
    assert_eq!(doc.resolve_line(1, src).display_text(src), "next");
    assert_eq!(&src[doc.lines[1].source()], "next");
}

/// A line that stays text despite four columns of indent (a paragraph or
/// quote continuation, list content) parses every inline format, not
/// only the `**` that the flanking fallback used to catch.
#[test]
fn four_space_text_lines_parse_every_inline_format() {
    for src in [
        "foo\n    <u>x</u> `y` ~~z~~ *w*",
        "- item\n    <u>x</u> `y` ~~z~~ *w*",
        "> q\n    <u>x</u> `y` ~~z~~ *w*",
        "foo\n\t<u>x</u> `y` ~~z~~ *w*",
    ] {
        let doc = parse_document(src);
        let line = doc.resolve_line(1, src);
        assert!(
            matches!(line.kind(), LineKind::Paragraph),
            "{src:?}: {:?}",
            line.kind()
        );
        let base = line.source_start();
        let flags = |text: &str| {
            line.styled_segments()
                .iter()
                .find(|s| &src[s.source(base)] == text)
                .map(|s| (s.underline(), s.code(), s.strike(), s.italic()))
        };
        assert_eq!(flags("x"), Some((true, false, false, false)), "{src:?}");
        assert_eq!(flags("y"), Some((false, true, false, false)), "{src:?}");
        assert_eq!(flags("z"), Some((false, false, true, false)), "{src:?}");
        assert_eq!(flags("w"), Some((false, false, false, true)), "{src:?}");
    }
}

/// A blank line leaves the item open. Four spaces is two past `- `'s
/// content column, so the line is a rule. The same bytes at document
/// level are indented code.
#[test]
fn four_space_rule_inside_an_open_list_is_a_rule() {
    let top = "    ---\nnext\n";
    let top_doc = parse_document(top);
    assert!(matches!(top_doc.lines[0].kind(), LineKind::CodeLine));
    assert_eq!(top_doc.resolve_line(0, top).display_text(top), "---");

    let cases = [
        ("- item\n\n    ---\n", 2),
        ("1. item\n\n    ---\n", 2),
        ("10) item\n\n    ---\n", 2),
        ("- [ ] item\n\n    ---\n", 2),
        ("1. [ ] item\n\n    ---\n", 2),
        ("- a\n  - b\n\n    ---\n", 3),
        ("- a\n  - b\n    <!DOCTYPE html>\n    ---\n", 3),
    ];
    for (src, index) in cases {
        let doc = parse_document(src);
        assert!(
            matches!(doc.lines[index].kind(), LineKind::HorizontalRule),
            "{src:?} kind {:?}",
            doc.lines[index].kind()
        );
        assert_eq!(
            doc.resolve_line(index, src).display_text(src),
            "",
            "{src:?}"
        );
        assert_eq!(&src[doc.lines[index].source()], "    ---", "{src:?}");
    }
}

/// K1. A tab inside an open list is a column stop of 4, same as BASE
/// `leading_column`. Extra indent past the item content column is 2, so
/// the line is a rule. A tab at column 0 is indented code.
#[test]
fn tab_rule_inside_an_open_list_is_a_rule() {
    let top = "\t---\n";
    let top_doc = parse_document(top);
    assert!(matches!(top_doc.lines[0].kind(), LineKind::CodeLine));
    assert_eq!(top_doc.resolve_line(0, top).display_text(top), "---");
    assert_eq!(&top[top_doc.lines[0].source()], "\t---");

    let cases = [
        ("- item\n\n\t---\n", 2, "\t---"),
        ("- item\n\t___\n", 1, "\t___"),
        ("* item\n\t***\n", 1, "\t***"),
    ];
    for (src, index, source) in cases {
        let doc = parse_document(src);
        assert!(
            matches!(doc.lines[index].kind(), LineKind::HorizontalRule),
            "{src:?} kind {:?}",
            doc.lines[index].kind()
        );
        assert_eq!(
            doc.resolve_line(index, src).display_text(src),
            "",
            "{src:?}"
        );
        assert_eq!(&src[doc.lines[index].source()], source, "{src:?}");
    }
}

/// CommonMark allows tabs before and after a closing ATX hash run.
#[test]
fn tab_after_a_closing_hash_stays_in_the_heading_text() {
    let s1 = "# foo #\t";
    let doc = parse_document(s1);
    assert!(matches!(
        doc.lines[0].kind(),
        LineKind::Heading { level: 1 }
    ));
    assert_eq!(doc.resolve_line(0, s1).display_text(s1), "foo");

    let s2 = "# foo\t#";
    let kept = parse_document(s2);
    assert_eq!(kept.resolve_line(0, s2).display_text(s2), "foo");

    let s3 = "# foo\t";
    let trailed = parse_document(s3);
    assert_eq!(trailed.resolve_line(0, s3).display_text(s3), "foo\t");

    let s4 = "# foo #   ";
    let spaces = parse_document(s4);
    assert_eq!(spaces.resolve_line(0, s4).display_text(s4), "foo");

    let s5 = "### ###";
    let empty = parse_document(s5);
    assert_eq!(empty.resolve_line(0, s5).display_text(s5), "");

    let s6 = "#\t#";
    let tab_hash = parse_document(s6);
    assert!(matches!(
        tab_hash.lines[0].kind(),
        LineKind::Heading { level: 1 }
    ));
    assert_eq!(tab_hash.resolve_line(0, s6).display_text(s6), "");
}
fn shape_of(markdown: &str) -> String {
    let doc = parse_document(markdown);
    let mut out = String::new();
    for index in 0..doc.lines.len() {
        let line = doc.resolve_line(index, markdown);
        let mut code = line
            .styled_segments()
            .iter()
            .filter(|segment| segment.code())
            .map(|segment| markdown[segment.source(line.source_start())].to_string())
            .collect::<Vec<_>>();
        let disp = line.display_text(markdown);
        if matches!(line.kind(), LineKind::CodeLine) && !disp.is_empty() {
            code.push(disp.to_string());
        }
        let body = match line.kind() {
            LineKind::Empty => "Empty".to_string(),
            LineKind::Paragraph => "Paragraph".to_string(),
            LineKind::Heading { level } => format!("Heading level={level}"),
            LineKind::Blockquote => "Blockquote".to_string(),
            LineKind::ListItem { .. } => "ListItem".to_string(),
            LineKind::CodeFence { .. } => "CodeFence".to_string(),
            LineKind::CodeLine => "CodeLine".to_string(),
            LineKind::HorizontalRule => "HorizontalRule".to_string(),
            LineKind::Frontmatter { delimiter } => format!("Frontmatter delimiter={delimiter}"),
            LineKind::TableDelimiter => "TableDelimiter".to_string(),
            LineKind::SetextUnderline => "SetextUnderline".to_string(),
            LineKind::TableRow { is_header, .. } => {
                let row = doc.table_row_ref(&line).expect("table row metadata");
                let texts = row
                    .cells()
                    .map(|range| markdown[range].to_string())
                    .collect::<Vec<_>>();
                let align = row
                    .alignments
                    .iter()
                    .map(|align| match align {
                        TableColumnAlign::None => "none",
                        TableColumnAlign::Left => "left",
                        TableColumnAlign::Center => "center",
                        TableColumnAlign::Right => "right",
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                format!("TableRow header={is_header} align=[{align}] cells={texts:?}")
            }
        };
        out.push_str(&format!(
            "line[{index}] {body} display={:?} code={code:?}\n",
            line.display_text(markdown)
        ));
    }
    out
}

fn shape_mismatch(name: &str, markdown: &str, lines: &[&str]) -> Option<String> {
    let mut expected = String::new();
    for line in lines {
        expected.push_str(line);
        expected.push('\n');
    }
    let got = shape_of(markdown);
    if got == expected {
        None
    } else {
        Some(format!(
            "case {name}\n--- expected ---\n{expected}--- got ---\n{got}"
        ))
    }
}

#[test]
fn gfm_table_columns_follow_the_delimiter() {
    let mut mismatches = Vec::new();
    let mut check = |name: &str, markdown: &str, lines: &[&str]| {
        if let Some(mismatch) = shape_mismatch(name, markdown, lines) {
            mismatches.push(mismatch);
        }
    };
    check(
        "gfm198",
        "| foo | bar |\n| --- | --- |\n| baz | bim |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["foo", "bar"] display="| foo | bar |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["baz", "bim"] display="| baz | bim |" code=[]"#,
        ],
    );
    check(
        "gfm199",
        "| abc | defghi |\n:-: | -----------:\nbar | baz",
        &[
            r#"line[0] TableRow header=true align=[center,right] cells=["abc", "defghi"] display="| abc | defghi |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[center,right] cells=["bar", "baz"] display="bar | baz" code=[]"#,
        ],
    );
    check(
        "gfm200",
        "| f\\|oo  |\n| ------ |\n| b `\\|` az |\n| b **\\|** im |",
        &[
            r#"line[0] TableRow header=true align=[none] cells=["f\\|oo "] display="| f\\|oo  |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none] cells=["b `\\|` az"] display="| b `\\|` az |" code=["|"]"#,
            r#"line[3] TableRow header=false align=[none] cells=["b **\\|** im"] display="| b **\\|** im |" code=[]"#,
        ],
    );
    check(
        "gfm203",
        "| abc | def |\n| --- |\n| bar |",
        &[
            r#"line[0] Paragraph display="| abc | def |" code=[]"#,
            r#"line[1] Paragraph display="| --- |" code=[]"#,
            r#"line[2] Paragraph display="| bar |" code=[]"#,
        ],
    );
    check(
        "gfm204",
        "| abc | def |\n| --- | --- |\n| bar |\n| bar | baz | boo |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["abc", "def"] display="| abc | def |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["bar", ""] display="| bar |" code=[]"#,
            r#"line[3] TableRow header=false align=[none,none] cells=["bar", "baz"] display="| bar | baz | boo |" code=[]"#,
        ],
    );
    check(
        "code-pipe",
        "| a | b |\n| --- | --- |\n| `c|d` | e |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["`c|d`", "e"] display="| `c|d` | e |" code=["c|d"]"#,
        ],
    );
    check(
        "pipe-row-no-delim",
        "| a | b |\n| c | d |",
        &[
            r#"line[0] Paragraph display="| a | b |" code=[]"#,
            r#"line[1] Paragraph display="| c | d |" code=[]"#,
        ],
    );
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

fn align_label(align: &TableColumnAlign) -> &'static str {
    match align {
        TableColumnAlign::None => "none",
        TableColumnAlign::Left => "left",
        TableColumnAlign::Center => "center",
        TableColumnAlign::Right => "right",
    }
}

fn pulldown_align(align: &pulldown_cmark::Alignment) -> &'static str {
    match align {
        pulldown_cmark::Alignment::None => "none",
        pulldown_cmark::Alignment::Left => "left",
        pulldown_cmark::Alignment::Center => "center",
        pulldown_cmark::Alignment::Right => "right",
    }
}

fn exporter_table_options() -> pulldown_cmark::Options {
    let mut options = pulldown_cmark::Options::empty();
    options.insert(pulldown_cmark::Options::ENABLE_TABLES);
    options.insert(pulldown_cmark::Options::ENABLE_FOOTNOTES);
    options.insert(pulldown_cmark::Options::ENABLE_STRIKETHROUGH);
    options.insert(pulldown_cmark::Options::ENABLE_TASKLISTS);
    options
}

/// Column count, body-plus-header rows, alignments, and the in-table line mask.
fn editor_table_membership(markdown: &str) -> (String, Vec<bool>) {
    let doc = parse_document(markdown);
    let mut tables = Vec::new();
    let mut mask = Vec::new();
    let mut cols = 0usize;
    let mut rows = 0usize;
    let mut align = String::new();
    let mut in_table = false;
    for line in &doc.lines {
        let table_line = matches!(
            line.kind(),
            LineKind::TableRow { .. } | LineKind::TableDelimiter
        );
        mask.push(table_line);
        if table_line && !in_table {
            in_table = true;
            rows = 0;
        }
        if let Some(row) = doc.table_row_ref(line) {
            cols = row.alignments.len();
            rows += 1;
            align = row
                .alignments
                .iter()
                .map(align_label)
                .collect::<Vec<_>>()
                .join(",");
        }
        if in_table && !table_line {
            tables.push(format!("cols={cols} rows={rows} align={align}"));
            in_table = false;
        }
    }
    if in_table {
        tables.push(format!("cols={cols} rows={rows} align={align}"));
    }
    let sig = if tables.is_empty() {
        "none".to_string()
    } else {
        tables.join(" | ")
    };
    (sig, mask)
}

fn pulldown_table_membership(markdown: &str) -> (String, Vec<bool>) {
    let doc = parse_document(markdown);
    let mut mask = vec![false; doc.lines.len()];
    let mut tables = Vec::new();
    let mut current: Option<(usize, String, usize)> = None;
    let events =
        pulldown_cmark::Parser::new_ext(markdown, exporter_table_options()).into_offset_iter();
    for (event, range) in events {
        match event {
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Table(aligns)) => {
                let align = aligns
                    .iter()
                    .map(pulldown_align)
                    .collect::<Vec<_>>()
                    .join(",");
                current = Some((aligns.len(), align, 0));
                for (index, line) in doc.lines.iter().enumerate() {
                    if line.source_start() < range.end && line.source_end() > range.start {
                        mask[index] = true;
                    }
                }
            }
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::TableHead)
            | pulldown_cmark::Event::Start(pulldown_cmark::Tag::TableRow) => {
                if let Some(table) = current.as_mut() {
                    table.2 += 1;
                }
            }
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::Table) => {
                if let Some((cols, align, rows)) = current.take() {
                    tables.push(format!("cols={cols} rows={rows} align={align}"));
                }
            }
            _ => {}
        }
    }
    let sig = if tables.is_empty() {
        "none".to_string()
    } else {
        tables.join(" | ")
    };
    (sig, mask)
}

/// Exact kinds and cells for the checker cases plus GFM examples 198–205.
/// pulldown-cmark 0.12.2 with the exporter options is the oracle for which
/// lines belong to a table, and for the column count and alignment.
/// `double-backslash-pipe` stays a table: GFM says "If a backslash is itself
/// escaped, the following character is not", so an even run leaves a real pipe.
/// A delimiter indented four or more columns does not open a table.
#[test]
fn table_membership_kinds_and_cells() {
    let mut mismatches = Vec::new();
    let mut check = |name: &str, markdown: &str, lines: &[&str], preserved: bool| {
        if let Some(mismatch) = shape_mismatch(name, markdown, lines) {
            mismatches.push(mismatch);
        }
        let editor = editor_table_membership(markdown);
        let pulldown = pulldown_table_membership(markdown);
        let same = editor == pulldown;
        if preserved && same {
            mismatches.push(format!(
                "case {name} preserved divergence now matches pulldown\neditor {:?} {:?}\npulldown {:?} {:?}",
                editor.0, editor.1, pulldown.0, pulldown.1
            ));
        } else if !preserved && !same {
            mismatches.push(format!(
                "case {name} membership diverges from pulldown\neditor {:?} {:?}\npulldown {:?} {:?}",
                editor.0, editor.1, pulldown.0, pulldown.1
            ));
        }
    };
    check(
        "gfm198",
        "| foo | bar |\n| --- | --- |\n| baz | bim |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["foo", "bar"] display="| foo | bar |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["baz", "bim"] display="| baz | bim |" code=[]"#,
        ],
        false,
    );
    check(
        "gfm199",
        "| abc | defghi |\n:-: | -----------:\nbar | baz",
        &[
            r#"line[0] TableRow header=true align=[center,right] cells=["abc", "defghi"] display="| abc | defghi |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[center,right] cells=["bar", "baz"] display="bar | baz" code=[]"#,
        ],
        false,
    );
    check(
        "gfm200",
        "| f\\|oo  |\n| ------ |\n| b `\\|` az |\n| b **\\|** im |",
        &[
            r#"line[0] TableRow header=true align=[none] cells=["f\\|oo "] display="| f\\|oo  |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none] cells=["b `\\|` az"] display="| b `\\|` az |" code=["|"]"#,
            r#"line[3] TableRow header=false align=[none] cells=["b **\\|** im"] display="| b **\\|** im |" code=[]"#,
        ],
        false,
    );
    check(
        "gfm201",
        "| abc | def |\n| --- | --- |\n| bar | baz |\n> bar",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["abc", "def"] display="| abc | def |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["bar", "baz"] display="| bar | baz |" code=[]"#,
            r#"line[3] Blockquote display="bar" code=[]"#,
        ],
        false,
    );
    check(
        "gfm202",
        "| abc | def |\n| --- | --- |\n| bar | baz |\nbar\n\nbar",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["abc", "def"] display="| abc | def |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["bar", "baz"] display="| bar | baz |" code=[]"#,
            r#"line[3] TableRow header=false align=[none,none] cells=["bar", ""] display="bar" code=[]"#,
            r#"line[4] Empty display="" code=[]"#,
            r#"line[5] Paragraph display="bar" code=[]"#,
        ],
        false,
    );
    check(
        "gfm203",
        "| abc | def |\n| --- |\n| bar |",
        &[
            r#"line[0] Paragraph display="| abc | def |" code=[]"#,
            r#"line[1] Paragraph display="| --- |" code=[]"#,
            r#"line[2] Paragraph display="| bar |" code=[]"#,
        ],
        false,
    );
    check(
        "gfm204",
        "| abc | def |\n| --- | --- |\n| bar |\n| bar | baz | boo |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["abc", "def"] display="| abc | def |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["bar", ""] display="| bar |" code=[]"#,
            r#"line[3] TableRow header=false align=[none,none] cells=["bar", "baz"] display="| bar | baz | boo |" code=[]"#,
        ],
        false,
    );
    check(
        "gfm205",
        "| abc | def |\n| --- | --- |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["abc", "def"] display="| abc | def |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
        ],
        false,
    );
    check(
        "code-pipe",
        "| a | b |\n| --- | --- |\n| `c|d` | e |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["`c|d`", "e"] display="| `c|d` | e |" code=["c|d"]"#,
        ],
        false,
    );
    check(
        "no-delim",
        "| a | b |\n| c | d |",
        &[
            r#"line[0] Paragraph display="| a | b |" code=[]"#,
            r#"line[1] Paragraph display="| c | d |" code=[]"#,
        ],
        false,
    );
    check(
        "delim-wider",
        "| a | b |\n| --- | --- | --- |\n| x | y | z |",
        &[
            r#"line[0] Paragraph display="| a | b |" code=[]"#,
            r#"line[1] Paragraph display="| --- | --- | --- |" code=[]"#,
            r#"line[2] Paragraph display="| x | y | z |" code=[]"#,
        ],
        false,
    );
    check(
        "header-wider",
        "| a | b | c |\n| --- | --- |\n| x | y |",
        &[
            r#"line[0] Paragraph display="| a | b | c |" code=[]"#,
            r#"line[1] Paragraph display="| --- | --- |" code=[]"#,
            r#"line[2] Paragraph display="| x | y |" code=[]"#,
        ],
        false,
    );
    check(
        "one-col",
        "| a |\n| --- |\n| b |",
        &[
            r#"line[0] TableRow header=true align=[none] cells=["a"] display="| a |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none] cells=["b"] display="| b |" code=[]"#,
        ],
        false,
    );
    check(
        "delim-no-pipe-dash",
        "foo\n---\nbar",
        &[
            r#"line[0] Heading level=2 display="foo" code=[]"#,
            r#"line[1] SetextUnderline display="" code=[]"#,
            r#"line[2] Paragraph display="bar" code=[]"#,
        ],
        false,
    );
    check(
        "delim-no-pipe-colon",
        "foo\n:-:\nbar",
        &[
            r#"line[0] Paragraph display="foo" code=[]"#,
            r#"line[1] Paragraph display=":-:" code=[]"#,
            r#"line[2] Paragraph display="bar" code=[]"#,
        ],
        false,
    );
    check(
        "piped-header-bare-colon",
        "| foo |\n:-:\nbar",
        &[
            r#"line[0] Paragraph display="| foo |" code=[]"#,
            r#"line[1] Paragraph display=":-:" code=[]"#,
            r#"line[2] Paragraph display="bar" code=[]"#,
        ],
        false,
    );
    check(
        "pipe-only-header",
        "|\n| --- | --- |\n| a | b |",
        &[
            r#"line[0] Paragraph display="|" code=[]"#,
            r#"line[1] Paragraph display="| --- | --- |" code=[]"#,
            r#"line[2] Paragraph display="| a | b |" code=[]"#,
        ],
        false,
    );
    check(
        "pipe-only-body",
        "| a | b |\n| --- | --- |\n| c | d |\n|\n| e | f |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="|" code=[]"#,
            r#"line[4] Paragraph display="| e | f |" code=[]"#,
        ],
        false,
    );
    check(
        "pipe-only-tail",
        "| a | b |\n| --- | --- |\n|",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] Paragraph display="|" code=[]"#,
        ],
        false,
    );
    check(
        "double-pipe-body",
        "| a | b |\n| --- | --- |\n||",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["", ""] display="||" code=[]"#,
        ],
        false,
    );
    check(
        "empty-cells",
        "| a | | b |\n| --- | --- | --- |\n| | x | |",
        &[
            r#"line[0] TableRow header=true align=[none,none,none] cells=["a", "", "b"] display="| a | | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none,none] cells=["", "x", ""] display="| | x | |" code=[]"#,
        ],
        false,
    );
    check(
        "space-only-cells",
        "| a |     |\n| --- | --- |\n| b | c |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "   "] display="| a |     |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["b", "c"] display="| b | c |" code=[]"#,
        ],
        false,
    );
    check(
        "tab-only-cells",
        "| \tb | \t |\n| --- | --- |\n| c | d |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["\tb", "\t"] display="| \tb | \t |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
        ],
        false,
    );
    check(
        "escaped-pipe",
        "| a \\| b | c |\n| --- | --- |\n| d | e |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a \\| b", "c"] display="| a \\| b | c |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["d", "e"] display="| d | e |" code=[]"#,
        ],
        false,
    );
    check(
        "double-backslash-pipe",
        "| a \\\\| b |\n| --- | --- |\n| c | d |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a \\\\", "b"] display="| a \\\\| b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
        ],
        true,
    );
    check(
        "unequal-backticks-body",
        "| a | b |\n| --- | --- |\n| `c|d`` | e |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["`c", "d``"] display="| `c|d`` | e |" code=[]"#,
        ],
        false,
    );
    check(
        "unequal-backticks-header",
        "| `a|b`` | c |\n| --- | --- |\n| d | e |",
        &[
            r#"line[0] Paragraph display="| `a|b`` | c |" code=[]"#,
            r#"line[1] Paragraph display="| --- | --- |" code=[]"#,
            r#"line[2] Paragraph display="| d | e |" code=[]"#,
        ],
        false,
    );
    check(
        "unclosed-code",
        "| `a|b | c |\n| --- | --- |\n| d | e |",
        &[
            r#"line[0] Paragraph display="| `a|b | c |" code=[]"#,
            r#"line[1] Paragraph display="| --- | --- |" code=[]"#,
            r#"line[2] Paragraph display="| d | e |" code=[]"#,
        ],
        false,
    );
    check(
        "double-backtick-pipe",
        "| a | b |\n| --- | --- |\n| ``c|d`` | e |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["``c|d``", "e"] display="| ``c|d`` | e |" code=["c|d"]"#,
        ],
        false,
    );
    check(
        "blank-ends",
        "| a | b |\n| --- | --- |\n| c | d |\n\npara",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Empty display="" code=[]"#,
            r#"line[4] Paragraph display="para" code=[]"#,
        ],
        false,
    );
    check(
        "plain-row",
        "| a | b |\n| --- | --- |\nhello",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["hello", ""] display="hello" code=[]"#,
        ],
        false,
    );
    check(
        "list-ends",
        "| a | b |\n| --- | --- |\n| c | d |\n- item",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] ListItem display="item" code=[]"#,
        ],
        false,
    );
    check(
        "quote-ends",
        "| a | b |\n| --- | --- |\n| c | d |\n> bar",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Blockquote display="bar" code=[]"#,
        ],
        false,
    );
    check(
        "quote-no-space",
        "| a | b |\n| --- | --- |\n| c | d |\n>bar",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Blockquote display="bar" code=[]"#,
        ],
        false,
    );
    check(
        "fence-ends",
        "| a | b |\n| --- | --- |\n| c | d |\n```\ncode\n```",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] CodeFence display="" code=[]"#,
            r#"line[4] CodeLine display="code" code=["code"]"#,
            r#"line[5] CodeFence display="" code=[]"#,
        ],
        false,
    );
    // pulldown 0.12.2: code-open: / code-line / code-close.
    // HTML after the table: <pre><code>code\n</code></pre>
    // The tilde fence ends the table and holds `code`, as pulldown does.
    check(
        "tilde-fence",
        "| a | b |\n| --- | --- |\n| c | d |\n~~~\ncode\n~~~",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] CodeFence display="" code=[]"#,
            r#"line[4] CodeLine display="code" code=["code"]"#,
            r#"line[5] CodeFence display="" code=[]"#,
        ],
        false,
    );
    check(
        "heading-ends",
        "| a | b |\n| --- | --- |\n| c | d |\n# heading",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Heading level=1 display="heading" code=[]"#,
        ],
        false,
    );
    check(
        "hr-exact",
        "| a | b |\n| --- | --- |\n| c | d |\n---",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] HorizontalRule display="" code=[]"#,
        ],
        false,
    );
    check(
        "hr-four-dash",
        "| a | b |\n| --- | --- |\n| c | d |\n----",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] HorizontalRule display="" code=[]"#,
        ],
        false,
    );
    check(
        "hr-four-star",
        "| a | b |\n| --- | --- |\n| c | d |\n****",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] HorizontalRule display="" code=[]"#,
        ],
        false,
    );
    check(
        "hr-four-under",
        "| a | b |\n| --- | --- |\n| c | d |\n____",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] HorizontalRule display="" code=[]"#,
        ],
        false,
    );
    check(
        "hr-spaced-dash",
        "| a | b |\n| --- | --- |\n| c | d |\n- - -",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] HorizontalRule display="" code=[]"#,
        ],
        false,
    );
    check(
        "hr-spaced-star",
        "| a | b |\n| --- | --- |\n| c | d |\n* * *",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] HorizontalRule display="" code=[]"#,
        ],
        false,
    );
    check(
        "hr-star-pairs",
        "| a | b |\n| --- | --- |\n| c | d |\n** ** **",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] HorizontalRule display="" code=[]"#,
        ],
        false,
    );
    check(
        "hr-indented-four-dash",
        "| a | b |\n| --- | --- |\n| c | d |\n   ----",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] HorizontalRule display="" code=[]"#,
        ],
        false,
    );
    // Main builds a ListItem for a paren ordered marker.
    check(
        "paren-list",
        "| a | b |\n| --- | --- |\n| c | d |\n1) item",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] ListItem display="item" code=[]"#,
        ],
        false,
    );
    check(
        "html-div",
        "| a | b |\n| --- | --- |\n| c | d |\n<div>",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="<div>" code=[]"#,
        ],
        false,
    );
    check(
        "html-pre",
        "| a | b |\n| --- | --- |\n| c | d |\n<pre>",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="<pre>" code=[]"#,
        ],
        false,
    );
    check(
        "html-comment",
        "| a | b |\n| --- | --- |\n| c | d |\n<!--",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="<!--" code=[]"#,
        ],
        false,
    );
    check(
        "html-pi",
        "| a | b |\n| --- | --- |\n| c | d |\n<?",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="<?" code=[]"#,
        ],
        false,
    );
    check(
        "html-decl",
        "| a | b |\n| --- | --- |\n| c | d |\n<!DOCTYPE html>",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="<!DOCTYPE html>" code=[]"#,
        ],
        false,
    );
    check(
        "html-cdata",
        "| a | b |\n| --- | --- |\n| c | d |\n<![CDATA[",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="<![CDATA[" code=[]"#,
        ],
        false,
    );
    check(
        "indent4-table",
        "    | a | b |\n    | --- | --- |\n    | c | d |",
        &[
            r#"line[0] CodeLine display="| a | b |" code=["| a | b |"]"#,
            r#"line[1] CodeLine display="| --- | --- |" code=["| --- | --- |"]"#,
            r#"line[2] CodeLine display="| c | d |" code=["| c | d |"]"#,
        ],
        false,
    );
    check(
        "indent4-delim",
        "| a | b |\n    | --- | --- |\n| c | d |",
        &[
            r#"line[0] Paragraph display="| a | b |" code=[]"#,
            r#"line[1] Paragraph display="    | --- | --- |" code=[]"#,
            r#"line[2] Paragraph display="| c | d |" code=[]"#,
        ],
        false,
    );
    check(
        "indent3-table",
        "   | a | b |\n   | --- | --- |\n   | c | d |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="   | a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="   | c | d |" code=[]"#,
        ],
        false,
    );
    check(
        "crlf",
        "| a | b |\r\n| --- | --- |\r\n| c | d |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
        ],
        false,
    );
    check(
        "multibyte",
        "| 你好 | 世界 |\n| --- | --- |\n| 😀 | ខ |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["你好", "世界"] display="| 你好 | 世界 |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["😀", "ខ"] display="| 😀 | ខ |" code=[]"#,
        ],
        false,
    );
    check(
        "delim-inner-space",
        "| a | b |\n| : --- | --- : |\n| c | d |",
        &[
            r#"line[0] TableRow header=true align=[left,right] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[left,right] cells=["c", "d"] display="| c | d |" code=[]"#,
        ],
        false,
    );
    check(
        "delim-tab",
        "| a | b |\n|\t---\t|\t---\t|\n| c | d |",
        &[
            r#"line[0] Paragraph display="| a | b |" code=[]"#,
            r#"line[1] Paragraph display="|\t---\t|\t---\t|" code=[]"#,
            r#"line[2] Paragraph display="| c | d |" code=[]"#,
        ],
        false,
    );
    check(
        "inside-fence",
        "```\n| a | b |\n| --- | --- |\n```",
        &[
            r#"line[0] CodeFence display="" code=[]"#,
            r#"line[1] CodeLine display="| a | b |" code=["| a | b |"]"#,
            r#"line[2] CodeLine display="| --- | --- |" code=["| --- | --- |"]"#,
            r#"line[3] CodeFence display="" code=[]"#,
        ],
        false,
    );
    check(
        "after-fence",
        "```\ncode\n```\n| a | b |\n| --- | --- |\n| c | d |",
        &[
            r#"line[0] CodeFence display="" code=[]"#,
            r#"line[1] CodeLine display="code" code=["code"]"#,
            r#"line[2] CodeFence display="" code=[]"#,
            r#"line[3] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[4] TableDelimiter display="" code=[]"#,
            r#"line[5] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
        ],
        false,
    );
    check(
        "unclosed-fence",
        "```\n| a | b |\n| --- | --- |\n| c | d |",
        &[
            r#"line[0] CodeFence display="" code=[]"#,
            r#"line[1] CodeLine display="| a | b |" code=["| a | b |"]"#,
            r#"line[2] CodeLine display="| --- | --- |" code=["| --- | --- |"]"#,
            r#"line[3] CodeLine display="| c | d |" code=["| c | d |"]"#,
        ],
        false,
    );
    check(
        "header-no-pipe",
        "hello\n| --- |\nworld",
        &[
            r#"line[0] Paragraph display="hello" code=[]"#,
            r#"line[1] Paragraph display="| --- |" code=[]"#,
            r#"line[2] Paragraph display="world" code=[]"#,
        ],
        false,
    );
    check(
        "header-code-only-pipe",
        "`a|b`\n| --- |\nc",
        &[
            r#"line[0] Paragraph display="a|b" code=["a|b"]"#,
            r#"line[1] Paragraph display="| --- |" code=[]"#,
            r#"line[2] Paragraph display="c" code=[]"#,
        ],
        false,
    );
    check(
        "align-four",
        "| a | b | c | d |\n| :--- | :---: | ---: | --- |\n| e | f | g | h |",
        &[
            r#"line[0] TableRow header=true align=[left,center,right,none] cells=["a", "b", "c", "d"] display="| a | b | c | d |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[left,center,right,none] cells=["e", "f", "g", "h"] display="| e | f | g | h |" code=[]"#,
        ],
        false,
    );
    check(
        "single-hyphen",
        "| a | b |\n| - | - |\n| c | d |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
        ],
        false,
    );
    check(
        "delim-empty-cell",
        "| a | b |\n| --- || --- |\n| c | d |",
        &[
            r#"line[0] Paragraph display="| a | b |" code=[]"#,
            r#"line[1] Paragraph display="| --- || --- |" code=[]"#,
            r#"line[2] Paragraph display="| c | d |" code=[]"#,
        ],
        false,
    );
    check(
        "body-looks-like-delim",
        "| a | b |\n| --- | --- |\n| c | d |\n| --- | --- |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] TableRow header=false align=[none,none] cells=["---", "---"] display="| --- | --- |" code=[]"#,
        ],
        false,
    );
    check(
        "two-tables",
        "| a | b |\n| --- | --- |\n| c | d |\n\n| e | f |\n| --- | --- |\n| g | h |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Empty display="" code=[]"#,
            r#"line[4] TableRow header=true align=[none,none] cells=["e", "f"] display="| e | f |" code=[]"#,
            r#"line[5] TableDelimiter display="" code=[]"#,
            r#"line[6] TableRow header=false align=[none,none] cells=["g", "h"] display="| g | h |" code=[]"#,
        ],
        false,
    );
    check(
        "code-escaped-pipe-cell",
        "| a | b |\n| --- | --- |\n| c `\\|` d | e |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c `\\|` d", "e"] display="| c `\\|` d | e |" code=["|"]"#,
        ],
        false,
    );
    check(
        "ws-line-ends",
        "| a | b |\n| --- | --- |\n| c | d |\n   \n| e | f |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Empty display="   " code=[]"#,
            r#"line[4] Paragraph display="| e | f |" code=[]"#,
        ],
        false,
    );
    check(
        "tab-line",
        "| a | b |\n| --- | --- |\n| c | d |\n\t\n| e | f |",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Empty display="\t" code=[]"#,
            r#"line[4] Paragraph display="| e | f |" code=[]"#,
        ],
        false,
    );
    check(
        "ordered-list",
        "| a | b |\n| --- | --- |\n| c | d |\n1. item",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] ListItem display="item" code=[]"#,
        ],
        false,
    );
    check(
        "ordered-two",
        "| a | b |\n| --- | --- |\n| c | d |\n2. item",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] ListItem display="item" code=[]"#,
        ],
        false,
    );
    check(
        "ordered-ten",
        "| a | b |\n| --- | --- |\n| c | d |\n1234567890. item",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] TableRow header=false align=[none,none] cells=["1234567890. item", ""] display="1234567890. item" code=[]"#,
        ],
        false,
    );
    check(
        "task-list",
        "| a | b |\n| --- | --- |\n| c | d |\n- [ ] item",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] ListItem display="item" code=[]"#,
        ],
        false,
    );
    check(
        "indent4-body",
        "| a | b |\n| --- | --- |\n| c | d |\n    more",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] TableRow header=false align=[none,none] cells=["more", ""] display="    more" code=[]"#,
        ],
        false,
    );
    check(
        "indent4-bare",
        "    a | b\n    --- | ---\n    c | d",
        &[
            r#"line[0] CodeLine display="a | b" code=["a | b"]"#,
            r#"line[1] CodeLine display="--- | ---" code=["--- | ---"]"#,
            r#"line[2] CodeLine display="c | d" code=["c | d"]"#,
        ],
        false,
    );
    check(
        "no-outer-pipes",
        "a | b\n--- | ---\nc | d",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="a | b" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="c | d" code=[]"#,
        ],
        false,
    );
    check(
        "short-header-match",
        "a | b | c\n--- | ---",
        &[
            r#"line[0] Paragraph display="a | b | c" code=[]"#,
            r#"line[1] Paragraph display="--- | ---" code=[]"#,
        ],
        false,
    );
    check(
        "indent4-hr",
        "| a | b |\n| --- | --- |\n| c | d |\n    ----",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="    ----" code=[]"#,
        ],
        false,
    );
    check(
        "tab-hr",
        "| a | b |\n| --- | --- |\n| c | d |\n\t----",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="\t----" code=[]"#,
        ],
        false,
    );
    check(
        "indent4-heading",
        "| a | b |\n| --- | --- |\n| c | d |\n    # heading",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="    # heading" code=[]"#,
        ],
        false,
    );
    check(
        "tab-heading",
        "| a | b |\n| --- | --- |\n| c | d |\n\t# heading",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="\t# heading" code=[]"#,
        ],
        false,
    );
    check(
        "indent4-quote",
        "| a | b |\n| --- | --- |\n| c | d |\n    > bar",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="    > bar" code=[]"#,
        ],
        false,
    );
    check(
        "tab-quote",
        "| a | b |\n| --- | --- |\n| c | d |\n\t> bar",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="\t> bar" code=[]"#,
        ],
        false,
    );
    // Main leaves a four-column marker outside a parent item as text.
    check(
        "indent4-list",
        "| a | b |\n| --- | --- |\n| c | d |\n    - item",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="    - item" code=[]"#,
        ],
        false,
    );
    check(
        "indent4-html",
        "| a | b |\n| --- | --- |\n| c | d |\n    <div>",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="    <div>" code=[]"#,
        ],
        false,
    );
    check(
        "tab-html",
        "| a | b |\n| --- | --- |\n| c | d |\n\t<div>",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="\t<div>" code=[]"#,
        ],
        false,
    );
    // `    ~~~` right after a row is not indented code (it cannot follow
    // the table without a blank line), so it stays text; the column-0
    // `~~~` below opens a fence that runs to the end.
    check(
        "indent4-tilde",
        "| a | b |\n| --- | --- |\n| c | d |\n    ~~~\ncode\n~~~",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="    ~~~" code=[]"#,
            r#"line[4] Paragraph display="code" code=[]"#,
            r#"line[5] CodeFence display="" code=[]"#,
        ],
        false,
    );
    // Top-level 4-space backtick line after a table stays paragraph text like `~~~`.
    check(
        "tail-fence-indent4",
        "| a | b |\n| --- | --- |\n| c | d |\n    ```\ncode",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="    ```" code=[]"#,
            r#"line[4] Paragraph display="code" code=[]"#,
        ],
        false,
    );
    check(
        "indent4-footnote",
        "| a | b |\n| --- | --- |\n| c | d |\n    [^1]: note",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="    [^1]: note" code=[]"#,
        ],
        false,
    );
    check(
        "tab-delim",
        "| a | b |\n\t| --- | --- |\n| c | d |",
        &[
            r#"line[0] Paragraph display="| a | b |" code=[]"#,
            r#"line[1] Paragraph display="\t| --- | --- |" code=[]"#,
            r#"line[2] Paragraph display="| c | d |" code=[]"#,
        ],
        false,
    );
    check(
        "space-tab-delim",
        "| a | b |\n \t| --- | --- |\n| c | d |",
        &[
            r#"line[0] Paragraph display="| a | b |" code=[]"#,
            r#"line[1] Paragraph display=" \t| --- | --- |" code=[]"#,
            r#"line[2] Paragraph display="| c | d |" code=[]"#,
        ],
        false,
    );
    check(
        "tail-footnote",
        "| a | b |\n| --- | --- |\n| c | d |\n[^1]: note",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="[^1]: note" code=[]"#,
        ],
        false,
    );
    check(
        "tail-footnote-name",
        "| a | b |\n| --- | --- |\n| c | d |\n[^note]: text",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Paragraph display="[^note]: text" code=[]"#,
        ],
        false,
    );
    check(
        "backtick-info",
        "| a | b |\n| --- | --- |\n| c | d |\n``` not`fence",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] TableRow header=false align=[none,none] cells=["``` not`fence", ""] display="``` not`fence" code=[]"#,
        ],
        false,
    );
    // A tilde fence holds the table text as code, as pulldown does.
    check(
        "inside-tilde",
        "~~~\n| a | b |\n| --- | --- |\n| c | d |\n~~~",
        &[
            r#"line[0] CodeFence display="" code=[]"#,
            r#"line[1] CodeLine display="| a | b |" code=["| a | b |"]"#,
            r#"line[2] CodeLine display="| --- | --- |" code=["| --- | --- |"]"#,
            r#"line[3] CodeLine display="| c | d |" code=["| c | d |"]"#,
            r#"line[4] CodeFence display="" code=[]"#,
        ],
        false,
    );
    check(
        "tail-vtab",
        "| a | b |\n| --- | --- |\n| c | d |\n\u{000b}",
        &[
            r#"line[0] TableRow header=true align=[none,none] cells=["a", "b"] display="| a | b |" code=[]"#,
            r#"line[1] TableDelimiter display="" code=[]"#,
            r#"line[2] TableRow header=false align=[none,none] cells=["c", "d"] display="| c | d |" code=[]"#,
            r#"line[3] Empty display="\u{b}" code=[]"#,
        ],
        false,
    );
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

fn wrap_snippet_contexts(inner: &str) -> Vec<(&'static str, String)> {
    vec![
        ("line1", inner.to_string()),
        ("line2", format!("x\n{inner}")),
        ("list", format!("- {inner}")),
        ("heading", format!("# {inner}")),
        ("quote", format!("> {inner}")),
        ("table", format!("| {inner} | z |\n| --- | --- |")),
    ]
}

fn word_style(md: &str, word: &str) -> (bool, bool, bool, bool, bool) {
    let start = md
        .find(word)
        .unwrap_or_else(|| panic!("{word:?} not in {md:?}"));
    let end = start + word.len();
    let doc = parse_document(md);
    let segs: Vec<_> = (0..doc.lines.len())
        .flat_map(|i| {
            doc.resolve_line(i, md)
                .abs_styled_segments()
                .collect::<Vec<_>>()
        })
        .filter(|s| s.source.start < end && s.source.end > start)
        .collect();
    let Some(s) = segs.first() else {
        return (false, false, false, false, false);
    };
    (s.bold, s.italic, s.underline, s.strike, s.code)
}

fn display_of(md: &str, line: usize) -> String {
    parse_document(md)
        .resolve_line(line, md)
        .display_text(md)
        .to_string()
}

#[test]
fn unmatched_stars_on_a_long_line_keep_valid_emphasis() {
    let stars = "* ".repeat(300_000);
    let markdown = format!("text {stars}**bold** and *italic*");
    let parsed = parse_document(&markdown);
    let line = parsed.resolve_line(0, &markdown);
    assert_eq!(
        line.display_text(&markdown),
        format!("text {stars}bold and italic")
    );
    let pairs: Vec<_> = line.inline_pairs().map(|pair| pair.kind).collect();
    assert_eq!(pairs, [InlineTagKind::Bold, InlineTagKind::Italic]);
}

/// Already-parsed pairs must not be re-synthesized when `base > 0`.
/// Line 2, list items, headings, quotes, and table cells all use a
/// non-zero base; without adding it, outer underline is overwritten.
#[test]
fn synthesize_does_not_clobber_parsed_pairs_when_base_is_nonzero() {
    for (label, md) in wrap_snippet_contexts("<u>**hello**</u>") {
        assert_eq!(
            word_style(&md, "hello"),
            (true, false, true, false, false),
            "{label}: underline+bold lost in {md:?}"
        );
    }
    for (label, md) in wrap_snippet_contexts("<u>*hi*</u>") {
        assert_eq!(
            word_style(&md, "hi"),
            (false, true, true, false, false),
            "{label}: underline+italic lost in {md:?}"
        );
    }
    // The exact quote and table repros from the bug report.
    assert_eq!(
        word_style("> <u>*hi*</u> x", "hi"),
        (false, true, true, false, false),
        "quote repro dropped underline"
    );
    assert_eq!(
        word_style("| <u>**a**</u> | b |\n| --- | --- |", "a"),
        (true, false, true, false, false),
        "table-cell repro dropped underline"
    );
}

/// A closer preceded by a space is not right-flanking; the pair must
/// stay literal instead of italicizing the preceding word.
#[test]
fn synthesize_skips_closer_preceded_by_whitespace() {
    for (label, md) in wrap_snippet_contexts("x*foo *bar") {
        let (bold, italic, underline, strike, code) = word_style(&md, "foo");
        assert!(
            !bold && !italic && !underline && !strike && !code,
            "{label}: foo was styled in {md:?}"
        );
        let doc = parse_document(&md);
        let line = (0..doc.lines.len())
            .map(|i| doc.resolve_line(i, &md))
            .find(|l| l.display_text(&md).contains("foo"))
            .unwrap_or_else(|| doc.resolve_line(0, &md));
        assert!(
            line.display_text(&md).contains('*'),
            "{label}: asterisks were hidden in {:?} of {md:?}",
            line.display_text(&md)
        );
    }
    assert_eq!(display_of("x*foo *bar", 0), "x*foo *bar");
    assert_eq!(display_of("x\nx*foo *bar", 1), "x*foo *bar");
}

/// Synthesizing an outer pair must OR the new style onto nested
/// segments instead of replacing them with a single un-nested span.
#[test]
fn synthesize_ors_style_onto_nested_segments() {
    for (label, md) in wrap_snippet_contexts("x*a **b** c*y") {
        assert_eq!(
            word_style(&md, "a"),
            (false, true, false, false, false),
            "{label}: a lost italic in {md:?}"
        );
        assert_eq!(
            word_style(&md, "b"),
            (true, true, false, false, false),
            "{label}: b is not bold+italic in {md:?}"
        );
        assert_eq!(
            word_style(&md, "c"),
            (false, true, false, false, false),
            "{label}: c lost italic in {md:?}"
        );
        let doc = parse_document(&md);
        if label != "table" {
            let line = (0..doc.lines.len())
                .map(|i| doc.resolve_line(i, &md))
                .find(|l| {
                    l.styled_segments()
                        .iter()
                        .any(|s| md.get(s.source(l.source_start())) == Some("b"))
                })
                .unwrap_or_else(|| doc.resolve_line(0, &md));
            assert!(
                !line.display_text(&md).contains('*'),
                "{label}: raw markers in {:?} of {md:?}",
                line.display_text(&md)
            );
        }
    }
}

// --- Tabs shown as spaces in raw rows ---

#[test]
fn expand_tabs_pads_to_the_next_stop_and_maps_offsets() {
    let (display, map) = RowOffsetMap::expand_tabs("a\tbc\td", 100, 4).unwrap();
    assert_eq!(display, "a   bc  d");
    // Source offsets: a=100, tab=101, b=102, c=103, tab=104, d=105, end=106.
    let shown: Vec<usize> = (100..=106).map(|src| map.source_to_display(src)).collect();
    assert_eq!(shown, vec![0, 1, 4, 5, 6, 8, 9]);
    // Rows without a tab are left to the identity map.
    assert!(RowOffsetMap::expand_tabs("abc", 0, 4).is_none());
    assert!(RowOffsetMap::expand_tabs("a\tb", 0, 0).is_none());
}

#[test]
fn clicking_in_or_after_a_tab_lands_on_the_nearer_edge() {
    let (display, map) = RowOffsetMap::expand_tabs("\tx", 10, 4).unwrap();
    assert_eq!(display, "    x");
    // Display columns 0..=1 are the tab's first half, 2..=3 the second.
    assert_eq!(map.display_to_source(0), 10);
    assert_eq!(map.display_to_source(1), 10);
    assert_eq!(map.display_to_source(2), 11);
    assert_eq!(map.display_to_source(3), 11);
    // Clicking right after the tab, on or past "x", puts the caret by "x".
    assert_eq!(map.display_to_source(4), 11);
    assert_eq!(map.display_to_source(5), 12);
}

#[test]
fn selection_across_tabs_maps_both_ends() {
    let (_, map) = RowOffsetMap::expand_tabs("a\t\tb", 0, 4).unwrap();
    // Selecting "\t\t" (source 1..3) covers display columns 1..8.
    assert_eq!(map.source_to_display(1), 1);
    assert_eq!(map.source_to_display(3), 8);
    assert_eq!(map.display_to_source(8), 3);
}

#[test]
fn expanded_tabs_keep_multibyte_text_aligned() {
    let (display, map) = RowOffsetMap::expand_tabs("é\tü", 0, 4).unwrap();
    assert_eq!(display, "é   ü");
    // é is 2 bytes: the tab is source 2..3 and display 2..5.
    assert_eq!(map.source_to_display(2), 2);
    assert_eq!(map.source_to_display(3), 5);
    assert_eq!(map.display_to_source(5), 3);
}

#[test]
fn tab_indented_list_items_count_tab_stop_columns() {
    let doc = parse_document("- parent\n\t- child\n\t\t- grandchild\n\u{00a0}- nbsp");
    assert!(matches!(
        doc.lines[0].kind(),
        LineKind::ListItem { indent_cols: 0, .. }
    ));
    assert!(matches!(
        doc.lines[1].kind(),
        LineKind::ListItem { indent_cols: 4, .. }
    ));
    assert!(matches!(
        doc.lines[2].kind(),
        LineKind::ListItem { indent_cols: 8, .. }
    ));
    assert_eq!(doc.lines[3].kind(), LineKind::Paragraph);
    assert!(scan_list_marker("\u{00a0}- nbsp").is_none());
}

#[test]
fn blockquotes_accept_optional_space_tab_eol_and_max_three_cols() {
    let src = ">foo\n>\tbar\n>\n   > baz\n\n    > code\npara\n\t> text";
    let doc = parse_document(src);
    assert_eq!(doc.lines[0].kind(), LineKind::Blockquote);
    assert_eq!(doc.resolve_line(0, src).display_text(src), "foo");
    assert_eq!(doc.lines[1].kind(), LineKind::Blockquote);
    assert_eq!(doc.resolve_line(1, src).display_text(src), "bar");
    assert_eq!(doc.lines[2].kind(), LineKind::Blockquote);
    assert_eq!(doc.resolve_line(2, src).display_text(src), "");
    assert_eq!(doc.lines[3].kind(), LineKind::Blockquote);
    assert_eq!(doc.resolve_line(3, src).display_text(src), "baz");
    assert_eq!(doc.lines[5].kind(), LineKind::CodeLine);
    assert_eq!(doc.lines[7].kind(), LineKind::Paragraph);
}

#[test]
fn top_level_four_space_backticks_do_not_swallow_document() {
    let after_heading = parse_document("# Title\n    ```\nrest of note");
    assert_eq!(after_heading.lines[1].kind(), LineKind::CodeLine);
    assert_eq!(after_heading.lines[2].kind(), LineKind::Paragraph);

    let after_blank = parse_document("intro\n\n    ```\nrest of note");
    assert_eq!(after_blank.lines[2].kind(), LineKind::CodeLine);
    assert_eq!(after_blank.lines[3].kind(), LineKind::Paragraph);

    let after_para = parse_document("intro\n    ```\nrest of note");
    assert_eq!(after_para.lines[1].kind(), LineKind::Paragraph);
    assert_eq!(after_para.lines[2].kind(), LineKind::Paragraph);
}

#[test]
fn blockquote_indent_counts_from_the_list_item_content_column() {
    let kind_of = |src: &str, line: usize| parse_document(src).lines[line].kind();
    // Inside an item the indent is relative to its content column.
    assert_eq!(kind_of("- item\n\n    > quote", 2), LineKind::Blockquote);
    assert_eq!(kind_of("10. item\n    > quote", 1), LineKind::Blockquote);
    assert_eq!(kind_of("- a\n  - b\n      > deep", 2), LineKind::Blockquote);
    // Capped at 3 columns at the margin.
    assert_eq!(kind_of("para\n\n    > code", 2), LineKind::CodeLine);
}

#[test]
fn link_stack_advances_across_nested_closers_and_linked_images() {
    let bold_link = "[**bold**](https://example.com)";
    let doc = parse_document(bold_link);
    let pair = doc
        .resolve_line(0, bold_link)
        .inline_pairs()
        .find(|p| p.kind == InlineTagKind::Link)
        .expect("link pair");
    assert_eq!(&bold_link[pair.open_delim.clone()], "[");
    assert_eq!(&bold_link[pair.inner.clone()], "bold");
    assert_eq!(
        &bold_link[pair.close_delim.clone()],
        "](https://example.com)"
    );

    let u_link = "[<u>under</u>](https://example.com)";
    let u_doc = parse_document(u_link);
    let u_pair = u_doc
        .resolve_line(0, u_link)
        .inline_pairs()
        .find(|p| p.kind == InlineTagKind::Link)
        .expect("underline link pair");
    assert_eq!(&u_link[u_pair.inner.clone()], "under");
    assert_eq!(
        &u_link[u_pair.close_delim.clone()],
        "](https://example.com)"
    );

    let img_link = "[![alt](img.png)](https://example.com)";
    let img_doc = parse_document(img_link);
    let img_line = img_doc.resolve_line(0, img_link);
    let img_pair = img_line
        .inline_pairs()
        .find(|p| p.kind == InlineTagKind::Link)
        .expect("linked image pair");
    assert_eq!(&img_link[img_pair.open_delim.clone()], "[");
    assert_eq!(&img_link[img_pair.inner.clone()], "![alt](img.png)");
    assert_eq!(
        &img_link[img_pair.close_delim.clone()],
        "](https://example.com)"
    );
    assert!(img_line
        .styled_segments()
        .iter()
        .any(|s| img_line.segment_link_url(s) == Some("https://example.com")));
}

#[test]
fn prepare_for_pulldown_preserves_link_destinations() {
    let md = "[link](https://example.com/foo_*bar) and [a*`b`](https://example.com/x_*y)";
    let doc = parse_document(md);
    let line0 = doc.resolve_line(0, md);
    let mut urls: Vec<&str> = line0
        .link_hits()
        .iter()
        .map(|(_, url)| url.as_ref())
        .collect();
    urls.dedup();
    assert_eq!(
        urls,
        vec!["https://example.com/foo_*bar", "https://example.com/x_*y"]
    );
}

#[test]
fn synthesize_flanking_pairs_respects_html_comments_images_and_existing_pairs() {
    let comment_md = "<!-- *not italic* -->";
    let comment = parse_document(comment_md);
    let comment_line = comment.resolve_line(0, comment_md);
    assert_eq!(comment_line.inline_pairs().len(), 0);
    assert!(comment_line
        .styled_segments()
        .iter()
        .all(|s| !s.italic() && !s.bold()));

    let tag_md = r#"<span data-x="*a*">hi</span>"#;
    let tag = parse_document(tag_md);
    let tag_line = tag.resolve_line(0, tag_md);
    assert_eq!(tag_line.inline_pairs().len(), 0);
    assert!(tag_line.styled_segments().iter().all(|s| !s.italic()));

    let inline_img_md = "foo ![alt](https://example.com/*a*_b*c.png) bar";
    let inline_img = parse_document(inline_img_md);
    let inline_img_line = inline_img.resolve_line(0, inline_img_md);
    assert_eq!(inline_img_line.inline_pairs().len(), 0);
    assert!(inline_img_line
        .styled_segments()
        .iter()
        .all(|s| !s.italic() && !s.bold()));

    let crossing_md = "**a *b** c*";
    let crossing = parse_document(crossing_md);
    let pairs: Vec<InlinePair> = crossing
        .resolve_line(0, crossing_md)
        .inline_pairs()
        .collect();
    for (i, a) in pairs.iter().enumerate() {
        for b in &pairs[i + 1..] {
            let disjoint =
                a.close_delim.end <= b.open_delim.start || a.open_delim.start >= b.close_delim.end;
            let a_in_b = a.open_delim.start >= b.inner.start && a.close_delim.end <= b.inner.end;
            let b_in_a = b.open_delim.start >= a.inner.start && b.close_delim.end <= a.inner.end;
            assert!(
                disjoint || a_in_b || b_in_a,
                "crossing pairs: {a:?} vs {b:?}"
            );
        }
    }
}

#[test]
fn unclosed_underline_tag_does_not_underline_trailing_text() {
    let unclosed_md = "hello <u>world";
    let unclosed = parse_document(unclosed_md);
    assert!(unclosed
        .resolve_line(0, unclosed_md)
        .styled_segments()
        .iter()
        .all(|s| !s.underline()));

    let mixed_src = "<u>closed</u> and <u>unclosed";
    let mixed = parse_document(mixed_src);
    let mixed_line = mixed.resolve_line(0, mixed_src);
    let base = mixed_line.source_start();
    let closed_seg = mixed_line
        .styled_segments()
        .iter()
        .find(|s| &mixed_src[s.source(base)] == "closed")
        .expect("closed segment");
    let unclosed_seg = mixed_line
        .styled_segments()
        .iter()
        .find(|s| &mixed_src[s.source(base)] == "unclosed")
        .expect("unclosed segment");
    assert!(closed_seg.underline());
    assert!(!unclosed_seg.underline());
}

#[test]
fn table_cells_do_not_trigger_block_constructs() {
    let md = "| ```rust | <!-- c --> | # h | - list |\n| --- | --- | --- | --- |";
    let doc = parse_document(md);
    let row = doc.table_row_ref(&doc.lines[0]).expect("expected TableRow");
    let texts: Vec<&str> = row.cells().map(|r| &md[r]).collect();
    assert_eq!(texts, vec!["```rust", "<!-- c -->", "# h", "- list"]);
    let mut hs = [LineRange::new(0, 0); 1];
    assert!(doc
        .resolve_line(0, md)
        .hidden_ranges_slice(&mut hs)
        .is_empty());
}

#[test]
fn atx_heading_rejects_tab_and_nbsp_indent() {
    let tab_doc = parse_document("\t# heading");
    assert!(matches!(tab_doc.lines[0].kind(), LineKind::CodeLine));

    let nbsp_doc = parse_document("\u{00A0}# heading");
    assert!(matches!(nbsp_doc.lines[0].kind(), LineKind::Paragraph));
}

#[test]
fn slice_bounds_and_slice_display_clamp_expanded_tabs() {
    let (_disp, map) = RowOffsetMap::expand_tabs("\tabc", 0, 4).expect("tab map");
    let (s0, e0) = map.slice_bounds(0..2);
    assert!(s0 <= e0 && e0 <= 1);
    let sub0 = map.slice_display(0..2);
    assert_eq!((sub0.line_start, sub0.line_end), (s0, e0));
    let (s1, e1) = map.slice_bounds(2..7);
    assert!(s1 <= e1 && e1 <= 4);
    let sub1 = map.slice_display(2..7);
    assert_eq!((sub1.line_start, sub1.line_end), (s1, e1));
}

#[test]
fn prepare_for_pulldown_handles_many_unclosed_links_and_backticks() {
    let mut line = String::new();
    for _ in 0..2000 {
        line.push_str("]( ");
    }
    for _ in 0..500 {
        line.push_str("` `` ``` ");
    }
    line.push_str("*ok*");
    let doc = parse_document(&line);
    assert!(doc
        .resolve_line(0, &line)
        .styled_segments()
        .iter()
        .any(|s| s.italic()));
    assert_eq!(
        prepare_for_pulldown(&"]([a](foo_*bar)".repeat(500)).as_ref(),
        &"]([a](foo_*bar)".repeat(500)
    );
    let quoted_title = r#"]( [a](https://example.com "ti)a*`b`*c")"#;
    assert_eq!(prepare_for_pulldown(quoted_title).as_ref(), quoted_title);
    let many_unclosed_with_closer = format!("{} )*ok*", "]( ".repeat(2000));
    assert_eq!(
        prepare_for_pulldown(&many_unclosed_with_closer).as_ref(),
        many_unclosed_with_closer
    );
}

#[test]
fn parsed_line_and_line_kind_stay_compact_with_zero_alloc_plain_lines() {
    assert!(
        std::mem::size_of::<LineKind>() <= 16,
        "LineKind grew to {} bytes",
        std::mem::size_of::<LineKind>()
    );
    assert!(
        std::mem::size_of::<ParsedLine>() <= 24,
        "ParsedLine grew to {} bytes",
        std::mem::size_of::<ParsedLine>()
    );
    let md = "hello world\n# Heading\n- item\n```\ncode line\n```";
    let doc = parse_document(md);
    for i in 0..doc.lines.len() {
        let line = doc.resolve_line(i, md);
        assert!(
            line.display_text_owned().is_none(),
            "plain line {:?} should borrow display_text zero-copy",
            line.display_text(md)
        );
        assert!(
            line.inline.is_none(),
            "plain line {:?} should not allocate ResolvedInline",
            line.display_text(md)
        );
        assert!(
            line.styled_segments().is_empty(),
            "unstyled/code line {:?} should leave styled_segments empty",
            line.display_text(md)
        );
    }
}

/// The offset map is no longer stored per line; rebuilding it from the hidden
/// ranges must give exactly what `from_hidden` builds from the line's text.
#[test]
fn rebuilt_offset_map_matches_from_hidden() {
    let md = "# **Head** `x`\n\nplain *em* and **bold** ~~gone~~ [l](http://u)\n> quote **b**\n- item *i*\n  1. [ ] **t** x\n\n**all**\n\u{1F600}*é*ក\n";
    let doc = parse_document(md);
    let mut seen = 0;
    for i in 0..doc.lines.len() {
        let line = doc.resolve_line(i, md);
        let Some(map) = line.offset_map_cached() else {
            continue;
        };
        let text = &md[line.source()];
        let mut hs = [LineRange::new(0, 0); 1];
        let (display, expected) = RowOffsetMap::from_hidden(
            text,
            line.source_start(),
            line.prefix_end(),
            line.source_start(),
            line.hidden_ranges_slice(&mut hs),
        );
        assert_eq!(map, expected, "{text:?}");
        assert_eq!(line.display_text(md), display);
        seen += 1;
    }
    assert!(seen >= 5, "only {seen} lines had maps");
}

#[test]
fn zero_alloc_line_lookups_match_row_offset_map() {
    let md = "plain text\n# Heading\n# \n---\n- item\n> quote **b**\n**bold** and *italic* and [link](https://example.com) and `code`\n**all**\n\u{1F600}*é*ក\n";
    let doc = parse_document(md);
    for i in 0..doc.lines.len() {
        let line = doc.resolve_line(i, md);
        let mut hs = [LineRange::new(0, 0); 1];
        let map = RowOffsetMap::from_hidden_ranges(
            line.source_start(),
            line.source_end(),
            line.prefix_end(),
            line.source_start(),
            line.hidden_ranges_slice(&mut hs),
        );
        for src in line.source_start().saturating_sub(2)..=line.source_end() + 2 {
            assert_eq!(
                line.source_to_display(src),
                map.source_to_display(src),
                "source_to_display({src}) on line {:?}",
                &md[line.source()]
            );
        }
        let dlen = line.display_len();
        for disp in 0..=dlen + 2 {
            assert_eq!(
                line.display_to_source(disp),
                map.display_to_source(disp),
                "display_to_source({disp}) on line {:?}",
                &md[line.source()]
            );
        }
        for start in 0..=dlen + 1 {
            for end in start..=dlen + 1 {
                assert_eq!(
                    line.slice_bounds(start..end),
                    map.slice_bounds(start..end),
                    "slice_bounds({start}..{end}) on line {:?}",
                    &md[line.source()]
                );
            }
        }
    }
}

#[test]
fn table_helpers_edge_cases() {
    assert!(tables::is_empty_table_row(""));
    assert!(tables::is_empty_table_row("  \t\x0b\x0c\r  "));
    assert!(tables::is_empty_table_row(" | "));
    assert!(!tables::is_empty_table_row("| |"));
    assert!(!tables::is_empty_table_row("| a |"));

    let (ranges, has_pipe) = tables::table_cell_ranges_with_pipe("| `a|b` | c\\|d |");
    assert!(has_pipe);
    assert_eq!(ranges.len(), 2);
    assert!(tables::delimiter_alignments("| :--- | :---: | ---: |").is_some());
    assert!(tables::delimiter_alignments("no pipes").is_none());
}

#[test]
fn synthesize_flanking_pairs_matches_expected_cases() {
    let md = "**bold** and ***both*** and **bold**.word";
    let doc = parse_document(md);
    let line0 = doc.resolve_line(0, md);
    assert_eq!(line0.inline_pairs().len(), 4);
    assert_eq!(line0.display_text(md), "bold and both and bold.word");
}

#[test]
fn ast_struct_sizes_stay_compact() {
    assert_eq!(std::mem::size_of::<LineKind>(), 12);
    assert_eq!(std::mem::size_of::<ParsedLine>(), 24);
    assert_eq!(std::mem::size_of::<LineRange>(), 8);
    assert_eq!(std::mem::size_of::<LineInlinePair>(), 36);
    assert_eq!(std::mem::size_of::<StyledSegment>(), 12);
}

#[test]
fn long_single_line_past_64k_preserves_inline_spans() {
    let prefix = "a".repeat(70_000);
    let tail = "**bold** _italic_ [link](https://example.com)";
    let md = format!("{prefix}{tail}");
    let doc = parse_document(&md);
    assert_eq!(doc.lines.len(), 1);
    let line = doc.resolve_line(0, &md);
    assert_eq!(line.inline_pairs().len(), 3);
    assert!(line
        .styled_segments()
        .iter()
        .any(|s| s.bold() && &md[s.source(0)] == "bold"));
    assert!(line
        .styled_segments()
        .iter()
        .any(|s| s.italic() && &md[s.source(0)] == "italic"));
    let link_seg = line
        .styled_segments()
        .iter()
        .find(|s| s.is_link() && &md[s.source(0)] == "link")
        .expect("link segment past 64k");
    assert_eq!(line.segment_link_url(link_seg), Some("https://example.com"));
    assert_eq!(line.display_text(&md), format!("{prefix}bold italic link"));
    let link_src = md.find("link]").unwrap();
    let disp = line.source_to_display(link_src);
    assert_eq!(line.display_to_source(disp), link_src);
}

#[test]
fn incremental_shift_preserves_line_relative_links_and_styles() {
    let mut text = String::from("top\n\n");
    for i in 0..40 {
        text.push_str(&format!(
            "line {i} **bold** *italic* `code` [site{i}](https://example.com/{i})\n"
        ));
    }
    let mut doc = parse_document(&text);
    text.insert_str(0, "inserted header\n");
    doc.apply_edit(&text, 0..0, "inserted header\n".len());
    let fresh = parse_document(&text);
    assert_eq!(doc, fresh);
    let last_styled = doc.resolve_line(doc.lines.len() - 2, &text);
    assert_eq!(last_styled.link_hits().len(), 1);
    let link_seg = last_styled
        .styled_segments()
        .iter()
        .find(|s| s.is_link())
        .expect("link seg");
    assert!(last_styled
        .segment_link_url(link_seg)
        .is_some_and(|u| u.starts_with("https://example.com/")));
}

#[test]
fn w1_nested_blockquotes_and_inner_blocks() {
    let md = "> > nested\n>>> deep\n>   > spaced\n> # Heading\n> > ## Sub ##\n> - bullet\n> - [x] task\n> 1. ordered\n> ---";
    let doc = parse_document(md);
    assert_eq!(doc.lines[0].quote_depth, 2);
    assert_eq!(doc.lines[0].kind(), LineKind::Blockquote);
    assert_eq!(doc.resolve_line(0, md).display_text(md), "nested");

    assert_eq!(doc.lines[1].quote_depth, 3);
    assert_eq!(doc.resolve_line(1, md).display_text(md), "deep");

    assert_eq!(doc.lines[2].quote_depth, 2);
    assert_eq!(doc.resolve_line(2, md).display_text(md), "spaced");

    assert_eq!(doc.lines[3].quote_depth, 1);
    assert_eq!(doc.lines[3].kind(), LineKind::Heading { level: 1 });
    assert_eq!(doc.resolve_line(3, md).display_text(md), "Heading");

    assert_eq!(doc.lines[4].quote_depth, 2);
    assert_eq!(doc.lines[4].kind(), LineKind::Heading { level: 2 });
    assert_eq!(doc.resolve_line(4, md).display_text(md), "Sub");

    assert_eq!(doc.lines[5].quote_depth, 1);
    assert!(matches!(
        doc.lines[5].kind(),
        LineKind::ListItem {
            ordered: false,
            task: None,
            ..
        }
    ));
    assert_eq!(doc.resolve_line(5, md).display_text(md), "bullet");

    assert_eq!(doc.lines[6].quote_depth, 1);
    assert!(matches!(
        doc.lines[6].kind(),
        LineKind::ListItem {
            ordered: false,
            task: Some(true),
            ..
        }
    ));
    assert_eq!(doc.resolve_line(6, md).display_text(md), "task");
    let cb = doc.lines[6].checkbox_source().expect("checkbox range");
    assert_eq!(&md[cb], "[x]");

    assert_eq!(doc.lines[7].quote_depth, 1);
    assert!(matches!(
        doc.lines[7].kind(),
        LineKind::ListItem {
            ordered: true,
            number: 1,
            ..
        }
    ));
    assert_eq!(doc.resolve_line(7, md).display_text(md), "ordered");

    assert_eq!(doc.lines[8].quote_depth, 1);
    assert_eq!(doc.lines[8].kind(), LineKind::HorizontalRule);
    assert_eq!(doc.resolve_line(8, md).display_text(md), "");
}

#[test]
fn w3_hidden_trailing_hard_break_backslash() {
    let md1 = "hello\\\nworld";
    let d1 = parse_document(md1);
    let d1_l0 = d1.resolve_line(0, md1);
    assert_eq!(d1_l0.display_text(md1), "hello");
    assert_eq!(d1_l0.content_end(), 5);

    let md2 = "hello\\\\\nworld";
    let d2 = parse_document(md2);
    let d2_l0 = d2.resolve_line(0, md2);
    assert_eq!(d2_l0.display_text(md2), "hello\\");
    assert_eq!(d2_l0.content_end(), d2.lines[0].source_len());

    let md3 = "hello\\\\\\\nworld";
    let d3 = parse_document(md3);
    let d3_l0 = d3.resolve_line(0, md3);
    assert_eq!(d3_l0.display_text(md3), "hello\\");
    assert_eq!(d3_l0.content_end(), 7);

    let md4 = "**bold**\\\nworld";
    let d4 = parse_document(md4);
    let d4_l0 = d4.resolve_line(0, md4);
    assert_eq!(d4_l0.display_text(md4), "bold");
    assert_eq!(d4_l0.content_end(), 8);
    assert!(d4_l0.styled_segments().iter().any(|s| s.bold()));

    // EOF, before blank line, and headings keep trailing `\` visible.
    let eof = "hello\\";
    assert_eq!(
        parse_document(eof).resolve_line(0, eof).display_text(eof),
        "hello\\"
    );
    let blank_after = "hello\\\n\nworld";
    assert_eq!(
        parse_document(blank_after)
            .resolve_line(0, blank_after)
            .display_text(blank_after),
        "hello\\"
    );
    let heading = "# Title\\\nworld";
    assert_eq!(
        parse_document(heading)
            .resolve_line(0, heading)
            .display_text(heading),
        "Title\\"
    );

    // Incremental edit: deleting the blank line after `hello\\` activates hard-break hiding.
    let mut text = String::from("hello\\\n\nworld");
    let mut inc = parse_document(&text);
    text.replace_range(7..8, "");
    inc.apply_edit(&text, 7..8, 0);
    assert_eq!(inc, parse_document(&text));
    assert_eq!(inc.resolve_line(0, &text).display_text(&text), "hello");
}

#[test]
fn highlight_inline_parsing_and_nesting() {
    let md = "Normal ==marked== and **==both==** and ==**nested**== and [==link==](https://x.com)";
    let doc = parse_document(md);
    let line = doc.resolve_line(0, md);
    assert_eq!(
        line.display_text(md),
        "Normal marked and both and nested and link"
    );
    let segs: Vec<(&str, bool, bool, bool)> = line
        .abs_styled_segments()
        .map(|s| (&md[s.source], s.highlight, s.bold, s.is_link))
        .collect();
    assert!(segs.contains(&("marked", true, false, false)), "{segs:?}");
    assert!(segs.contains(&("both", true, true, false)), "{segs:?}");
    assert!(segs.contains(&("nested", true, true, false)), "{segs:?}");
    assert!(segs.contains(&("link", true, false, true)), "{segs:?}");

    // Spaces inside, triple equals, escaped equals, and code spans must not highlight.
    for plain in [
        "a == b == c",
        "== spaced ==",
        "===triple===",
        "\\==escaped==",
        "`==in code==`",
        "[url](https://x.com/?a==1&b==2)",
        "==hello",
        "hello==",
        // `==` inside a word is code-like text, not a highlight.
        "if x==1 and y==2 then",
        "a==b==c",
    ] {
        let d = parse_document(plain);
        assert!(
            d.resolve_line(0, plain)
                .styled_segments()
                .iter()
                .all(|s| !s.highlight()),
            "unexpected highlight in {plain:?}"
        );
    }

    // Table cells support highlight.
    let tbl = "| H1 |\n| --- |\n| ==cell== |";
    let d = parse_document(tbl);
    assert!(d
        .resolve_line(2, tbl)
        .styled_segments()
        .iter()
        .any(|s| s.highlight()));
}

fn math_texts(input: &str) -> Vec<String> {
    let doc = parse_document(input);
    let mut out = Vec::new();
    for idx in 0..doc.lines.len() {
        let line = doc.resolve_line(idx, input);
        out.extend(line.math_spans().map(|r| input[r].to_string()));
    }
    out
}

#[test]
fn math_spans_follow_dollar_rules() {
    assert_eq!(
        math_texts("Euler: $e^{i\\pi}+1=0$ done"),
        ["$e^{i\\pi}+1=0$"]
    );
    assert_eq!(math_texts("$$\\int_0^1 x\\,dx$$"), ["$$\\int_0^1 x\\,dx$$"]);
    assert_eq!(math_texts("a $x$ and $y_1$"), ["$x$", "$y_1$"]);
    // Prices and escaped dollars are not formulas.
    assert!(math_texts("It costs $5 and $10 today").is_empty());
    assert!(math_texts("Pay \\$5 or \\$6").is_empty());
    assert!(math_texts("a $ b $ c").is_empty());
    // An opening `$` before a space and a closing `$` after one don't count.
    assert!(math_texts("$x $").is_empty());
    assert!(math_texts("$ x$").is_empty());
    // A closing `$` right before a digit doesn't close.
    assert!(math_texts("from $x$5 up").is_empty());
    assert!(math_texts("between $5 and$10").is_empty());
    assert_eq!(math_texts("$x$ 5 and $y$."), ["$x$", "$y$"]);
    // Code keeps its dollars.
    assert!(math_texts("run `echo $HOME$` now").is_empty());
    assert!(math_texts("```\n$x$\n```").is_empty());
    assert!(math_texts("    $x$ indented code").len() <= 1);
}

#[test]
fn a_rejected_formula_keeps_the_enclosing_style_and_link() {
    let styled = |input: &str, piece: &str| {
        let doc = parse_document(input);
        let line = doc.resolve_line(0, input);
        let at = input.find(piece).unwrap();
        let base = line.source_start();
        line.styled_segments()
            .iter()
            .find(|s| s.source(base).contains(&at))
            .copied()
            .unwrap_or_else(|| panic!("no segment over {piece:?} in {input:?}"))
    };
    let seg = styled("**between $5 and$10**", "5 and");
    assert!(seg.bold() && !seg.math());
    let seg = styled("[$x$5](https://example.com)", "x$");
    assert!(seg.is_link() && !seg.math());
}

#[test]
fn math_source_stays_visible_and_unstyled() {
    let input = "Sum $a_1 + b_2 \\{x\\}$ and *em*";
    let doc = parse_document(input);
    let line = doc.resolve_line(0, input);
    // Underscores make no italics and escape backslashes stay in the text.
    assert_eq!(line.display_text(input), "Sum $a_1 + b_2 \\{x\\}$ and em");
    let math: Vec<_> = line.styled_segments().iter().filter(|s| s.math()).collect();
    assert_eq!(math.len(), 1);
    assert!(!line
        .styled_segments()
        .iter()
        .any(|s| s.italic() && input[s.source(0)].contains("1 + b")));
}

#[test]
fn math_spans_survive_highlights_synthesized_emphasis_and_footnotes() {
    let cases: &[(&str, &[&str])] = &[
        ("foo $x^2$ ==hi==", &["$x^2$"]),
        ("$x^2$ text ==hi==", &["$x^2$"]),
        ("$a$ and $b$ ==hi==", &["$a$", "$b$"]),
        ("$$a$$$$b$$ ==hi==", &["$$a$$", "$$b$$"]),
        ("foo $x^2$ **bold!**word", &["$x^2$"]),
        ("Area $x^2$ noted[^1].\n\n[^1]: note", &["$x^2$"]),
        ("$$a$$$$b$$ noted[^1].\n\n[^1]: note", &["$$a$$", "$$b$$"]),
    ];

    for &(input, expected) in cases {
        let doc = parse_document(input);
        let line = doc.resolve_line(0, input);
        let spans: Vec<&str> = line.math_spans().map(|r| &input[r]).collect();
        assert_eq!(spans, expected, "unexpected math_spans for {input:?}");

        // Every STYLE_MATH segment must be one of the exact expected formulas,
        // never merged with surrounding prose or an adjacent formula.
        let base = line.source_start();
        let math_segs: Vec<&str> = line
            .styled_segments()
            .iter()
            .filter(|s| (s.flags & STYLE_MATH) != 0)
            .map(|s| &input[s.source(base)])
            .collect();
        assert_eq!(
            math_segs, expected,
            "unexpected STYLE_MATH segments for {input:?}"
        );
    }

    // Also verify the sibling inline styles on those lines remained intact.
    let hi_input = "foo $x^2$ ==hi==";
    let hi_doc = parse_document(hi_input);
    let hi_line = hi_doc.resolve_line(0, hi_input);
    assert!(hi_line
        .styled_segments()
        .iter()
        .any(|s| s.highlight() && !s.math() && &hi_input[s.source(0)] == "hi"));

    let synth_input = "foo $x^2$ **bold!**word";
    let synth_doc = parse_document(synth_input);
    let synth_line = synth_doc.resolve_line(0, synth_input);
    assert!(synth_line
        .styled_segments()
        .iter()
        .any(|s| s.bold() && !s.math() && &synth_input[s.source(0)] == "bold!"));

    let fn_input = "Area $x^2$ noted[^1].\n\n[^1]: note";
    let fn_doc = parse_document(fn_input);
    let fn_line = fn_doc.resolve_line(0, fn_input);
    assert!(fn_line
        .styled_segments()
        .iter()
        .any(|s| s.code() && !s.math() && &fn_input[s.source(0)] == "1]"));
}

#[test]
fn display_gaps_replace_a_formula_atomically() {
    let input = "x $a^2$ y";
    let doc = parse_document(input);
    let line = doc.resolve_line(0, input);
    let span = line.math_spans().next().unwrap();
    let gapped = line.with_display_gaps(input, &[(span.clone(), "\u{2007}\u{2007}".into())]);
    assert_eq!(gapped.display_text(input), "x \u{2007}\u{2007} y");
    // Offsets inside the formula snap to its edges.
    assert_eq!(gapped.source_to_display(span.start), 2);
    assert_eq!(
        gapped.source_to_display(span.end),
        2 + "\u{2007}\u{2007}".len()
    );
    assert_eq!(gapped.display_to_source(1), 1);
    assert_eq!(gapped.display_to_source(gapped.display_len()), input.len());
    // The original line is untouched.
    assert_eq!(line.display_text(input), input);
}

/// The `$$` formulas of `input` found by the block scanner, as
/// `(first line, last line, formula)`.
fn display_blocks(input: &str) -> Vec<(usize, usize, String)> {
    let doc = parse_document(input);
    doc.display_math_blocks(0..doc.lines.len(), input)
        .into_iter()
        .map(|(lines, latex)| (lines.start, lines.end - 1, latex))
        .collect()
}

#[test]
fn multi_line_display_math_is_found_as_a_block() {
    assert_eq!(display_blocks("$$\nx^2\n$$"), [(0, 2, "x^2".to_string())]);
    assert_eq!(
        display_blocks("$$\n\\sum_i a_i\n= b\n$$\n"),
        [(0, 3, "\\sum_i a_i\n= b".to_string())]
    );
    // Prose with formulas of its own around the block, in the same paragraph.
    assert_eq!(
        display_blocks("where $x$ is:\n$$\nx^2\n$$\nmore"),
        [(1, 3, "x^2".to_string())]
    );
    assert_eq!(
        display_blocks("text\n$$\na\n$$\n$$\nb\n$$"),
        [(1, 3, "a".to_string()), (4, 6, "b".to_string())]
    );
    assert_eq!(
        display_blocks("  $$\n  a\n  $$  "),
        [(0, 2, "  a".to_string())]
    );
    // An escaped dollar belongs to the formula.
    assert_eq!(display_blocks("$$\n\\$5\n$$"), [(0, 2, "\\$5".to_string())]);
    // CRLF line ends stay out of the formula.
    let crlf = display_blocks("$$\r\nx\r\n$$\r\n");
    assert_eq!(crlf.len(), 1);
    assert_eq!((crlf[0].0, crlf[0].1, crlf[0].2.trim()), (0, 2, "x"));
}

#[test]
fn a_lone_display_formula_line_does_not_end_the_paragraph() {
    let text = "$$a$$\n$$\nb\n$$\n";
    let doc = parse_document(text);
    let blocks = doc.display_math_blocks(0..doc.lines.len(), text);
    assert_eq!(blocks, [(1..4, "b".to_string())]);
}

#[test]
fn unclosed_or_unclear_display_math_stays_text() {
    // Unclosed.
    assert!(display_blocks("$$\nx^2").is_empty());
    assert!(display_blocks("$$\nx^2\n\nmore\n$$").is_empty());
    // A blank line ends the paragraph, so the `$$`s don't pair.
    assert!(display_blocks("$$\na\n\nb\n$$").is_empty());
    // Nothing between the `$$` lines.
    assert!(display_blocks("$$\n$$").is_empty());
    assert!(display_blocks("$$\n \n$$").is_empty());
    // A `$` inside, or other `$$`s in the paragraph: the exports read these
    // differently, so the editor keeps the source.
    assert!(display_blocks("$$\na $b$ c\n$$").is_empty());
    assert!(display_blocks("$$x\n$$\ny\n$$").is_empty());
    assert!(display_blocks("$$\nx\n$$ tail").is_empty());
    // A blank quoted line, a new item or leaving the quote breaks the pair.
    assert!(display_blocks("- > $$\n  > x\n- > $$").is_empty());
    assert!(display_blocks("> $$\n> x\n>\n> $$").is_empty());
    assert!(display_blocks("> $$\n> > x\n> $$").is_empty());
    assert!(display_blocks("> $$\n> x\n$$").is_empty());
    assert!(display_blocks("```\n$$\nx\n$$\n```").is_empty());
    // One line is the single-line form, not a block.
    assert!(display_blocks("$$x^2$$").is_empty());
}

#[test]
fn display_math_blocks_are_found_from_any_of_their_lines() {
    let input = "intro\n\n$$\na\nb\nc\n$$\n\nend";
    let doc = parse_document(input);
    for start in 2..7 {
        let found = doc.display_math_blocks(start..start + 1, input);
        assert_eq!(found.len(), 1, "from line {start}");
        assert_eq!(found[0].0, 2..7);
    }
    assert!(doc.display_math_blocks(0..2, input).is_empty());
    assert!(doc.display_math_blocks(7..9, input).is_empty());
}

/// The editor draws a multi-line block exactly where the HTML export draws
/// a display formula.
#[test]
fn display_math_blocks_match_the_html_export() {
    for input in [
        // A list marker interrupts the paragraph, even inside a quote.
        "> > $$\n> > x\n> > + y\n> > $$",
        "$$\nx^2\n$$",
        "where $x$ is:\n$$\nx^2\n$$\nmore",
        "text\n$$\na\n$$\n$$\nb\n$$",
        "cost $5\n$$\nx\n$$",
        "$$\na\n\nb\n$$",
        "$$\na $b$ c\n$$",
        "$$\nx^2",
    ] {
        let html = crate::markdown::exporter::markdown_to_html_body(input);
        assert_eq!(
            display_blocks(input).len(),
            html.matches("math math-display").count(),
            "{input:?}: {html}"
        );
    }
}

#[test]
fn quoted_dollars_strip_each_prefix_and_match_html() {
    for (input, expected) in [
        ("> $$x$$", "x"),
        ("> $$\n> x^2\n> $$", "x^2"),
        ("> > $$\r\n> > x\r\n> > = y\r\n> > $$", "x\n= y"),
    ] {
        let doc = parse_document(input);
        let end = doc.lines.len();
        for line in 0..end {
            assert_eq!(
                doc.display_math_blocks(line..line + 1, input),
                [(0..end, expected.to_owned())]
            );
        }
        let html = crate::markdown::exporter::markdown_to_html_body(input);
        assert_eq!(html.matches("math math-display").count(), 1, "{input:?}");
    }
    assert_eq!(
        display_blocks("> $$a$$\n> $$\n> b\n> $$"),
        [(0, 0, "a".into()), (1, 3, "b".into())]
    );
    assert!(display_blocks("> ```rust\n> $$x$$\n> ```").is_empty());
}

#[test]
fn quoted_fences_in_list_items_end_before_following_text() {
    for (marker, quote, fence) in [("- ", "> ", "```"), ("10. ", "> > ", "~~~")] {
        let prefix = format!("{}{quote}", " ".repeat(marker.len()));
        let src = format!("{marker}{quote}{fence}rust\n{prefix}> value\n{prefix}{fence}\n{prefix}after\n{prefix}# Title\n\nOutside");
        let doc = parse_document(&src);
        assert_eq!(doc.lines[0].fence_language(&src), Some("rust"));
        assert_eq!(doc.lines[1].kind(), LineKind::CodeLine);
        assert_eq!(doc.resolve_line(1, &src).display_text(&src), "> value");
        assert!(matches!(
            doc.lines[2].kind(),
            LineKind::CodeFence { opening: false, .. }
        ));
        assert_eq!(doc.code_blocks.len(), 1);
        assert_eq!(doc.code_blocks[0].1.start, doc.lines[2].source_start);
        assert_eq!(doc.lines[3].kind(), LineKind::Blockquote);
        assert_eq!(doc.lines[4].kind(), LineKind::Heading { level: 1 });
        assert_eq!(doc.lines[6].kind(), LineKind::Paragraph);
    }
}

#[test]
fn quoted_list_fences_stop_at_dedent_and_reparse_after_an_edit() {
    let mut src = "- > ````rust\n  > ```\n  > value\n> outside\n".to_owned();
    let mut doc = parse_document(&src);
    assert_eq!(doc.lines[1].kind(), LineKind::CodeLine);
    assert_eq!(doc.lines[2].kind(), LineKind::CodeLine);
    assert_eq!(doc.lines[3].kind(), LineKind::Blockquote);
    assert_eq!(doc.code_blocks[0].1.start, doc.lines[3].source_start);
    let at = src.find("\n  > ```").unwrap() + 5;
    src.insert(at, '`');
    doc.apply_edit(&src, at..at, 1);
    let fresh = parse_document(&src);
    assert_eq!(doc.lines, fresh.lines);
    assert_eq!(doc.code_blocks, fresh.code_blocks);
    assert_eq!(doc.lines[2].kind(), LineKind::Blockquote);
}

#[test]
fn a_fence_longer_than_u16_max_is_not_closed_by_a_shorter_run() {
    // A closing run must be at least as long as the opener, even past 65,535.
    let open = "`".repeat(70_000);
    let short = "`".repeat(66_000);
    let text = format!("{open}\ncode\n{short}\nstill code\n{open}\nafter\n");
    let doc = parse_document(&text);
    let kinds: Vec<LineKind> = doc.lines.iter().map(|l| l.kind()).collect();
    assert!(matches!(
        kinds[0],
        LineKind::CodeFence { opening: true, .. }
    ));
    assert_eq!(kinds[1], LineKind::CodeLine);
    assert_eq!(kinds[2], LineKind::CodeLine);
    assert_eq!(kinds[3], LineKind::CodeLine);
    assert!(matches!(
        kinds[4],
        LineKind::CodeFence { opening: false, .. }
    ));
    assert_eq!(kinds[5], LineKind::Paragraph);
}

/// Each cell is parsed after an `x ` of its own, which showed up in the cell
/// when it began with an `&name;` that is no entity.
#[test]
fn a_cell_that_starts_with_an_unknown_entity_shows_its_own_text() {
    let md = "| &foo; | &amp; |\n| --- | --- |\n| &notanentity; | &lt; |\n| x &foo; | a &gt; |\n";
    let doc = parse_document(md);
    let mut shown = Vec::new();
    for (i, line) in doc.lines.iter().enumerate() {
        if matches!(line.kind(), LineKind::TableRow { .. }) {
            let resolved = doc.resolve_line(i, md);
            for sub in resolved.substitutions() {
                shown.push((
                    md[sub.range.to_abs(line.source_start())].to_string(),
                    sub.replacement.to_string(),
                ));
            }
        }
    }
    let expected = [("&amp;", "&"), ("&lt;", "<"), ("&gt;", ">")];
    assert_eq!(
        shown,
        expected.map(|(from, to)| (from.to_string(), to.to_string()))
    );
}

#[test]
fn short_table_rows_have_empty_cells_without_storing_them() {
    let md = "| a | b | c |\n| - | - | - |\n| x |\n| p | q | r | s |\n";
    let doc = parse_document(md);
    let row = |line: usize| doc.table_row_ref(&doc.lines[line]).unwrap();
    let end = doc.lines[2].source_end();
    assert_eq!(row(2).col_count(), 3);
    assert_eq!(
        row(2).cells().collect::<Vec<_>>()[1..],
        [end..end, end..end]
    );
    assert_eq!(row(2).raw_cells().next_back(), Some(end..end));
    assert_eq!(row(2).cell(2), end..end);
    assert!(row(2).cell_rel(3).is_none());
    // Cells past the header's columns are dropped.
    assert_eq!(row(3).cells().len(), 3);
    assert_eq!(&md[row(3).cell(2)], "r");

    // 16 KB of text. Storing every cell took 64 MB.
    let n = 2_000;
    let wide = format!(
        "{}|\n{}|\n{}",
        "|a".repeat(n),
        "|-".repeat(n),
        "|x|\n".repeat(n)
    );
    let doc = parse_document(&wide);
    let row = doc.table_row_ref(&doc.lines[n]).unwrap();
    assert_eq!(row.cells().len(), n);
    assert!(
        doc.table_rows.ranges.len() <= 2 * wide.len(),
        "{} ranges",
        doc.table_rows.ranges.len()
    );
}

/// An even run of backslashes escapes itself, not what follows, as in exports.
#[test]
fn a_dollar_after_two_backslashes_is_not_escaped() {
    let formulas = |md: &str| {
        let doc = parse_document(md);
        doc.display_math_blocks(0..doc.lines.len(), md).len()
    };
    assert_eq!(formulas("$$\na \\$ b\n$$\n"), 1);
    assert_eq!(formulas("$$\na \\\\$ b\n$$\n"), 0);
}
