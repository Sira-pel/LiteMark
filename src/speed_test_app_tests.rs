//! The built-in speed test, run headless on a 1 MB note: every step of the
//! tour reports a time, the note is left as generated, and it is deleted
//! once its tab closes.

use super::*;
use gpui::{TestAppContext, VisualTestContext};

// `use gpui::*` in this crate re-exports a `test` attribute that is not
// Rust's `#[test]`. Pin the std one so these stay ordinary unit tests.
use core::prelude::v1::test as std_test;

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _cx| window.refresh());
    cx.run_until_parked();
}

/// A base folder of its own per test, as the tests run side by side. Each
/// run makes its own folder inside it.
fn test_base(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!("litemark-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("test folder");
    base
}

/// A headless app whose speed test writes a small note under `name`.
fn test_app(content: &str, bytes: usize, name: &str, cx: &mut Context<LiteMarkApp>) -> LiteMarkApp {
    let mut app = LiteMarkApp::test_new(content, cx);
    app.speed_note_bytes = bytes;
    app.speed_note_base = test_base(name);
    app
}

/// Redraws until the test note is the active tab.
fn wait_for_note(view: &Entity<LiteMarkApp>, cx: &mut VisualTestContext) -> PathBuf {
    for _ in 0..500 {
        let open = view.read_with(cx, |app, _| {
            app.active_tab()
                .and_then(|tab| tab.file_path.clone())
                .filter(|path| crate::speed_test::is_test_note(path))
        });
        if let Some(path) = open {
            return path;
        }
        redraw(cx);
    }
    panic!("the note never opened");
}

#[std_test]
fn tour_on_a_1_mb_note_reports_every_step() {
    let mut cx = TestAppContext::single();
    // Under the 1 MiB line, so the note opens on the UI thread here.
    let (view, cx) = cx.add_window_view(|_window, cx| test_app("# Start\n", 1_000_000, "tour", cx));
    let mut cx = cx.clone();
    redraw(&mut cx);
    let mode_before = view.read_with(&cx, |app, _| app.settings.view_mode);

    view.update(&mut cx, |app, cx| app.start_speed_test(false, cx));
    let mut frames = 0;
    while view.read_with(&cx, |app, _| app.speed_report.is_none()) {
        redraw(&mut cx);
        frames += 1;
        assert!(frames < 5_000, "the tour never finished");
    }

    let (report, overlay, tab_len, modified, path, mode_after, find_shown) =
        view.read_with(&cx, |app, _| {
            let tab = app.active_tab().expect("tab");
            (
                app.speed_report.clone().expect("report"),
                app.speed_probe.is_some(),
                tab.content.len(),
                tab.is_modified,
                tab.file_path.clone(),
                app.settings.view_mode,
                app.show_find_replace,
            )
        });
    let r = &report.results;
    assert!(r.complete(), "{r:#?}");
    assert_eq!(r.scroll_frames.len(), crate::speed_test::SCROLL_FRAMES);
    assert_eq!(r.view_switches.len(), 2);
    assert!(!r.outline_jumps.is_empty());
    assert!(r.search_hits > 0);
    assert!(report.text.contains("speed test"));
    // The overlay goes away with the test unless it was turned on by hand.
    assert!(!overlay);
    // Typing was taken back out, and the view and find bar are as before.
    assert_eq!(Some(tab_len), r.note.map(|n| n.bytes));
    assert!(!modified);
    assert_eq!(mode_after, mode_before);
    assert!(!find_shown);
    let path = path.expect("the test note is open");
    assert!(crate::speed_test::is_test_note(&path));
    assert!(path.exists());
    // Never saved as an open tab or a recent note.
    view.read_with(&cx, |app, _| {
        assert!(!app.settings.open_tabs.contains(&path));
        assert!(!app.settings.recent_notes.contains(&path));
    });

    // Esc closes the results first, even with an error banner behind them.
    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            app.error_message = Some("behind".into());
            app.handle_close_modal(window, cx);
            assert!(app.speed_report.is_none());
            assert!(app.error_message.is_some());
            app.error_message = None;
        })
    });

    // Closing its tab deletes the note.
    view.update(&mut cx, |app, cx| {
        app.close_speed_results(cx);
        let id = app.active_tab_id.clone();
        app.handle_close_tab(id);
        cx.notify();
    });
    redraw(&mut cx);
    // A background thread deletes the note, then its folder: wait for both.
    let run_dir = path.parent().expect("run folder");
    let mut waited = 0;
    while (path.exists() || run_dir.exists()) && waited < 200 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        waited += 1;
    }
    assert!(!path.exists(), "the test note was not deleted");
    assert!(!run_dir.exists(), "the run folder was not deleted");
    let _ = std::fs::remove_dir_all(path.parent().and_then(Path::parent).expect("parent"));
}

#[std_test]
fn overlay_turns_on_and_off_by_hand() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("# Hi\n", cx));
    let mut cx = cx.clone();
    view.update(&mut cx, |app, cx| app.toggle_speed_overlay(cx));
    for _ in 0..3 {
        redraw(&mut cx);
    }
    let latest = view.read_with(&cx, |app, _| {
        assert!(app.speed_overlay_on());
        app.speed_probe.as_ref().map(|p| p.borrow().meter_latest())
    });
    assert!(latest.flatten().is_some(), "the overlay timed no frame");
    view.update(&mut cx, |app, cx| app.toggle_speed_overlay(cx));
    redraw(&mut cx);
    view.read_with(&cx, |app, _| {
        assert!(!app.speed_overlay_on());
        assert!(app.speed_probe.is_none());
    });
}

#[std_test]
fn switching_away_from_the_note_stops_the_tour() {
    let mut cx = TestAppContext::single();
    let (view, cx) =
        cx.add_window_view(|_window, cx| test_app("# Mine\n\nkeep me\n", 200_000, "switch", cx));
    let mut cx = cx.clone();
    redraw(&mut cx);
    let mine = view.read_with(&cx, |app, _| app.active_tab_id.clone());
    view.update(&mut cx, |app, cx| app.start_speed_test(false, cx));
    // Wait for the note to open, then go back to the user's own note.
    let mut frames = 0;
    while view.read_with(&cx, |app, _| app.active_tab_id == mine) {
        redraw(&mut cx);
        frames += 1;
        assert!(frames < 500, "the note never opened");
    }
    view.update(&mut cx, |app, cx| {
        app.active_tab_id = mine.clone();
        cx.notify();
    });
    for _ in 0..20 {
        redraw(&mut cx);
    }
    view.read_with(&cx, |app, _| {
        assert!(app.speed_probe.is_none(), "the tour kept running");
        assert!(app.speed_report.is_none());
        let tab = app.active_tab().expect("tab");
        assert_eq!(tab.content, "# Mine\n\nkeep me\n");
        assert!(!tab.is_modified);
    });
    let base = view.read_with(&cx, |app, _| app.speed_note_base.clone());
    let _ = std::fs::remove_dir_all(base);
}

#[std_test]
fn a_stuck_step_times_out_and_puts_the_view_back() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| test_app("# Mine\n", 200_000, "stuck", cx));
    let mut cx = cx.clone();
    redraw(&mut cx);
    let mode_before = view.read_with(&cx, |app, _| app.settings.view_mode);
    view.update(&mut cx, |app, cx| app.start_speed_test(false, cx));
    wait_for_note(&view, &mut cx);
    // Let the tour reach the view switches, then make it look stuck.
    for _ in 0..(crate::speed_test::SCROLL_FRAMES + 8) {
        redraw(&mut cx);
    }
    view.update(&mut cx, |app, _| {
        app.backdate_speed_tour(std::time::Duration::from_secs(120))
    });
    redraw(&mut cx);
    view.read_with(&cx, |app, _| {
        assert!(app.speed_probe.is_none(), "the tour kept waiting");
        assert!(app.speed_report.is_none());
        let error = app.error_message.clone().unwrap_or_default();
        assert!(error.contains("took longer than"), "{error}");
        assert_eq!(app.settings.view_mode, mode_before);
    });
    let base = view.read_with(&cx, |app, _| app.speed_note_base.clone());
    let _ = std::fs::remove_dir_all(base);
}

#[std_test]
fn the_command_line_run_fails_with_exit_code_1_when_stopped() {
    let mut cx = TestAppContext::single();
    let (view, cx) =
        cx.add_window_view(|_window, cx| test_app("# Mine\n", 200_000, "cli-fail", cx));
    let mut cx = cx.clone();
    redraw(&mut cx);
    let mine = view.read_with(&cx, |app, _| app.active_tab_id.clone());
    view.update(&mut cx, |app, cx| app.start_speed_test(true, cx));
    let note = wait_for_note(&view, &mut cx);
    view.update(&mut cx, |app, cx| {
        app.active_tab_id = mine.clone();
        cx.notify();
    });
    for _ in 0..5 {
        redraw(&mut cx);
    }
    view.read_with(&cx, |app, _| {
        assert_eq!(app.speed_exit_code, Some(1));
        assert!(app.speed_probe.is_none());
        assert!(app.speed_note_dirs.is_empty());
    });
    // The note was deleted before quitting.
    assert!(!note.exists());
    let base = view.read_with(&cx, |app, _| app.speed_note_base.clone());
    let _ = std::fs::remove_dir_all(base);
}

#[std_test]
fn esc_cancels_and_running_again_starts_a_new_note() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| test_app("# Mine\n", 200_000, "cancel", cx));
    let mut cx = cx.clone();
    redraw(&mut cx);
    view.update(&mut cx, |app, cx| app.start_speed_test(false, cx));
    let first = wait_for_note(&view, &mut cx);
    // Running it again starts over with a note of its own.
    view.update(&mut cx, |app, cx| app.start_speed_test(false, cx));
    let mut second = first.clone();
    for _ in 0..500 {
        second = wait_for_note(&view, &mut cx);
        if second != first {
            break;
        }
        redraw(&mut cx);
    }
    assert_ne!(first, second, "the second run reused the first note");
    // Esc stops it.
    cx.update(|window, cx| {
        view.update(cx, |app, cx| app.handle_close_modal(window, cx));
    });
    redraw(&mut cx);
    view.read_with(&cx, |app, _| {
        assert!(app.speed_probe.is_none(), "Esc did not stop the test");
        assert!(app.speed_report.is_none());
    });
    let base = view.read_with(&cx, |app, _| app.speed_note_base.clone());
    let _ = std::fs::remove_dir_all(base);
}

#[std_test]
fn results_card_takes_the_keyboard() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("# Hi\n", cx));
    let mut cx = cx.clone();
    view.update(&mut cx, |app, cx| {
        app.speed_report = Some(speed_test::SpeedReport {
            results: crate::speed_test::SpeedResults::default(),
            text: "results".into(),
            copied: false,
        });
        cx.notify();
    });
    redraw(&mut cx);
    view.read_with(&cx, |app, _| assert_eq!(app.modal_choice_count(), 1));
    let focused = cx.update(|window, cx| view.read(cx).prompt_focus_handle.is_focused(window));
    assert!(focused, "the results card did not take focus");
    cx.dispatch_action(PromptConfirm);
    redraw(&mut cx);
    view.read_with(&cx, |app, _| {
        assert!(app.speed_report.is_none(), "Enter did not close the card");
        let tab = app.active_tab().expect("tab");
        assert_eq!(tab.content, "# Hi\n");
        assert!(!tab.is_modified);
    });
}

#[std_test]
fn saving_the_test_note_asks_for_a_name_and_saves_into_the_workspace() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| test_app("# Mine\n", 200_000, "save", cx));
    let mut cx = cx.clone();
    let workspace = test_base("save-workspace");
    view.update(&mut cx, |app, _| {
        app.workspace.folder_path = workspace.clone()
    });
    redraw(&mut cx);
    view.update(&mut cx, |app, cx| app.start_speed_test(false, cx));
    let note = wait_for_note(&view, &mut cx);
    cx.update(|window, cx| {
        view.update(cx, |app, cx| app.handle_close_modal(window, cx));
    });
    redraw(&mut cx);
    let generated = std::fs::read_to_string(&note).expect("test note");
    let id = view.update(&mut cx, |app, _| {
        assert!(app.speed_probe.is_none(), "the tour kept running");
        let tab = app.active_tab_mut().expect("tab");
        tab.edit(0..0, "my edit\n");
        tab.id.clone()
    });

    // Ctrl+S asks for a name, as Save As does, and leaves the temporary note alone.
    view.update(&mut cx, |app, cx| app.handle_save(cx));
    view.read_with(&cx, |app, _| {
        assert_eq!(app.save_as_tab.as_deref(), Some(id.as_str()));
        assert!(app.active_tab().expect("tab").is_modified);
    });
    assert_eq!(
        std::fs::read_to_string(&note).expect("test note"),
        generated
    );

    // Naming it saves into the workspace, and the run folder goes.
    view.update(&mut cx, |app, cx| {
        app.commit_save_naming(Some("Kept speed note".into()), cx)
    });
    redraw(&mut cx);
    let saved = view.read_with(&cx, |app, _| {
        let tab = app.active_tab().expect("tab");
        assert!(!tab.is_modified);
        tab.file_path.clone().expect("saved path")
    });
    assert!(saved.starts_with(&workspace), "{saved:?}");
    assert!(!crate::speed_test::is_test_note(&saved));
    assert!(std::fs::read_to_string(&saved)
        .expect("saved note")
        .starts_with("my edit\n"));
    for _ in 0..200 {
        if !note.parent().expect("run folder").exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        !note.parent().expect("run folder").exists(),
        "the run folder stayed"
    );

    let base = view.read_with(&cx, |app, _| app.speed_note_base.clone());
    let _ = std::fs::remove_dir_all(base);
    let _ = std::fs::remove_dir_all(workspace);
}
