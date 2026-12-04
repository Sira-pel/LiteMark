//! Typed characters as the window delivers them.

use super::*;
use gpui::TestAppContext;

use ::core::prelude::v1::test as std_test;

fn typed(input: &str) -> String {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    let mut cx = cx.clone();
    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            for ch in input.chars() {
                app.replace_text_in_range(None, &ch.to_string(), window, cx);
            }
        });
    });
    view.read_with(&cx, |app, _| app.active_tab().unwrap().content.clone())
}

#[std_test]
fn three_backticks_start_a_fence_without_a_stray_closer() {
    assert_eq!(typed("```"), "```");
}

#[std_test]
fn inline_code_still_auto_closes() {
    assert_eq!(typed("`a`"), "`a`");
    assert_eq!(typed("`"), "``");
}

#[std_test]
fn wysiwyg_prefix_guard_uses_parsed_context_not_isolated_line() {
    let mut cx = TestAppContext::single();
    let fenced = "```\n# comment\n```";
    let (view, cx) = cx.add_window_view(|_window, cx| {
        let mut app = LiteMarkApp::test_new(fenced, cx);
        app.settings.view_mode = ViewMode::Wysiwyg;
        app.active_tab_mut().unwrap().place(4, false);
        app
    });
    let mut cx = cx.clone();
    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            app.replace_text_in_range(None, "x", window, cx);
        });
    });
    let after = view.read_with(&cx, |app, _| app.active_tab().unwrap().content.clone());
    assert_eq!(after, "```\nx# comment\n```");

    let tab_heading = "#\tHeading";
    let (view2, cx2) = cx_new_wysiwyg(tab_heading, 0);
    let mut cx2 = cx2;
    cx2.update(|window, cx| {
        view2.update(cx, |app, cx| {
            app.replace_text_in_range(None, "x", window, cx);
        });
    });
    let after2 = view2.read_with(&cx2, |app, _| app.active_tab().unwrap().content.clone());
    assert_eq!(after2, "#\txHeading");
}

fn cx_new_wysiwyg(content: &str, cursor: usize) -> (Entity<LiteMarkApp>, gpui::VisualTestContext) {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| {
        let mut app = LiteMarkApp::test_new(content, cx);
        app.settings.view_mode = ViewMode::Wysiwyg;
        app.active_tab_mut().unwrap().place(cursor, false);
        app
    });
    (view, cx.clone())
}

#[std_test]
fn wysiwyg_overtype_and_autowrap_do_not_corrupt_hidden_delimiters() {
    // Typing `]` at `[hello|](url)` must not step into hidden `](url)` and
    // escapes `]` so the Markdown link stays valid.
    let link = "[hello](url)";
    let (view, mut cx) = cx_new_wysiwyg(link, 6);
    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            app.replace_text_in_range(None, "]", window, cx);
        });
    });
    view.read_with(&cx, |app, _| {
        let tab = app.active_tab().unwrap();
        assert_eq!(tab.content, "[hello\\]](url)");
        assert_eq!(tab.cursor_offset(), 8);
        let parsed = crate::markdown::parse_document(&tab.content);
        let line0 = parsed.resolve_line(0, &tab.content);
        assert_eq!(line0.display_text(&tab.content), "hello]");
        assert!(line0
            .inline_pairs()
            .any(|p| p.kind == crate::markdown::InlineTagKind::Link));
    });

    // Typing `` ` `` at `` ``foo|`` `` must re-fence rather than split `` `` ``.
    let code = "``foo``";
    let (view2, mut cx2) = cx_new_wysiwyg(code, 5);
    cx2.update(|window, cx| {
        view2.update(cx, |app, cx| {
            app.replace_text_in_range(None, "`", window, cx);
        });
    });
    view2.read_with(&cx2, |app, _| {
        let tab = app.active_tab().unwrap();
        assert_ne!(tab.content, "``foo``");
        let parsed = crate::markdown::parse_document(&tab.content);
        assert_eq!(
            parsed
                .resolve_line(0, &tab.content)
                .display_text(&tab.content),
            "foo`"
        );
    });

    // Auto-wrapping a selection spanning `**` widens to cover the whole bold
    // span and never deletes selected text.
    let md = "**Hello** world";
    let mut cx3 = TestAppContext::single();
    let (view3, cx3) = cx3.add_window_view(|_window, cx| {
        let mut app = LiteMarkApp::test_new(md, cx);
        app.settings.view_mode = ViewMode::Wysiwyg;
        let tab = app.active_tab_mut().unwrap();
        tab.caret.range = 4..12; // "llo** wo"
        app
    });
    let mut cx3 = cx3.clone();
    cx3.update(|window, cx| {
        view3.update(cx, |app, cx| {
            app.replace_text_in_range(None, "(", window, cx);
        });
    });
    let after3 = view3.read_with(&cx3, |app, _| app.active_tab().unwrap().content.clone());
    assert_eq!(after3, "(**Hello** wo)rld");

    // Auto-wrapping across a newline and bold text also wraps without deleting.
    let multi = "**Hello**\nworld";
    let mut cx4 = TestAppContext::single();
    let (view4, cx4) = cx4.add_window_view(|_window, cx| {
        let mut app = LiteMarkApp::test_new(multi, cx);
        app.settings.view_mode = ViewMode::Wysiwyg;
        let tab = app.active_tab_mut().unwrap();
        tab.caret.range = 4..multi.len();
        app
    });
    let mut cx4 = cx4.clone();
    cx4.update(|window, cx| {
        view4.update(cx, |app, cx| {
            app.replace_text_in_range(None, "\"", window, cx);
        });
    });
    let after4 = view4.read_with(&cx4, |app, _| app.active_tab().unwrap().content.clone());
    assert_eq!(after4, "\"**Hello**\nworld\"");

    // `(` at the end of a bold word (`**bold|**`) still auto-pairs `()`.
    let (view5, mut cx5) = cx_new_wysiwyg("**bold**", 6);
    cx5.update(|window, cx| {
        view5.update(cx, |app, cx| {
            app.replace_text_in_range(None, "(", window, cx);
        });
    });
    let after5 = view5.read_with(&cx5, |app, _| app.active_tab().unwrap().content.clone());
    assert_eq!(after5, "**bold()**");

    // Triple-clicking a list line and wrapping with `(` closes before `\n- `.
    let list_md = "- a\n- b";
    let (view6, mut cx6) = cx_new_wysiwyg(list_md, 2);
    cx6.update(|window, cx| {
        view6.update(cx, |app, cx| {
            app.active_tab_mut().unwrap().select_line();
            app.replace_text_in_range(None, "(", window, cx);
        });
    });
    let after6 = view6.read_with(&cx6, |app, _| app.active_tab().unwrap().content.clone());
    assert_eq!(after6, "- (a)\n- b");

    // Typing `` ` `` over a selection inside a code span does nothing.
    let (view7, mut cx7) = cx_new_wysiwyg("`code`", 2);
    cx7.update(|window, cx| {
        view7.update(cx, |app, cx| {
            app.active_tab_mut().unwrap().caret.range = 2..4;
            app.replace_text_in_range(None, "`", window, cx);
        });
    });
    let after7 = view7.read_with(&cx7, |app, _| app.active_tab().unwrap().content.clone());
    assert_eq!(after7, "`code`");
}

#[std_test]
#[allow(clippy::reversed_empty_ranges)]
fn entity_input_handler_handles_reversed_utf16_ranges() {
    let (view, mut cx) = cx_new_wysiwyg("hello world", 0);
    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            let mut adjusted = None;
            let got = app.text_for_range(5..1, &mut adjusted, window, cx);
            assert_eq!(got.as_deref(), Some("ello"));
            assert_eq!(adjusted, Some(1..5));
            let _ = app.bounds_for_range(5..1, Bounds::default(), window, cx);
            app.replace_text_in_range(Some(5..1), "X", window, cx);
        });
    });
    let after = view.read_with(&cx, |app, _| app.active_tab().unwrap().content.clone());
    assert_eq!(after, "hX world");
}

#[std_test]
fn committing_ime_punctuation_replaces_the_preedit_literally() {
    let content = "🦀 tail";
    for mode in [ViewMode::Raw, ViewMode::Wysiwyg] {
        let (view, mut cx) = cx_new_wysiwyg(content, "🦀".len());
        cx.update(|window, cx| {
            view.update(cx, |app, cx| {
                app.settings.view_mode = mode;
                app.replace_and_mark_text_in_range(None, "(", Some(1..1), window, cx);
                assert_eq!(app.marked_text_range(window, cx), Some(2..3));

                app.replace_text_in_range(None, "(", window, cx);
                let tab = app.active_tab_mut().unwrap();
                assert_eq!(tab.content, "🦀( tail");
                assert_eq!(tab.selection_range(), 5..5);
                assert!(tab.marked_range.is_none());
                assert!(tab.undo());
                assert_eq!(tab.content, content);
            });
        });
    }
}

#[std_test]
fn committing_ime_bracket_preserves_wysiwyg_link_labels() {
    let url = "https://example.com";
    for content in [
        "[label](https://example.com)",
        "**[label](https://example.com)**",
        "[label][dest]\n\n[dest]: https://example.com",
    ] {
        let cursor = content.find("label").unwrap() + 2;
        let (view, mut cx) = cx_new_wysiwyg(content, cursor);
        cx.update(|window, cx| {
            view.update(cx, |app, cx| {
                app.replace_and_mark_text_in_range(None, "x", None, window, cx);
                let marked = app.marked_text_range(window, cx).unwrap();
                app.replace_text_in_range(Some(marked), "]", window, cx);

                let tab = app.active_tab().unwrap();
                let parsed = crate::markdown::parse_document(&tab.content);
                let line = parsed.resolve_line(0, &tab.content);
                assert_eq!(line.display_text(&tab.content), "la]bel", "{content}");
                assert!(line
                    .link_hits()
                    .iter()
                    .any(|(_, target)| target.as_ref() == url));
                assert!(tab.marked_range.is_none());
            });
        });
    }
}

#[std_test]
fn unchanged_ime_punctuation_preserves_enclosing_markdown() {
    for (source, at, text, expected) in [
        ("==highlight==", 6, "=", "==high\\=light=="),
        ("**bold**", 4, "a*", "**boa\\*ld**"),
        ("**bold**", 4, "*", "**bo\\*ld**"),
        ("~~strike~~", 5, "a~", "~~stra\\~ike~~"),
        (
            "[label](https://example.com)",
            3,
            "]",
            "[la\\]bel](https://example.com)",
        ),
        (
            "[label](https://example.com)",
            3,
            "\\",
            "[la\\\\bel](https://example.com)",
        ),
        (
            "[label](https://example.com)",
            6,
            "a\\",
            "[labela\\\\](https://example.com)",
        ),
    ] {
        let (view, mut cx) = cx_new_wysiwyg(source, at);
        cx.update(|window, cx| {
            view.update(cx, |app, cx| {
                let end = text.encode_utf16().count();
                app.replace_and_mark_text_in_range(None, text, Some(0..end), window, cx);
                let marked = app.marked_text_range(window, cx).unwrap();
                assert_eq!(
                    app.selected_text_range(false, window, cx).unwrap().range,
                    marked
                );
                app.replace_text_in_range(Some(marked), text, window, cx);
                let tab = app.active_tab().unwrap();
                assert_eq!(tab.content, expected, "preedit {text:?} in {source:?}");
                assert!(tab.marked_range.is_none());
            });
        });
    }
}

#[std_test]
fn platform_replacements_clear_armed_formats() {
    for ime in [false, true] {
        let (view, mut cx) = cx_new_wysiwyg("", 0);
        cx.update(|window, cx| {
            view.update(cx, |app, cx| {
                app.active_tab_mut().unwrap().pending_formats.bold = true;
                if ime {
                    app.replace_and_mark_text_in_range(None, "한", None, window, cx);
                    app.replace_text_in_range(None, "한", window, cx);
                } else {
                    app.replace_text_in_range(Some(0..0), "\n", window, cx);
                }
                assert!(!app.active_tab().unwrap().pending_formats.bold);
                app.replace_text_in_range(None, "x", window, cx);
                assert_eq!(
                    app.active_tab().unwrap().content,
                    if ime { "한x" } else { "\nx" }
                );
            });
        });
    }
}

#[std_test]
fn interrupting_picture_ime_keeps_normal_auto_pairing() {
    for undo in [false, true] {
        let (view, mut cx) = cx_new_wysiwyg("![cat](cat.png)\ntail", 0);
        cx.update(|window, cx| {
            view.update(cx, |app, cx| {
                app.replace_and_mark_text_in_range(None, "あ", None, window, cx);
                let tab = app.active_tab_mut().unwrap();
                assert!(tab.ime_opened_line.is_some());
                if undo {
                    assert!(tab.undo());
                } else {
                    let end = tab.content.len();
                    tab.edit(end..end, "!");
                }
                assert!(tab.marked_range.is_none());
                tab.caret.move_to(tab.content.len());
                app.replace_text_in_range(None, "(", window, cx);
                let tab = app.active_tab().unwrap();
                assert!(tab.content.ends_with("()"), "{}", tab.content);
                assert!(tab.ime_opened_line.is_none());
            });
        });
    }
}

#[std_test]
fn platform_newline_replaces_the_requested_utf16_range() {
    let (view, mut cx) = cx_new_wysiwyg("🦀 text\r\nsecond", 0);
    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            app.replace_text_in_range(Some(3..7), "\n", window, cx);
            let tab = app.active_tab().unwrap();
            assert_eq!(tab.content, "🦀 \r\n\r\nsecond");
            assert_eq!(tab.selection_range(), 7..7);
        });
    });
}

#[std_test]
fn modal_prompt_blocks_ime_preedit_in_the_editor() {
    let (view, mut cx) = cx_new_wysiwyg("# Note", 6);
    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            app.prompt = Some(Prompt::CloseWindow);
            app.replace_and_mark_text_in_range(None, "ខ្មែរ", None, window, cx);
            let tab = app.active_tab().unwrap();
            assert_eq!(tab.content, "# Note");
            assert!(tab.marked_range.is_none());
            assert!(!tab.is_modified);
        });
    });
}

#[std_test]
fn cancelling_ime_before_a_picture_removes_its_temporary_line() {
    let content = "![cat](cat.png)\r\nnext";
    let (view, mut cx) = cx_new_wysiwyg(content, 0);
    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            let preedit = "ខ្មែរ";
            app.replace_and_mark_text_in_range(None, preedit, None, window, cx);
            assert_eq!(
                app.active_tab().unwrap().content,
                format!("{preedit}\r\n{content}")
            );
            let marked = app.marked_text_range(window, cx).unwrap();
            app.replace_text_in_range(Some(marked), "", window, cx);
            let tab = app.active_tab_mut().unwrap();
            assert_eq!(tab.content, content);
            assert_eq!(tab.selection_range(), 0..0);
            assert!(tab.marked_range.is_none());
            assert!(tab.ime_opened_line.is_none());
            assert!(!tab.undo());
        });
    });
}

#[std_test]
fn task_checkbox_click_handles_tab_checkbox() {
    assert_eq!(
        crate::markdown::parser::checkbox_click_replacement("[\t]"),
        "[x]"
    );
    assert_eq!(
        crate::markdown::parser::checkbox_click_replacement("[x]"),
        "[ ]"
    );
}

#[std_test]
fn wrapped_wysiwyg_sub_maps_include_leading_trailing_and_split_delimiters() {
    let md = "# **AlphaBetaGammaDelta** **EpsilonZetaEtaThetaIotaKappaLambda**";
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|window, cx| {
        window.resize(size(px(280.0), px(400.0)));
        let mut app = LiteMarkApp::test_new(md, cx);
        app.settings.view_mode = ViewMode::Wysiwyg;
        app.show_sidebar = false;
        app
    });
    let mut cx = cx.clone();
    cx.update(|window, _cx| window.refresh());
    cx.run_until_parked();

    view.read_with(&cx, |app, _| {
        let paint = app.editor_paint.borrow();
        let rows: Vec<_> = paint.rows.iter().filter(|r| r.line_index == 0).collect();
        assert!(rows.len() >= 2, "expected wrapped heading rows");
        assert_eq!(rows.first().unwrap().byte_start, 0);
        assert_eq!(rows.last().unwrap().byte_end(), md.len());
        for pair in rows.windows(2) {
            assert_eq!(pair[0].byte_end, pair[1].byte_start);
        }
    });
}

#[std_test]
fn raw_mode_ime_marked_range_does_not_leak_onto_earlier_tab_line() {
    let content = "\tfoo\nbar";
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| {
        let mut app = LiteMarkApp::test_new(content, cx);
        app.settings.view_mode = ViewMode::Raw;
        app.active_tab_mut().unwrap().marked_range = Some(5..8);
        app
    });
    let mut cx = cx.clone();
    cx.update(|window, _cx| window.refresh());
    cx.run_until_parked();

    view.read_with(&cx, |app, _| {
        let paint = app.editor_paint.borrow();
        assert!(paint.rows.len() >= 2);
        let row0 = &paint.rows[0];
        // Tab-expanded row 0 has 1 unsplit run when no IME underline leaks onto it.
        assert_eq!(row0.shaped.runs.len(), 1);
    });
}
