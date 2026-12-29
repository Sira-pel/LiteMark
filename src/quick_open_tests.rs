//! The Ctrl+P pop-up: opening a note from the Notes list, and a line from
//! the Contents list.

use super::*;
use gpui::TestAppContext;

// `use gpui::*` in this crate re-exports a `test` attribute that is not
// the std one. Pin the std one so these stay ordinary unit tests.
use ::core::prelude::v1::test as std_test;

/// A temp workspace with a few notes, removed on drop.
struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("litemark-quick-open-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("projects")).unwrap();
        std::fs::write(root.join("alpha.md"), "# Alpha\n\nnothing here\n").unwrap();
        std::fs::write(
            root.join("projects").join("beta plan.md"),
            "# Beta\n\nfirst line\nthe Needle is here, and a needle again\nlast\n",
        )
        .unwrap();
        Self { root }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn app_in<'a>(
    fixture: &Fixture,
    cx: &'a mut TestAppContext,
) -> (Entity<LiteMarkApp>, &'a mut gpui::VisualTestContext) {
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, _cx| {
        app.workspace = scan_workspace_dir(&fixture.root, true).into();
        app.refresh_workspace_ids();
    });
    (view, cx)
}

#[std_test]
fn enter_on_a_notes_result_opens_that_note() {
    let fixture = Fixture::new("notes");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    view.update(cx, |app, cx| {
        app.open_quick_open(QuickMode::Notes, cx);
        assert!(app.input_blocked(), "the editor must not take keys");
        app.quick_open_query_changed("bplan".into(), cx);
        let open = app.quick_open.as_ref().unwrap();
        assert_eq!(open.notes.len(), 1);
        assert_eq!(open.notes[0].name, "beta plan.md");
        assert_eq!(open.notes[0].folder, "projects");

        app.quick_open_activate(None, cx);
        assert!(app.quick_open.is_none());
        assert!(!app.input_blocked());
        let tab = app.active_tab().unwrap();
        assert_eq!(
            tab.file_path.as_deref(),
            Some(fixture.root.join("projects").join("beta plan.md").as_path())
        );
        assert!(tab.content.contains("Needle"));
    });
}

#[std_test]
fn empty_query_lists_the_recent_notes() {
    let fixture = Fixture::new("recents");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    view.update(cx, |app, cx| {
        app.settings.recent_notes = vec![
            fixture.root.join("projects").join("beta plan.md"),
            fixture.root.join("alpha.md"),
            fixture.root.join("gone.md"),
        ];
        app.open_quick_open(QuickMode::Notes, cx);
        let names: Vec<_> = app
            .quick_open
            .as_ref()
            .unwrap()
            .notes
            .iter()
            .map(|hit| hit.name.as_str())
            .collect();
        // A recent note that no longer exists is not offered.
        assert_eq!(names, vec!["beta plan.md", "alpha.md"]);
    });
}

#[std_test]
fn switching_modes_keeps_the_query() {
    let fixture = Fixture::new("switch");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    view.update(cx, |app, cx| {
        app.open_quick_open(QuickMode::Notes, cx);
        app.quick_open_query_changed("alpha".into(), cx);
        app.quick_open_switch_mode(cx);
        let open = app.quick_open.as_ref().unwrap();
        assert_eq!(open.mode, QuickMode::Contents);
        assert_eq!(open.query, "alpha");
        app.quick_open_switch_mode(cx);
        assert_eq!(app.quick_open.as_ref().unwrap().mode, QuickMode::Notes);
        assert_eq!(app.quick_open.as_ref().unwrap().notes.len(), 1);
    });
}

#[std_test]
fn contents_search_runs_in_the_background_and_lists_lines() {
    let fixture = Fixture::new("contents");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    view.update(cx, |app, cx| {
        app.open_quick_open(QuickMode::Contents, cx);
        app.quick_open_query_changed("needle".into(), cx);
        assert!(app.quick_open.as_ref().unwrap().searching);
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(400));
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        let open = app.quick_open.as_ref().unwrap();
        assert!(!open.searching);
        assert_eq!(open.contents.len(), 1);
        assert_eq!(open.contents[0].name, "beta plan.md");
        assert_eq!(open.contents[0].line, 4);
    });
}

#[std_test]
fn contents_search_finds_text_at_the_end_of_a_big_note() {
    let fixture = Fixture::new("big");
    let line = "plain words in a long note\n";
    let lines = 5_000_000 / line.len();
    let text = line.repeat(lines) + "the treasure is here\n";
    std::fs::write(fixture.root.join("big.md"), text).unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    view.update(cx, |app, cx| {
        app.open_quick_open(QuickMode::Contents, cx);
        app.quick_open_query_changed("treasure".into(), cx);
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(400));
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        let open = app.quick_open.as_ref().unwrap();
        assert!(!open.searching);
        assert_eq!(open.contents.len(), 1);
        assert_eq!(open.contents[0].name, "big.md");
        assert_eq!(open.contents[0].line, lines + 1);
    });
}

#[std_test]
fn a_stale_search_is_dropped_when_the_query_changes() {
    let fixture = Fixture::new("stale");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    view.update(cx, |app, cx| {
        app.open_quick_open(QuickMode::Contents, cx);
        app.quick_open_query_changed("needle".into(), cx);
        app.quick_open_query_changed("nothing".into(), cx);
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(400));
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        let open = app.quick_open.as_ref().unwrap();
        assert_eq!(open.contents.len(), 1);
        assert_eq!(open.contents[0].name, "alpha.md");
    });
}

#[std_test]
fn enter_on_a_contents_hit_selects_the_match_and_fills_the_find_bar() {
    check_contents_hit(false);
    check_contents_hit(true);
}

fn check_contents_hit(background_read: bool) {
    let fixture = Fixture::new(if background_read { "hit-async" } else { "hit" });
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    let path = fixture.root.join("projects").join("beta plan.md");
    view.update(cx, |app, cx| {
        if background_read {
            app.async_read_bytes = 0;
        }
        app.open_quick_open(QuickMode::Contents, cx);
        let hits = search_contents(
            std::slice::from_ref(&path),
            &fixture.root,
            "needle",
            |p| std::fs::read_to_string(p).ok(),
            || false,
            3,
            10,
        );
        assert_eq!(hits.len(), 1);
        let open = app.quick_open.as_mut().unwrap();
        open.query = "needle".into();
        open.contents = hits;

        app.quick_open_activate(None, cx);
        assert!(app.quick_open.is_none());
        if background_read {
            assert_eq!(app.note_loading.as_ref(), Some(&path));
        }
    });
    cx.run_until_parked();
    view.update(cx, |app, _cx| {
        assert_eq!(app.find_term, "needle");
        assert!(app.show_find_replace);
        let tab = app.active_tab().unwrap();
        assert_eq!(tab.file_path.as_deref(), Some(path.as_path()));
        let start = tab.content.find("Needle").unwrap();
        assert_eq!(tab.selection_range(), start..start + "needle".len());
        assert_eq!(app.find_index, Some(0));
        assert_eq!(app.find_hits.len(), 2);

        // Enter in the find bar goes on to the next match.
        app.find_next();
        let tab = app.active_tab().unwrap();
        let second = tab.content.rfind("needle").unwrap();
        assert_eq!(tab.selection_range(), second..second + "needle".len());
        assert_eq!(app.find_index, Some(1));
    });
}

#[std_test]
fn escape_closes_the_pop_up() {
    let fixture = Fixture::new("escape");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    view.update(cx, |app, cx| app.open_quick_open(QuickMode::Notes, cx));
    cx.update(|window, cx| {
        view.update(cx, |app, cx| app.handle_close_modal(window, cx));
    });
    view.read_with(cx, |app, _| {
        assert!(app.quick_open.is_none());
        assert_eq!(app.field_focus, TextInput::Editor);
    });
}

#[std_test]
fn contents_search_sees_unsaved_edits_in_open_notes() {
    let fixture = Fixture::new("unsaved");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    view.update(cx, |app, cx| {
        let path = fixture.root.join("alpha.md");
        app.open_loaded_tab(
            "alpha.md".into(),
            read_note(&path).unwrap(),
            Some(path.clone()),
            None,
        );
        // Typed but not saved: the file still says "nothing here".
        let tab = app.active_tab_mut().unwrap();
        tab.content = "# Alpha\n\nfreshly typed words\n".into();
        tab.revision += 1;
        tab.is_modified = true;
        app.open_quick_open(QuickMode::Contents, cx);
        app.quick_open_query_changed("freshly".into(), cx);
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(400));
    cx.run_until_parked();
    view.update(cx, |app, cx| {
        let open = app.quick_open.as_ref().unwrap();
        assert_eq!(open.contents.len(), 1);
        assert_eq!(open.contents[0].name, "alpha.md");
        // Text that is only in the old file is no longer found there.
        app.quick_open_query_changed("nothing here".into(), cx);
        // Enter during the debounce must not open the previous query's hit.
        app.quick_open_activate(None, cx);
        assert!(app.quick_open.as_ref().unwrap().searching);
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(400));
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        assert!(app.quick_open.as_ref().unwrap().contents.is_empty());
    });
}

#[std_test]
fn an_oversized_dirty_note_does_not_fall_back_to_its_smaller_file() {
    let fixture = Fixture::new("oversized");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    view.update(cx, |app, cx| {
        let path = fixture.root.join("alpha.md");
        app.open_loaded_tab("alpha.md".into(), String::new(), Some(path), None);
        let tab = app.active_tab_mut().unwrap();
        tab.content = "z".repeat(crate::model::quick_open::MAX_SEARCH_BYTES as usize + 1);
        tab.is_modified = true;
        app.open_quick_open(QuickMode::Contents, cx);
        app.quick_open_query_changed("nothing here".into(), cx);
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(400));
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        let open = app.quick_open.as_ref().unwrap();
        assert!(!open.searching);
        assert!(open.contents.is_empty());
    });
}

/// A big note with unsaved edits is copied for the search once per change,
/// not on every search, and a later edit is still what gets searched.
#[std_test]
fn a_big_unsaved_note_is_copied_once_per_change() {
    let fixture = Fixture::new("big-unsaved");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    view.update(cx, |app, cx| {
        let path = fixture.root.join("alpha.md");
        app.open_loaded_tab("alpha.md".into(), String::new(), Some(path.clone()), None);
        let big = crate::services::fs_service::SCAN_TOGETHER_BYTES as usize + 1;
        let tab = app.active_tab_mut().unwrap();
        tab.content = "a".repeat(big);
        tab.revision += 1;
        tab.is_modified = true;

        let (_, first) = app.content_search_snapshot();
        let (_, second) = app.content_search_snapshot();
        assert!(Arc::ptr_eq(&first[&path], &second[&path]));

        // An edit makes a new copy with the new text.
        let tab = app.active_tab_mut().unwrap();
        tab.content = "b".repeat(big);
        tab.revision += 1;
        let (_, edited) = app.content_search_snapshot();
        assert!(!Arc::ptr_eq(&first[&path], &edited[&path]));
        assert!(edited[&path].starts_with('b'));

        // Closing the pop-up frees the copy.
        app.open_quick_open(QuickMode::Contents, cx);
        assert!(!app.search_text_cache.is_empty());
        app.close_quick_open(cx);
        assert!(app.search_text_cache.is_empty());

        // Saved: nothing is kept for it any more.
        app.active_tab_mut().unwrap().is_modified = false;
        let (_, saved) = app.content_search_snapshot();
        assert!(!saved.contains_key(&path));
        assert!(app.search_text_cache.is_empty());
    });
}
