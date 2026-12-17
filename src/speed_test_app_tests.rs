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

/// A folder of its own per test, as the tests run side by side.
fn test_dir(name: &str) -> PathBuf {
    crate::speed_test::note_dir_in(
        &std::env::temp_dir().join(format!("litemark-test-{}-{name}", std::process::id())),
    )
}

#[std_test]
fn tour_on_a_1_mb_note_reports_every_step() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| {
        let mut app = LiteMarkApp::test_new("# Start\n", cx);
        // Under the 1 MiB line, so the note opens on the UI thread here.
        app.speed_note_bytes = 1_000_000;
        app.speed_note_dir = test_dir("tour");
        app
    });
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

    // Closing its tab deletes the note.
    view.update(&mut cx, |app, cx| {
        app.close_speed_results(cx);
        let id = app.active_tab_id.clone();
        app.handle_close_tab(id);
        cx.notify();
    });
    redraw(&mut cx);
    let mut waited = 0;
    while path.exists() && waited < 200 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        waited += 1;
    }
    assert!(!path.exists(), "the test note was not deleted");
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
    let (view, cx) = cx.add_window_view(|_window, cx| {
        let mut app = LiteMarkApp::test_new("# Mine\n\nkeep me\n", cx);
        app.speed_note_bytes = 200_000;
        app.speed_note_dir = test_dir("switch");
        app
    });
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
    let dir = view.read_with(&cx, |app, _| app.speed_note_dir.clone());
    let _ = std::fs::remove_dir_all(dir.parent().expect("parent"));
}
