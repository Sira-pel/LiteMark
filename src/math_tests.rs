//! Math formulas in the editor: drawn off the caret, source on it, and the
//! source again whenever a formula can't be drawn.

use super::*;
use gpui::{Entity, TestAppContext, VisualTestContext};

// `use gpui::*` in this crate re-exports a `test` attribute that is not
// Rust's `#[test]`. Pin the std one so these stay ordinary unit tests.
use ::core::prelude::v1::test as std_test;

const FIGURE_SPACE: char = '\u{2007}';

fn harness(content: &str) -> (Entity<LiteMarkApp>, VisualTestContext) {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| {
        let mut app = LiteMarkApp::test_new(content, cx);
        app.settings.view_mode = ViewMode::Wysiwyg;
        app
    });
    let mut cx = cx.clone();
    redraw(&mut cx);
    (view, cx)
}

/// Draws, lets the formulas finish on their background thread, and draws
/// again with them.
fn redraw(cx: &mut VisualTestContext) {
    for _ in 0..2 {
        cx.update(|window, _cx| window.refresh());
        cx.run_until_parked();
    }
}

fn place_caret(view: &Entity<LiteMarkApp>, cx: &mut VisualTestContext, offset: usize) {
    view.update(cx, |app, _cx| {
        app.active_tab_mut().expect("tab").place(offset, false);
    });
    redraw(cx);
}

/// `(shaped text, line height)` of the row starting at `offset`.
fn row_at(view: &Entity<LiteMarkApp>, cx: &VisualTestContext, offset: usize) -> (String, f32) {
    view.read_with(cx, |app, _| {
        let paint = app.editor_paint.borrow();
        let row = paint
            .rows
            .iter()
            .find(|r| r.byte_start() == offset)
            .unwrap_or_else(|| panic!("no row at {offset}"));
        (row.shaped.text.to_string(), f32::from(row.line_height))
    })
}

fn text_row_height(view: &Entity<LiteMarkApp>, cx: &VisualTestContext) -> f32 {
    view.read_with(cx, |app, _| {
        f32::from(app.editor_paint.borrow().line_height)
    })
}

#[std_test]
fn an_inline_formula_is_drawn_off_the_caret_and_shown_as_source_on_it() {
    let doc = "Area $\\pi r^2$ of a circle\n";
    let (view, mut cx) = harness(doc);
    place_caret(&view, &mut cx, 0);

    let (text, _) = row_at(&view, &cx, 0);
    assert!(text.starts_with("Area "), "{text:?}");
    assert!(text.ends_with(" of a circle"), "{text:?}");
    assert!(!text.contains('$'), "the source is hidden: {text:?}");
    assert!(
        text.contains(FIGURE_SPACE),
        "a gap is left for it: {text:?}"
    );

    // Caret inside the formula: its source, to edit.
    place_caret(&view, &mut cx, doc.find("r^2").unwrap());
    let (text, _) = row_at(&view, &cx, 0);
    assert!(text.contains("$\\pi r^2$"), "{text:?}");
    assert!(!text.contains(FIGURE_SPACE), "{text:?}");

    // Caret right after the closing dollar also shows it.
    place_caret(&view, &mut cx, doc.find(" of").unwrap());
    assert!(row_at(&view, &cx, 0).0.contains("$\\pi r^2$"));
}

#[std_test]
fn formula_link_keeps_its_target_when_drawn_and_when_editing() {
    let doc = "See [$x^2$](other.md) here.";
    let start = doc.find('$').unwrap();
    let end = doc.rfind('$').unwrap() + 1;
    let (view, mut cx) = harness(doc);
    for caret in [0, start + 1] {
        place_caret(&view, &mut cx, caret);
        assert_eq!(row_at(&view, &cx, 0).0.contains(FIGURE_SPACE), caret == 0);
        view.read_with(&cx, |app, _| {
            let paint = app.editor_paint.borrow();
            // A click on a drawn formula snaps to either edge of its gap.
            for offset in [start, start + 1, end] {
                assert_eq!(
                    crate::ui::text_editor::link_for_offset(&paint, offset).as_deref(),
                    Some("other.md")
                );
            }
            assert_eq!(crate::ui::text_editor::link_for_offset(&paint, 0), None);
        });
    }
}

#[std_test]
fn a_lone_display_formula_becomes_a_block_off_the_caret() {
    let doc = "intro\n$$\\sum_{i=1}^{n} \\frac{1}{i^2}$$\nafter\n";
    let start = doc.find("$$").unwrap();
    let (view, mut cx) = harness(doc);
    place_caret(&view, &mut cx, 0);
    let text_h = text_row_height(&view, &cx);

    let (_, block_h) = row_at(&view, &cx, start);
    assert!(
        block_h > text_h,
        "a display formula is taller than a text row: {block_h} vs {text_h}"
    );

    // Caret on the line: the source, at text height.
    place_caret(&view, &mut cx, start + 3);
    let (text, h) = row_at(&view, &cx, start);
    assert!(text.contains("\\sum_{i=1}"), "{text:?}");
    assert_eq!(h, text_h);

    // Back off the line: the block again.
    place_caret(&view, &mut cx, doc.len());
    assert_eq!(row_at(&view, &cx, start).1, block_h);
}

#[std_test]
fn a_formula_that_cannot_be_drawn_keeps_its_source() {
    let doc = "Bad $\\frac{a}$ here\n$$\\notacommand{x}$$\nend\n";
    let (view, mut cx) = harness(doc);
    place_caret(&view, &mut cx, doc.len());
    let text_h = text_row_height(&view, &cx);

    assert!(row_at(&view, &cx, 0).0.contains("$\\frac{a}$"));
    let (text, h) = row_at(&view, &cx, doc.find("$$").unwrap());
    assert!(text.contains("\\notacommand{x}"), "{text:?}");
    assert_eq!(h, text_h);
}

#[std_test]
fn dollars_in_code_and_prices_stay_text() {
    let doc = "It costs $5 and $10.\n`$x$` stays code\nfrom $x$5 up\n";
    let (view, mut cx) = harness(doc);
    place_caret(&view, &mut cx, doc.len());
    assert_eq!(row_at(&view, &cx, 0).0, "It costs $5 and $10.");
    assert_eq!(
        row_at(&view, &cx, doc.find("from").unwrap()).0,
        "from $x$5 up"
    );
    let code_row = row_at(&view, &cx, doc.find('`').unwrap()).0;
    assert!(code_row.contains("$x$"), "{code_row:?}");
}

#[std_test]
fn typing_inside_a_formula_draws_nothing_until_the_caret_leaves() {
    let doc = "Sum $a + b$ done\n";
    let inside = doc.find(" b").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| {
        let mut app = LiteMarkApp::test_new(doc, cx);
        app.settings.view_mode = ViewMode::Wysiwyg;
        app.active_tab_mut().unwrap().place(inside, false);
        app
    });
    let mut cx = cx.clone();
    redraw(&mut cx);
    for ch in [" +", " c"] {
        cx.update(|window, cx| {
            view.update(cx, |app, cx| {
                app.replace_text_in_range(None, ch, window, cx);
            });
        });
        redraw(&mut cx);
    }
    view.read_with(&cx, |app, cx| {
        assert_eq!(app.active_tab().unwrap().content, "Sum $a + + c b$ done\n");
        assert_eq!(
            app.math_cache.read(cx).len(),
            0,
            "no formula is drawn while the caret is in it"
        );
    });
    assert!(row_at(&view, &cx, 0).0.contains("$a + + c b$"));

    // Caret leaves: now it is drawn.
    place_caret(&view, &mut cx, 0);
    view.read_with(&cx, |app, cx| assert_eq!(app.math_cache.read(cx).len(), 1));
    assert!(row_at(&view, &cx, 0).0.contains(FIGURE_SPACE));
}

fn has_row_at(view: &Entity<LiteMarkApp>, cx: &VisualTestContext, offset: usize) -> bool {
    view.read_with(cx, |app, _| {
        app.editor_paint
            .borrow()
            .rows
            .iter()
            .any(|r| r.byte_start() == offset)
    })
}

#[std_test]
fn a_math_code_block_is_one_formula_off_the_caret() {
    let doc = "intro\n```math\n\\int_0^1 x\\,dx\n= \\frac{1}{2}\n```\nafter\n";
    let open = doc.find("```math").unwrap();
    let body = doc.find("\\int").unwrap();
    let close = doc.rfind("```").unwrap();
    let after = doc.find("after").unwrap();
    let (view, mut cx) = harness(doc);
    place_caret(&view, &mut cx, 0);
    let text_h = text_row_height(&view, &cx);

    // The opening fence's row holds the formula; the rest of the block
    // takes no room.
    let (_, block_h) = row_at(&view, &cx, open);
    assert!(block_h > text_h, "{block_h} vs {text_h}");
    assert!(!has_row_at(&view, &cx, body));
    assert!(!has_row_at(&view, &cx, close));
    let row_top = |cx: &VisualTestContext, offset: usize| {
        view.read_with(cx, |app, _| {
            let paint = app.editor_paint.borrow();
            let row = paint
                .rows
                .iter()
                .find(|r| r.byte_start() == offset)
                .expect("row");
            f32::from(row.origin.y)
        })
    };
    let gap = row_top(&cx, after) - row_top(&cx, open);
    assert!(
        (gap - block_h).abs() < 0.5,
        "next line follows the formula: {gap} vs {block_h}"
    );

    // Caret inside the block: its source, line by line.
    place_caret(&view, &mut cx, body + 2);
    assert!(row_at(&view, &cx, body).0.contains("\\int_0^1"));
    assert!(has_row_at(&view, &cx, close));

    // Off the block again: the formula again.
    place_caret(&view, &mut cx, doc.len());
    assert_eq!(row_at(&view, &cx, open).1, block_h);
    assert!(!has_row_at(&view, &cx, body));
}

#[std_test]
fn a_caret_on_the_line_below_a_math_block_leaves_it_drawn() {
    let doc = "```math\nx^2\n```\nafter\n";
    let body = doc.find("x^2").unwrap();
    let after = doc.find("after").unwrap();
    let (view, mut cx) = harness(doc);
    place_caret(&view, &mut cx, after);
    assert!(!has_row_at(&view, &cx, body));
}

#[std_test]
fn other_code_blocks_and_broken_or_unclosed_math_blocks_stay_code() {
    let doc = "```rust\nlet x = 1;\n```\n```math\n\\frac{a}\n```\ntext\n```math\nx^2\n";
    let (view, mut cx) = harness(doc);
    place_caret(&view, &mut cx, doc.find("text").unwrap());
    assert!(row_at(&view, &cx, doc.find("let x").unwrap())
        .0
        .contains("let x = 1;"));
    assert!(row_at(&view, &cx, doc.find("\\frac").unwrap())
        .0
        .contains("\\frac{a}"));
    // No closing fence: the rest of the note is code, not a formula.
    assert!(row_at(&view, &cx, doc.rfind("x^2").unwrap())
        .0
        .contains("x^2"));
}

#[std_test]
fn a_multi_line_dollar_block_is_one_formula_off_the_caret() {
    let doc = "intro\n\n$$\n\\int_0^1 x\\,dx\n= \\frac{1}{2}\n$$\n\nafter\n";
    let open = doc.find("$$").unwrap();
    let body = doc.find("\\int").unwrap();
    let close = doc.rfind("$$").unwrap();
    let (view, mut cx) = harness(doc);
    place_caret(&view, &mut cx, 0);
    let text_h = text_row_height(&view, &cx);

    // The opening `$$` row holds the formula; the rest takes no room.
    let (_, block_h) = row_at(&view, &cx, open);
    assert!(block_h > text_h, "{block_h} vs {text_h}");
    assert!(!has_row_at(&view, &cx, body));
    assert!(!has_row_at(&view, &cx, close));

    // Caret inside: the source, line by line.
    place_caret(&view, &mut cx, body + 2);
    assert!(row_at(&view, &cx, body).0.contains("\\int_0^1"));
    assert!(has_row_at(&view, &cx, close));
    assert_eq!(row_at(&view, &cx, open).1, text_h);

    // Off it again: the formula again.
    place_caret(&view, &mut cx, doc.len());
    assert_eq!(row_at(&view, &cx, open).1, block_h);
    assert!(!has_row_at(&view, &cx, body));
}

#[std_test]
fn an_unclosed_dollar_block_stays_text() {
    let doc = "intro\n\n$$\nx^2 + y\n\nafter\n";
    let (view, mut cx) = harness(doc);
    place_caret(&view, &mut cx, 0);
    let text_h = text_row_height(&view, &cx);
    let (text, h) = row_at(&view, &cx, doc.find("$$").unwrap());
    assert!(text.contains("$$"), "{text:?}");
    assert_eq!(h, text_h);
    assert!(row_at(&view, &cx, doc.find("x^2").unwrap())
        .0
        .contains("x^2 + y"));
}

fn math_line_layouts(view: &Entity<LiteMarkApp>, cx: &VisualTestContext) -> usize {
    view.read_with(cx, |app, _| {
        app.editor_paint.borrow().layout_cache.math_line_layouts
    })
}

#[std_test]
fn a_formula_line_is_laid_out_again_only_when_something_changes() {
    let doc = "Top\n\nArea $\\pi r^2$ of a circle\nplain line\nCosts $5 today\n";
    let area = doc.find("Area").unwrap();
    let (view, mut cx) = harness(doc);
    place_caret(&view, &mut cx, doc.find("plain").unwrap());
    let before = math_line_layouts(&view, &cx);

    // Redraws with nothing changed (a caret blink) reuse the layout.
    redraw(&mut cx);
    redraw(&mut cx);
    assert_eq!(math_line_layouts(&view, &cx), before);
    assert!(row_at(&view, &cx, area).0.contains(FIGURE_SPACE));

    // So does moving the caret elsewhere off the formula.
    place_caret(&view, &mut cx, doc.find("line").unwrap());
    assert_eq!(math_line_layouts(&view, &cx), before);

    // Typing on another line reparses, but this line is the same.
    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            app.replace_text_in_range(None, "x", window, cx);
        });
    });
    redraw(&mut cx);
    assert_eq!(math_line_layouts(&view, &cx), before);
    assert!(row_at(&view, &cx, area).0.contains(FIGURE_SPACE));

    // Typing above it moves the line, but it is still the same line.
    place_caret(&view, &mut cx, 1);
    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            app.replace_text_in_range(None, "y", window, cx);
        });
    });
    redraw(&mut cx);
    assert_eq!(math_line_layouts(&view, &cx), before);
    assert!(row_at(&view, &cx, area + 1).0.contains(FIGURE_SPACE));

    // The caret onto the formula: laid out again, with its source.
    place_caret(&view, &mut cx, doc.find("r^2").unwrap() + 1);
    assert!(math_line_layouts(&view, &cx) > before);
    assert!(row_at(&view, &cx, area + 1).0.contains("$\\pi r^2$"));
}

#[std_test]
fn off_screen_formulas_are_kept_within_a_byte_budget() {
    use crate::markdown::math::MathMode;
    use crate::ui::math_images::MathKey;
    let (view, mut cx) = harness("");
    let color = gpui::hsla(0.5, 0.5, 0.5, 1.0);
    let other = gpui::hsla(0.0, 0.0, 0.1, 1.0);
    cx.update(|window, cx| {
        let cache = view.read(cx).math_cache.clone();
        let scale = window.scale_factor();
        cache.update(cx, |cache, _| {
            cache.begin_frame("tab", window, color);
            // Six 16 MB pictures: more than the off-screen budget.
            for i in 0..6 {
                let key = MathKey::new(&format!("x_{i}"), MathMode::Display, 20.0, color);
                cache.insert_drawn(key, 2048, 2048, scale);
            }
            assert_eq!(cache.len(), 6);
            let version = cache.version();
            // Two frames later none of them is on screen.
            cache.begin_frame("tab", window, color);
            cache.begin_frame("tab", window, color);
            assert!(cache.bytes() <= 64 * 1024 * 1024, "{}", cache.bytes());
            assert_eq!(cache.len(), 4);
            assert!(cache.version() > version);

            // A new text color (a theme switch): the old pictures go at once.
            let version = cache.version();
            cache.begin_frame("tab", window, other);
            assert_eq!(cache.len(), 0);
            assert_eq!(cache.bytes(), 0);
            assert!(cache.version() > version);
        });
    });
}

/// The formulas of a closed note stayed in memory until the app quit.
#[std_test]
fn closing_a_note_drops_only_its_own_formulas() {
    let (view, mut cx) = harness("one $a$ and $b$\n");
    let first = view.update(&mut cx, |app, _| {
        app.active_tab_mut().expect("tab").place(0, false);
        app.active_tab_id.clone()
    });
    redraw(&mut cx);
    view.update(&mut cx, |app, _| {
        app.handle_new_tab();
        let tab = app.active_tab_mut().expect("tab");
        tab.edit(0..0, "two $b$ and $c$\n");
        tab.place(0, false);
        tab.is_modified = false;
    });
    redraw(&mut cx);
    let kept = |cx: &VisualTestContext| {
        view.read_with(cx, |app, cx| {
            let cache = app.math_cache.read(cx);
            (cache.len(), cache.bytes())
        })
    };
    let (count, bytes) = kept(&cx);
    assert_eq!(count, 3, "switching notes keeps the formulas of both");

    view.update(&mut cx, |app, _| app.handle_close_tab(first));
    redraw(&mut cx);
    assert_eq!(kept(&cx).0, 2, "$b$ is on screen in the note still open");
    assert!(kept(&cx).1 < bytes);

    let second = view.update(&mut cx, |app, _| app.active_tab_id.clone());
    view.update(&mut cx, |app, _| app.discard_tab(&second));
    redraw(&mut cx);
    assert_eq!(kept(&cx), (0, 0), "no note is left that shows a formula");
}

#[std_test]
fn a_math_code_block_in_a_quote_is_one_formula_off_the_caret() {
    for doc in [
        "intro\n> ```math\n> \\int_0^1 x\\,dx\n> = \\frac{1}{2}\n> ```\nafter\n",
        "intro\n> > ```math\n> > \\int_0^1 x\\,dx\n> > ```\nafter\n",
    ] {
        let open = doc.find('>').unwrap();
        let body = doc.find("\\int").unwrap();
        let body_line = doc[..body].rfind('\n').unwrap() + 1;
        let close = doc.rfind("> ```").unwrap();
        let close_line = doc[..close].rfind('\n').unwrap() + 1;
        let (view, mut cx) = harness(doc);
        place_caret(&view, &mut cx, 0);
        let text_h = text_row_height(&view, &cx);

        let (_, block_h) = row_at(&view, &cx, open);
        assert!(block_h > text_h, "{doc:?}: {block_h} vs {text_h}");
        assert!(!has_row_at(&view, &cx, body_line), "{doc:?}");
        assert!(!has_row_at(&view, &cx, close_line), "{doc:?}");

        // Caret inside: the quoted source, line by line.
        place_caret(&view, &mut cx, body + 2);
        assert!(
            row_at(&view, &cx, body_line).0.contains("\\int_0^1"),
            "{doc:?}"
        );
        assert!(has_row_at(&view, &cx, close_line), "{doc:?}");
    }
}

#[std_test]
fn a_quoted_math_block_that_leaves_the_quote_stays_code() {
    // The quote ends before the closing fence, so the block ends with it.
    let doc = "> ```math\n> x^2\n\n```\nafter\n";
    let (view, mut cx) = harness(doc);
    place_caret(&view, &mut cx, doc.find("after").unwrap());
    assert!(row_at(&view, &cx, doc.find("> x^2").unwrap())
        .0
        .contains("x^2"));
}

#[std_test]
fn quoted_display_formulas_collapse_and_reopen_for_editing() {
    for block in [
        "> $$x$$",
        "- > $$x$$",
        "- > $$\n  > x^2\n  > $$",
        "> $$\n> x^2\n> $$",
        "> > $$\n> > x\n> > = y\n> > $$",
        "- > ```math\n  > x^2\n  > ```",
        "10. > > ~~~math\n    > > x^2\n    > > ~~~",
    ] {
        let doc = format!("intro\n\n{block}\n\nafter");
        let open = doc.find(block).unwrap();
        let body = doc.find('x').unwrap();
        let body_line = doc[..body].rfind('\n').unwrap() + 1;
        let (view, mut cx) = harness(&doc);
        place_caret(&view, &mut cx, 0);
        // Display math has one empty row for the image. Inline math
        // would leave figure spaces in the shaped text instead.
        assert!(row_at(&view, &cx, open).0.is_empty(), "{block}");
        if body_line != open {
            assert!(!has_row_at(&view, &cx, body_line), "{block}");
        }
        place_caret(&view, &mut cx, body);
        assert!(row_at(&view, &cx, body_line).0.contains('x'), "{block}");
        place_caret(&view, &mut cx, doc.len());
        assert!(row_at(&view, &cx, open).0.is_empty(), "{block}");
        let html = crate::markdown::exporter::markdown_to_html_body(&doc);
        assert!(
            html.contains("math math-display") && html.contains("<svg"),
            "{block}"
        );
    }
}
