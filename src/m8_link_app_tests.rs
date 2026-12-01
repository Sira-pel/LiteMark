//! Ctrl+K and Ctrl+V with a URL on the clipboard (Milestone 8, W7).

use super::*;
use gpui::{ClipboardItem, Entity, TestAppContext, VisualTestContext};

// `use gpui::*` in this crate re-exports a `test` attribute that is not
// Rust's `#[test]`. Pin the std one so these stay ordinary unit tests.
use ::core::prelude::v1::test as std_test;

const NOTE: &str = "see docs now\n";

fn harness() -> (Entity<LiteMarkApp>, VisualTestContext) {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| {
        let mut app = LiteMarkApp::test_new(NOTE, cx);
        let tab = app.active_tab_mut().expect("tab");
        tab.caret.range = 4..8;
        tab.caret.reversed = false;
        app
    });
    (view, cx.clone())
}

fn content(view: &Entity<LiteMarkApp>, cx: &VisualTestContext) -> String {
    view.read_with(cx, |app, _| app.active_tab().expect("tab").content.clone())
}

#[std_test]
fn ctrl_k_fills_the_clipboard_url_as_the_destination() {
    let (view, mut cx) = harness();
    cx.write_to_clipboard(ClipboardItem::new_string("https://example.com/a".into()));
    view.update(&mut cx, |app, cx| app.handle_insert_link(cx));
    assert_eq!(
        content(&view, &cx),
        "see [docs](https://example.com/a) now\n"
    );
}

#[std_test]
fn ctrl_k_without_a_url_keeps_the_placeholder() {
    let (view, mut cx) = harness();
    cx.write_to_clipboard(ClipboardItem::new_string("just words".into()));
    view.update(&mut cx, |app, cx| app.handle_insert_link(cx));
    assert_eq!(content(&view, &cx), "see [docs](https://) now\n");
}

#[std_test]
fn ctrl_v_of_a_url_over_a_selection_links_it() {
    let (view, mut cx) = harness();
    cx.write_to_clipboard(ClipboardItem::new_string("https://example.com/a".into()));
    view.update(&mut cx, |app, cx| app.handle_paste(cx));
    assert_eq!(
        content(&view, &cx),
        "see [docs](https://example.com/a) now\n"
    );
}

#[std_test]
fn ctrl_k_on_existing_link_opens_editor_and_commits_in_one_undo_step() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| {
        let mut app = LiteMarkApp::test_new("see [docs](https://old.com) now\n", cx);
        app.settings.view_mode = ViewMode::Wysiwyg;
        app.active_tab_mut().expect("tab").place(6, false);
        app
    });
    let mut cx = cx.clone();

    view.update(&mut cx, |app, cx| {
        app.handle_insert_link(cx);
        let state = app.link_editor.as_ref().expect("link editor opened");
        assert_eq!(state.label, "docs");
        assert_eq!(state.url, "https://old.com");
        assert_eq!(app.pending_link_focus, Some(TextInput::LinkUrl));
    });

    view.update(&mut cx, |app, cx| {
        let state = app.link_editor.as_mut().expect("link editor");
        state.label = "guide".into();
        state.url = "https://new.com".into();
        app.commit_link_editor(cx);
        assert!(app.link_editor.is_none());
    });
    assert_eq!(content(&view, &cx), "see [guide](https://new.com) now\n");

    // Single undo restores the original link.
    view.update(&mut cx, |app, _cx| {
        app.active_tab_mut().expect("tab").undo();
    });
    assert_eq!(content(&view, &cx), "see [docs](https://old.com) now\n");
}

#[std_test]
fn ctrl_k_opens_existing_multiline_and_reference_links_without_editing() {
    for note in [
        "see [foo\nbar](https://original.test) now\n",
        "see [foo bar][key] now\n\n[key]: https://original.test\n",
        "see [foo bar][] now\n\n[foo bar]: https://original.test\n",
        "see [foo bar] now\n\n[foo bar]: https://original.test\n",
        "see [foo\nbar][key] now\n\n[key]: https://original.test\n",
    ] {
        let mut cx = TestAppContext::single();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut app = LiteMarkApp::test_new(note, cx);
            app.settings.view_mode = ViewMode::Wysiwyg;
            app.active_tab_mut().unwrap().place(6, false);
            app
        });
        let mut cx = cx.clone();

        view.update(&mut cx, |app, cx| {
            app.handle_insert_link(cx);
            let editor = app.link_editor.as_ref().expect("existing link opened");
            assert_eq!(editor.label, "foo bar");
            assert_eq!(editor.url, "https://original.test");
            assert_eq!(app.active_tab().unwrap().content, note);
            app.commit_link_editor(cx);
            assert_eq!(app.active_tab().unwrap().content, note);
        });
    }
}

#[std_test]
fn link_editor_unlink_and_context_remove_unwrap_link() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| {
        let mut app = LiteMarkApp::test_new("see [docs](https://old.com) now\n", cx);
        app.settings.view_mode = ViewMode::Wysiwyg;
        app.active_tab_mut().expect("tab").place(6, false);
        app
    });
    let mut cx = cx.clone();

    view.update(&mut cx, |app, cx| {
        assert!(app.open_link_editor_at_caret(cx));
        app.unlink_link_editor(cx);
        assert!(app.link_editor.is_none());
    });
    assert_eq!(content(&view, &cx), "see docs now\n");

    // Undo and test direct context-menu unlink_at_caret.
    view.update(&mut cx, |app, _cx| {
        let tab = app.active_tab_mut().expect("tab");
        tab.undo();
        tab.place(6, false);
        app.unlink_at_caret();
    });
    assert_eq!(content(&view, &cx), "see docs now\n");
}

#[std_test]
fn wysiwyg_cut_writes_balanced_markdown_and_leaves_valid_spans() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| {
        let mut app = LiteMarkApp::test_new("**Hello** world\n", cx);
        app.settings.view_mode = ViewMode::Wysiwyg;
        let tab = app.active_tab_mut().expect("tab");
        tab.caret.range = 4..12; // "llo** wo"
        tab.caret.reversed = false;
        app
    });
    let mut cx = cx.clone();

    view.update(&mut cx, |app, cx| app.handle_cut(cx));
    assert_eq!(content(&view, &cx), "**He**rld\n");

    let item = cx.read_from_clipboard().expect("clipboard item");
    assert_eq!(
        crate::model::clipboard::paste_text(&item, false).as_deref(),
        Some("llo wo")
    );
    assert_eq!(
        crate::model::clipboard::paste_text(&item, true).as_deref(),
        Some("**llo** wo")
    );
}

#[std_test]
fn link_editor_blocks_undo_when_focused_and_closes_if_doc_changes() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| {
        let mut app = LiteMarkApp::test_new("see [docs](https://old.com) now\n", cx);
        app.settings.view_mode = ViewMode::Wysiwyg;
        app.active_tab_mut().expect("tab").place(6, false);
        app
    });
    let mut cx = cx.clone();

    view.update(&mut cx, |app, cx| {
        assert!(app.open_link_editor_at_caret(cx));
        app.field_focus = crate::model::session::TextInput::LinkUrl;
        app.field_owns_keys = true;
        // Ctrl+K while Link Editor owns keys must not reset the open popover.
        assert!(!app.open_link_editor_at_caret(cx));
        if let Some(st) = app.link_editor.as_mut() {
            st.url = "https://edited.com".into();
        }
        // Undo while LinkUrl owns keys must not mutate the document behind the popover.
        app.handle_format_cmd("undo", cx);
        assert!(app.link_editor.is_some());
        // If focus returns to editor and an edit occurs, stale popover closes.
        app.field_focus = crate::model::session::TextInput::Editor;
        app.field_owns_keys = false;
        app.handle_format_cmd("bold", cx);
        assert!(app.link_editor.is_none());
    });
}

#[std_test]
fn cutting_or_pasting_in_the_document_dismisses_the_link_editor() {
    for cut in [false, true] {
        let mut cx = TestAppContext::single();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut app = LiteMarkApp::test_new("see [docs](url) now\n", cx);
            app.settings.view_mode = ViewMode::Wysiwyg;
            app.active_tab_mut().unwrap().caret.range = 6..8;
            app
        });
        let mut cx = cx.clone();
        cx.write_to_clipboard(ClipboardItem::new_string("xy".into()));
        view.update(&mut cx, |app, cx| {
            assert!(app.open_link_editor_at_caret(cx));
            if cut {
                app.handle_cut(cx);
            } else {
                app.handle_paste(cx);
            }
            assert!(app.link_editor.is_none());
        });
    }
}

#[std_test]
fn tab_and_shift_tab_cycle_between_link_editor_fields() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_, cx| {
        let mut app = LiteMarkApp::test_new("see [docs](url) now\n", cx);
        app.settings.view_mode = ViewMode::Wysiwyg;
        app.active_tab_mut().unwrap().place(6, false);
        let app_handle = cx.weak_entity();
        let mut make_field = |id, which| {
            let app_handle = app_handle.clone();
            cx.new(|cx| {
                LineField::new(
                    cx,
                    id,
                    "",
                    Arc::new(|_, _| {}),
                    Arc::new(|_, _, _| {}),
                    Arc::new(move |app| {
                        let _ = app_handle.update(app, |this, cx| this.claim_field(which, cx));
                    }),
                )
            })
        };
        app.link_label_field = make_field("link-label-field", TextInput::LinkLabel);
        app.link_url_field = make_field("link-url-field", TextInput::LinkUrl);
        app
    });
    let mut cx = cx.clone();
    view.update(&mut cx, |app, cx| {
        assert!(app.open_link_editor_at_caret(cx));
        cx.notify();
    });
    cx.run_until_parked();

    let focused = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            let app = view.read(cx);
            (
                app.link_label_field.read(cx).is_focused(window),
                app.link_url_field.read(cx).is_focused(window),
            )
        })
    };
    assert_eq!(focused(&mut cx), (false, true));
    cx.simulate_keystrokes("tab");
    assert_eq!(focused(&mut cx), (true, false));
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(focused(&mut cx), (false, true));
}
