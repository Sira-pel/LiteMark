//! `ParsedDocument::apply_edit` must give exactly `parse_document` of the
//! new text, and leave checkpoints a fresh parse would agree with.

use super::*;

struct Lcg(u64);

impl Lcg {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 33) as usize) % n.max(1)
    }
}

const LINES: &[&str] = &[
    "",
    "",
    "",
    "Plain paragraph text",
    "more *italic* and **bold** words",
    "a [link](https://x.y) and `code`",
    "# Heading",
    "## Sub *heading* ##",
    "- bullet",
    "- [ ] task",
    "- [x] done",
    "  - nested item",
    "    - deeper",
    "1. one",
    "2) two",
    "10. ten",
    "> quote",
    "> > nested quote",
    "```",
    "```rust",
    "~~~",
    "~~~~",
    "    indented code",
    "\tTab code",
    "---",
    "***",
    "___",
    "| a | b |",
    "| --- | :-: |",
    "|---|---|",
    "| 1 | 2 |",
    "| x | **y** |",
    "a | b",
    "- | c |",
    "text with | pipe",
    "~~strike~~ <u>u</u>",
    "   ```",
    " - spaced bullet",
    "+ plus",
    "* star item",
    "line\\",
    "[ref]: https://a.b",
    "[Ref]: <https://c.d> \"t\"",
    "[^1]: note",
    "see [ref] and [^1] and [x][ref] and [ref][]",
    "a &mdash; b &amp; &#169; &#x2014;",
    "> - quoted item",
    ">   - deeper quoted",
    "> ```",
    "> > ```",
    "> code in quote",
    "- > quote in list",
    "**multi",
    "line**",
    "*open",
    "close*",
    "title: x",
];

const SNIPPETS: &[&str] = &[
    "a",
    " ",
    "\n",
    "\n\n",
    "|",
    "| x |",
    "```",
    "~~~",
    "#",
    "# ",
    "- ",
    "1. ",
    "> ",
    "    ",
    "\t",
    "*",
    "**",
    "`",
    "[",
    "](u)",
    "---",
    "\r\n",
    "\r",
    "| --- |",
    "x\n| --- | --- |\n",
    "[ref]",
    "]: u",
    "[ref]: ",
    "[^",
    "[^1]",
    "&mdash;",
    "&",
    ";",
    "> ",
    "> - ",
    "---\n",
];

fn random_doc(rng: &mut Lcg) -> String {
    let n = 40 + rng.next(320);
    let endings = ["\n", "\n", "\n", "\r\n", "\r"];
    let mixed = rng.next(4) == 0;
    let ending = endings[rng.next(3)];
    let mut s = String::new();
    if rng.next(4) == 0 {
        s.push_str("---");
        s.push_str(ending);
        s.push_str("title: x");
        s.push_str(ending);
        if rng.next(2) == 0 {
            s.push_str("---");
            s.push_str(ending);
        }
    }
    for _ in 0..n {
        s.push_str(LINES[rng.next(LINES.len())]);
        s.push_str(if mixed {
            endings[rng.next(endings.len())]
        } else {
            ending
        });
    }
    if rng.next(3) == 0 {
        s.push_str(LINES[rng.next(LINES.len())]);
    }
    s
}

fn floor(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn random_edit(rng: &mut Lcg, text: &str) -> (std::ops::Range<usize>, String) {
    let start = floor(text, rng.next(text.len() + 1));
    let len = match rng.next(4) {
        0 => 0,
        1 => rng.next(3),
        2 => rng.next(20),
        _ => rng.next(200),
    };
    let end = floor(text, start + len).max(start);
    let mut insert = String::new();
    for _ in 0..rng.next(4) {
        insert.push_str(SNIPPETS[rng.next(SNIPPETS.len())]);
    }
    (start..end, insert)
}

/// State before every line of a full parse of `text`.
fn all_states(text: &str) -> Vec<ParseState> {
    let mut raw = LineSource::all(text);
    let mut lines = Vec::new();
    let mut tables = Vec::new();
    let mut table_rows = TableRows::default();
    let mut state = ParseState::default();
    let mut states = Vec::new();
    parse_lines(
        &mut raw,
        0,
        &mut state,
        &mut lines,
        &mut tables,
        &mut table_rows,
        None,
        |_, _, now| {
            states.push(now.clone());
            Step::Parse
        },
    );
    states
}

#[test]
fn incremental_parse_matches_a_full_parse() {
    let mut rng = Lcg(0x5eed_1234_abcd_0001);
    let mut resumed_mid_document = 0;
    let cases: usize = std::env::var("INCR_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(250);
    for case in 0..cases {
        let mut text = random_doc(&mut rng);
        let mut doc = parse_document(&text);
        for step in 0..12 {
            // Warm up the lazy inline cache on a few lines before editing so
            // incremental invalidation / shifting is exercised on every step.
            if !doc.lines.is_empty() {
                for probe in [0, doc.lines.len() / 2, doc.lines.len() - 1] {
                    let _ = doc.resolve_line(probe, &text);
                }
            }
            let (range, insert) = random_edit(&mut rng, &text);
            let mut next = text.clone();
            next.replace_range(range.clone(), &insert);
            doc.apply_edit(&next, range.clone(), insert.len());
            let full = parse_document(&next);
            if doc != full {
                let ix = doc.lines.iter().zip(&full.lines).position(|(a, b)| a != b);
                let detail = match ix {
                    Some(ix) => format!(
                        "first different line {ix} (of {} vs {})\nincremental: {:?}\nfull:        {:?}\nsplice: {:?}",
                        doc.lines.len(),
                        full.lines.len(),
                        doc.lines[ix],
                        full.lines[ix],
                        doc.meta.last_splice
                    ),
                    None => format!(
                        "line counts {} vs {}, code blocks equal: {}, tables equal: {}, table_rows equal: {}",
                        doc.lines.len(),
                        full.lines.len(),
                        doc.code_blocks == full.code_blocks,
                        doc.tables == full.tables,
                        doc.table_rows == full.table_rows,
                    ),
                };
                panic!("case {case} step {step}: edit {range:?} -> {insert:?}\n{detail}");
            }
            assert_eq!(
                doc.meta.table_ranges, full.meta.table_ranges,
                "case {case} step {step}: table_ranges mismatch"
            );
            assert_eq!(
                doc.meta.image_lines, full.meta.image_lines,
                "case {case} step {step}: image_lines mismatch"
            );
            assert_eq!(
                doc.meta.ref_index, full.meta.ref_index,
                "case {case} step {step}: ref_index mismatch"
            );
            for i in 0..doc.lines.len() {
                assert_eq!(
                    doc.resolve_line(i, &next),
                    full.resolve_line(i, &next),
                    "case {case} step {step}: resolved line {i} mismatch after edit {range:?} -> {insert:?}"
                );
            }
            if let Some((_, start, removed, inserted)) = doc.meta.last_splice {
                if start > 0 && removed + inserted < doc.lines.len() {
                    resumed_mid_document += 1;
                }
            }
            let states = all_states(&next);
            for (line, state) in &doc.meta.checkpoints {
                assert_eq!(
                    state, &states[*line],
                    "case {case} step {step}: checkpoint at line {line}"
                );
            }
            text = next;
        }
    }
    // Most edits should touch a small part of the document.
    assert!(
        resumed_mid_document > 1000,
        "only {resumed_mid_document} local updates"
    );
}

const PARA_LINES: &[&str] = &[
    "plain words here",
    "a **bold** word",
    "**open bold",
    "close bold** end",
    "*it",
    "alic* x",
    "`code",
    "span` y",
    "[link",
    "text](u)",
    "> quoted **x",
    "- item *y",
];

const PARA_SNIPPETS: &[&str] = &[
    "x", "**", "*", "`", "[", "](u)", "

", "
", "> ", "- ", " ",
];

fn long_paragraph_doc(rng: &mut Lcg) -> String {
    let mut s = String::new();
    for _ in 0..1 + rng.next(4) {
        let run = 1 + rng.next(199);
        for _ in 0..run {
            s.push_str(PARA_LINES[rng.next(PARA_LINES.len())]);
            s.push('\n');
        }
        s.push('\n');
        if rng.next(3) == 0 {
            s.push('\n');
        }
    }
    s
}

fn long_paragraph_edit(rng: &mut Lcg, text: &str) -> (std::ops::Range<usize>, String) {
    // Bias toward the middle half of the document.
    let pos = floor(text, text.len() / 4 + rng.next(text.len() / 2 + 1));
    let nl = text[pos..].find('\n').map(|i| pos + i);
    match (rng.next(6), nl) {
        // Split a run with a blank line.
        (0, Some(nl)) => (
            nl..nl,
            "

"
            .to_string(),
        ),
        (1, Some(nl)) => (
            nl..nl,
            "
"
            .to_string(),
        ),
        // Remove a newline: merges a blank line away / joins runs.
        (2 | 3, Some(nl)) => (nl..nl + 1, String::new()),
        (4, _) => {
            let end = floor(text, pos + rng.next(20));
            (pos..end, String::new())
        }
        _ => {
            let mut insert = String::new();
            for _ in 0..1 + rng.next(2) {
                insert.push_str(PARA_SNIPPETS[rng.next(PARA_SNIPPETS.len())]);
            }
            (pos..pos, insert)
        }
    }
}

#[test]
fn incremental_parse_matches_full_parse_in_long_paragraphs() {
    let mut rng = Lcg(0x10a6_9a2a_0000_0007);
    let cases: usize = std::env::var("INCR_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    for case in 0..cases {
        let mut text = long_paragraph_doc(&mut rng);
        let mut doc = parse_document(&text);
        for step in 0..12 {
            if !doc.lines.is_empty() {
                for probe in [0, doc.lines.len() / 2, doc.lines.len() - 1] {
                    let _ = doc.resolve_line(probe, &text);
                }
            }
            let (range, insert) = long_paragraph_edit(&mut rng, &text);
            let mut next = text.clone();
            next.replace_range(range.clone(), &insert);
            doc.apply_edit(&next, range.clone(), insert.len());
            let full = parse_document(&next);
            if doc != full {
                let ix = doc.lines.iter().zip(&full.lines).position(|(a, b)| a != b);
                let detail = match ix {
                    Some(ix) => format!(
                        "first different line {ix} (of {} vs {})
incremental: {:?}
full:        {:?}
splice: {:?}",
                        doc.lines.len(),
                        full.lines.len(),
                        doc.lines[ix],
                        full.lines[ix],
                        doc.meta.last_splice
                    ),
                    None => format!(
                        "line counts {} vs {}, code blocks equal: {}",
                        doc.lines.len(),
                        full.lines.len(),
                        doc.code_blocks == full.code_blocks
                    ),
                };
                panic!(
                    "case {case} step {step}: edit {range:?} -> {insert:?}
{detail}"
                );
            }
            for i in 0..doc.lines.len() {
                assert_eq!(
                    doc.resolve_line(i, &next),
                    full.resolve_line(i, &next),
                    "case {case} step {step}: resolved line {i} mismatch after edit {range:?} -> {insert:?}"
                );
            }
            text = next;
        }
    }
}

#[test]
fn typing_in_a_long_paragraph_reparses_a_few_lines() {
    let mut text = "line with **bold** text
"
    .repeat(20_000);
    let mut doc = parse_document(&text);
    let line_len = "line with **bold** text
"
    .len();
    let at = line_len * 10_000 + 5;
    text.insert(at, 'x');
    doc.apply_edit(&text, at..at, 1);
    assert_eq!(doc, parse_document(&text));
    let (_, _, removed, inserted) = doc.meta.last_splice.unwrap();
    assert!(
        removed <= 300 && inserted <= 300,
        "re-parsed {removed} lines, inserted {inserted}"
    );
}

#[test]
fn typing_into_a_large_document_reparses_a_few_lines() {
    let mut text = String::new();
    for i in 0..5000 {
        text.push_str(&format!(
            "Paragraph {i} with **bold** text.\n\n- item {i}\n\n"
        ));
    }
    let mut doc = parse_document(&text);
    let at = text.len() / 2;
    let at = text[..at].rfind("Paragraph").unwrap() + 4;
    text.insert(at, 'x');
    doc.apply_edit(&text, at..at, 1);
    assert_eq!(doc, parse_document(&text));
    let (_, _, removed, inserted) = doc.meta.last_splice.unwrap();
    assert!(removed <= 3 * CHECKPOINT_EVERY, "re-parsed {removed} lines");
    assert_eq!(removed, inserted);
}

#[test]
fn slice_bounds_match_slice_display() {
    let mut rng = Lcg(0x51ce_b0d5);
    for _ in 0..40 {
        let text = random_doc(&mut rng);
        let doc = parse_document(&text);
        for i in 0..doc.lines.len() {
            let line = doc.resolve_line(i, &text);
            let len = line.display_len();
            for _ in 0..4 {
                let a = rng.next(len + 1);
                let b = a + rng.next(len + 1 - a);
                let sliced = line.slice_display(a..b);
                assert_eq!(
                    line.slice_bounds(a..b),
                    (sliced.line_start, sliced.line_end),
                    "{:?} {a}..{b}",
                    line.display_text(&text)
                );
            }
        }
    }
}

/// Manual benchmark: an edit at the top of a 100k-line note, plain vs
/// formatted lines. `cargo test --release bench_apply_edit -- --ignored --nocapture`
#[test]
#[ignore]
fn bench_apply_edit_at_top_of_a_large_note() {
    use std::time::Instant;
    for (name, line) in [
        (
            "plain",
            "just a plain paragraph of text, nothing special here\n",
        ),
        (
            "styled",
            "a **bold** and *italic* [link](https://example.com/x) with `code` bits\n",
        ),
    ] {
        let mut text: String = line.repeat(100_000);
        let mut doc = parse_document(&text);
        let t = Instant::now();
        let mut best = std::time::Duration::MAX;
        for _ in 0..20 {
            let old = 5..5;
            text.insert(5, 'x');
            let start = Instant::now();
            doc.apply_edit(&text, old, 1);
            best = best.min(start.elapsed());
        }
        let mut same_len = std::time::Duration::MAX;
        for k in 0..20 {
            let c = if k % 2 == 0 { "y" } else { "z" };
            text.replace_range(5..6, c);
            let start = Instant::now();
            doc.apply_edit(&text, 5..6, 1);
            same_len = same_len.min(start.elapsed());
        }
        eprintln!("{name}: same-length edit = {same_len:?}");
        eprintln!(
            "{name}: best apply_edit at top of 100k lines = {best:?} (total {:?})",
            t.elapsed()
        );
    }
}

fn best_of_20(text: &mut String, doc: &mut ParsedDocument, at: usize) -> std::time::Duration {
    use std::time::Instant;
    let mut best = std::time::Duration::MAX;
    for _ in 0..20 {
        text.insert(at, 'x');
        let start = Instant::now();
        doc.apply_edit(text, at..at, 1);
        best = best.min(start.elapsed());
    }
    best
}

#[test]
fn inline_cache_soft_run_boundary_transitions() {
    // 1. Blank line 0 followed by a 64-line (MAX_SOFT_RUN_LINES) soft-break run
    //    with a cross-line **bold** span from line 1 to line 64.
    let mut text = String::from("\n**open\n");
    for _ in 0..62 {
        text.push_str("middle plain line\n");
    }
    text.push_str("close**\n");
    let mut doc = parse_document(&text);
    // Warm up every line in InlineCache.
    for i in 0..doc.lines.len() {
        let _ = doc.resolve_line(i, &text);
    }
    // Turn line 0 into text -> 65-line chain (> MAX_SOFT_RUN_LINES): cross-line bold must disappear.
    text.replace_range(0..0, "merged");
    doc.apply_edit(&text, 0..0, "merged".len());
    let full = parse_document(&text);
    assert_eq!(doc, full);
    for i in 0..doc.lines.len() {
        assert_eq!(
            doc.resolve_line(i, &text),
            full.resolve_line(i, &text),
            "64->65 transition mismatch on line {i}"
        );
    }

    // Turn line 0 back into blank -> 64-line chain (<= MAX_SOFT_RUN_LINES): cross-line bold must return.
    text.replace_range(0.."merged".len(), "");
    doc.apply_edit(&text, 0.."merged".len(), 0);
    let full = parse_document(&text);
    assert_eq!(doc, full);
    for i in 0..doc.lines.len() {
        assert_eq!(
            doc.resolve_line(i, &text),
            full.resolve_line(i, &text),
            "65->64 transition mismatch on line {i}"
        );
    }

    // 2. 100-line continuous bold paragraph (> MAX_SOFT_RUN_LINES): editing line 0
    //    must preserve cached standalone entries on untouched lines 1..100 and
    //    invalidate line 0 cleanly.
    let mut text = "a **bold** line\n".repeat(100);
    let mut doc = parse_document(&text);
    for i in 0..100 {
        let _ = doc.resolve_line(i, &text);
    }
    text.replace_range(0..1, "b");
    doc.apply_edit(&text, 0..1, 1);
    {
        let cache = doc.meta.inline_cache.lock().unwrap();
        assert!(
            !cache.entries.contains_key(&0),
            "edited line 0 must be evicted"
        );
        assert!(
            cache.entries.contains_key(&1) && cache.entries.contains_key(&50),
            "untouched standalone entries in long chain should remain cached"
        );
    }
    let full = parse_document(&text);
    assert_eq!(doc, full);
    for i in 0..doc.lines.len() {
        assert_eq!(
            doc.resolve_line(i, &text),
            full.resolve_line(i, &text),
            "long-chain edit mismatch on line {i}"
        );
    }

    // 3. Hard-break trailing backslash on line 50 invalidated when line 51 becomes blank.
    let line50_end = doc.lines[50].source_end();
    text.insert(line50_end, '\\');
    doc.apply_edit(&text, line50_end..line50_end, 1);
    for i in 48..53 {
        let _ = doc.resolve_line(i, &text);
    }
    let line51_range = doc.lines[51].source();
    text.replace_range(line51_range.clone(), "");
    doc.apply_edit(&text, line51_range, 0);
    let full = parse_document(&text);
    assert_eq!(doc, full);
    for i in 0..doc.lines.len() {
        assert_eq!(
            doc.resolve_line(i, &text),
            full.resolve_line(i, &text),
            "hard-break neighbor invalidation mismatch on line {i}"
        );
    }
}

/// Manual benchmark of typing in realistic large notes.
/// `cargo test --release bench_typing_realistic -- --ignored --nocapture`
#[test]
#[ignore]
fn bench_typing_realistic_large_note() {
    // (a) prose paragraphs separated by blank lines, with a ref definition.
    let mut text = String::from(
        "[ref]: https://example.com/a

",
    );
    for i in 0..50_000 {
        if i % 5 == 0 {
            text.push_str(&format!(
                "Paragraph {i} with **bold** and a [ref] use.

"
            ));
        } else {
            text.push_str(&format!(
                "Plain prose paragraph number {i} of the note.

"
            ));
        }
    }
    let mut doc = parse_document(&text);
    let mid = text.len() / 2;
    let mid = text[..mid]
        .rfind("Paragraph")
        .unwrap_or_else(|| text[..mid].rfind("Plain").unwrap())
        + 3;
    let body = best_of_20(&mut text, &mut doc, mid);
    let url = text.find("example.com").unwrap() + 3;
    let def = best_of_20(&mut text, &mut doc, url);
    eprintln!("(a) prose + blank lines: type in body = {body:?}, type in def URL = {def:?}");
    assert_eq!(doc, parse_document(&text));

    // (b) 100k consecutive lines, no blank lines.
    let line = "a **bold** and *italic* [link](https://example.com/x) with `code` bits
";
    let mut text = line.repeat(100_000);
    let mut doc = parse_document(&text);
    let top = best_of_20(&mut text, &mut doc, 5);
    let mid = line.len() * 50_000 + 5;
    let middle = best_of_20(&mut text, &mut doc, mid);
    eprintln!("(b) 100k lines, one paragraph: type at top = {top:?}, in middle = {middle:?}");
    assert_eq!(doc, parse_document(&text));
}
