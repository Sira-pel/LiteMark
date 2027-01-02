//! Reopening last session's tabs at startup, and the recent-notes list.

use super::*;
use gpui::TestAppContext;

// `use gpui::*` in this crate re-exports a `test` attribute that is not
// Rust's `#[test]`. Pin the std one so these stay ordinary unit tests.
use ::core::prelude::v1::test as std_test;

fn temp_workspace(tag: &str, notes: &[&str]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("litemark-restore-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    for name in notes {
        std::fs::write(root.join(name), format!("# {name}\n")).unwrap();
    }
    root
}

fn use_workspace(app: &mut LiteMarkApp, root: &Path) {
    app.workspace = scan_workspace_dir(root, true).into();
    app.refresh_workspace_ids();
}

fn tab_paths(app: &LiteMarkApp) -> Vec<PathBuf> {
    app.tabs
        .iter()
        .filter_map(|t| t.file_path.clone())
        .collect()
}

#[std_test]
fn restore_skips_a_deleted_note_and_restores_the_active_tab() {
    let root = temp_workspace("skip", &["a.md", "b.md", "c.md"]);
    let (a, b, c) = (root.join("a.md"), root.join("b.md"), root.join("c.md"));
    std::fs::remove_file(&b).unwrap();

    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, _cx| {
        use_workspace(app, &root);
        app.settings.open_tabs = vec![a.clone(), b.clone(), c.clone()];
        app.settings.active_tab = Some(c.clone());

        assert_eq!(app.restore_saved_tabs(false), 2);
        assert_eq!(tab_paths(app), [a.clone(), c.clone()]);
        let active = app.active_tab().unwrap();
        assert_eq!(active.file_path.as_deref(), Some(c.as_path()));
        assert_eq!(active.content, "# c.md\n");
        // The sidebar selects the active note, as opening it would.
        let c_id = app
            .workspace
            .files
            .iter()
            .find(|f| f.path == c)
            .unwrap()
            .id
            .clone();
        assert_eq!(app.selected_target, Some(SidebarTarget::File(c_id)));
    });

    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn nothing_to_restore_leaves_the_startup_tab_alone() {
    let root = temp_workspace("none", &[]);
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("hello", cx));
    view.update(cx, |app, _cx| {
        use_workspace(app, &root);
        app.settings.open_tabs = vec![root.join("gone.md")];
        let before = app.active_tab_id.clone();
        assert_eq!(app.restore_saved_tabs(false), 0);
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.active_tab_id, before);
        assert_eq!(app.active_tab().unwrap().content, "hello");
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn setting_off_restores_nothing() {
    let root = temp_workspace("off", &["a.md"]);
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, _cx| {
        use_workspace(app, &root);
        app.settings.reopen_tabs_on_startup = false;
        app.settings.open_tabs = vec![root.join("a.md")];
        app.settings.active_tab = Some(root.join("a.md"));
        assert_eq!(app.restore_saved_tabs(false), 0);
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.active_tab().unwrap().file_path, None);
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn command_line_file_stays_active_after_the_restored_tabs() {
    let root = temp_workspace("cmdline", &["a.md", "b.md"]);
    let (a, b) = (root.join("a.md"), root.join("b.md"));
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, _cx| {
        use_workspace(app, &root);
        // Stand-in for the tab `new` opens from the command line.
        app.tabs[0].file_path = Some(b.clone());
        let cmdline = app.active_tab_id.clone();
        app.settings.open_tabs = vec![b.clone(), a.clone()];
        app.settings.active_tab = Some(a.clone());

        assert_eq!(app.restore_saved_tabs(true), 1, "b is already open");
        assert_eq!(tab_paths(app), [a.clone(), b.clone()]);
        assert_eq!(app.active_tab_id, cmdline);
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn switching_tabs_updates_the_saved_list_and_recent_notes() {
    let root = temp_workspace("track", &["a.md", "b.md"]);
    let (a, b) = (root.join("a.md"), root.join("b.md"));
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, _cx| {
        use_workspace(app, &root);
        app.open_loaded_tab("a.md".into(), "# a.md\n".into(), Some(a.clone()), None);
        app.sync_tab_settings();
        app.open_loaded_tab("b.md".into(), "# b.md\n".into(), Some(b.clone()), None);
        app.sync_tab_settings();
        // The untitled test tab is not saved.
        assert_eq!(app.settings.open_tabs, [a.clone(), b.clone()]);
        assert_eq!(app.settings.active_tab, Some(b.clone()));
        assert_eq!(app.settings.recent_notes, [b.clone(), a.clone()]);

        app.cycle_tab(1); // wraps to the untitled tab
        app.cycle_tab(1); // then a
        app.sync_tab_settings();
        assert_eq!(app.settings.active_tab, Some(a.clone()));
        assert_eq!(app.settings.recent_notes, [a.clone(), b.clone()]);

        // An edit doesn't count as a change.
        app.active_tab_mut().unwrap().content.push('x');
        assert!(!app.sync_tab_settings());

        // Clearing the list isn't undone by the next frame.
        app.clear_recent_notes();
        app.sync_tab_settings();
        assert!(app.settings.recent_notes.is_empty());
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn a_rename_updates_open_tabs_and_recent_notes() {
    let root = temp_workspace("rename", &["a.md", "b.md"]);
    let (a, b) = (root.join("a.md"), root.join("b.md"));
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, _cx| {
        use_workspace(app, &root);
        app.open_loaded_tab("b.md".into(), "# b.md\n".into(), Some(b.clone()), None);
        app.sync_tab_settings();
        app.open_loaded_tab("a.md".into(), "# a.md\n".into(), Some(a.clone()), None);
        app.sync_tab_settings();
        assert_eq!(app.settings.recent_notes, [a.clone(), b.clone()]);

        let renamed = root.join("renamed.md");
        std::fs::rename(&a, &renamed).unwrap();
        app.retarget_open_tabs(&a, &renamed);

        assert_eq!(app.settings.open_tabs, [b.clone(), renamed.clone()]);
        assert_eq!(app.settings.active_tab, Some(renamed.clone()));
        assert_eq!(app.settings.recent_notes, [renamed.clone(), b.clone()]);
        // Following the rename doesn't count as opening a new note.
        assert!(!app.sync_tab_settings());
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn the_recent_menu_drops_missing_notes() {
    let root = temp_workspace("missing", &["a.md", "b.md"]);
    let (a, b) = (root.join("a.md"), root.join("b.md"));
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, _cx| {
        use_workspace(app, &root);
        app.settings.recent_notes = vec![a.clone(), b.clone()];
        std::fs::remove_file(&a).unwrap();
        assert_eq!(app.recent_notes_for_menu(), std::slice::from_ref(&b));
        assert_eq!(app.settings.recent_notes, std::slice::from_ref(&b));
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn tab_switches_are_written_once_after_a_pause_or_on_close() {
    let root = temp_workspace("batch", &["a.md", "b.md"]);
    let (a, b) = (root.join("a.md"), root.join("b.md"));
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        use_workspace(app, &root);
        app.open_loaded_tab("a.md".into(), "# a.md\n".into(), Some(a.clone()), None);
        app.sync_tab_settings();
        assert!(app.tab_settings_dirty, "marked, not written yet");
        app.schedule_tab_settings_save(cx);
        assert!(app.tab_settings_save_pending);
        app.open_loaded_tab("b.md".into(), "# b.md\n".into(), Some(b.clone()), None);
        app.sync_tab_settings();
        // A second switch joins the write already scheduled.
        app.schedule_tab_settings_save(cx);
        assert!(app.tab_settings_dirty);
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    view.update(cx, |app, _cx| {
        assert!(!app.tab_settings_dirty, "written after the pause");
        assert!(!app.tab_settings_save_pending);
        assert_eq!(app.settings.open_tabs, [a.clone(), b.clone()]);

        // Closing the window writes what is pending straight away.
        app.open_loaded_tab("a.md".into(), "# a.md\n".into(), Some(a.clone()), None);
        app.flush_tab_settings();
        assert!(!app.tab_settings_dirty);
        assert_eq!(app.settings.active_tab, Some(a.clone()));
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn restore_defers_background_tabs_and_loads_on_activation() {
    let root = temp_workspace("defer", &["a.md", "b.md", "c.md"]);
    let (a, b, c) = (root.join("a.md"), root.join("b.md"), root.join("c.md"));
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, _cx| {
        use_workspace(app, &root);
        app.settings.open_tabs = vec![a.clone(), b.clone(), c.clone()];
        app.settings.active_tab = Some(c.clone());

        assert_eq!(app.restore_saved_tabs(false), 3);
        assert_eq!(app.tabs.len(), 3);
        assert!(!app.tabs[2].deferred_load, "active tab loads immediately");
        assert_eq!(app.tabs[2].content, "# c.md\n");
        assert!(app.tabs[0].deferred_load && app.tabs[0].content.is_empty());
        assert!(app.tabs[1].deferred_load && app.tabs[1].content.is_empty());

        let a_id = app.tabs[0].id.clone();
        app.activate_tab(a_id);
        assert!(!app.tabs[0].deferred_load, "activated tab loads on demand");
        assert_eq!(app.tabs[0].content, "# a.md\n");
        assert!(app.tabs[0].disk_version.is_some());
        assert!(app.tabs[1].deferred_load, "unvisited tab stays deferred");
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn activating_deleted_deferred_tab_closes_it_gracefully() {
    let root = temp_workspace("defer-missing", &["a.md", "b.md"]);
    let (a, b) = (root.join("a.md"), root.join("b.md"));
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        use_workspace(app, &root);
        app.settings.open_tabs = vec![a.clone(), b.clone()];
        app.settings.active_tab = Some(b.clone());
        assert_eq!(app.restore_saved_tabs(false), 2);
        let a_id = app.tabs[0].id.clone();
        assert!(app.tabs[0].deferred_load);

        std::fs::remove_file(&a).unwrap();
        app.activate_tab(a_id.clone());
        app.ensure_active_tab_loaded(cx);
        assert!(!app.tabs.iter().any(|t| t.id == a_id));
        assert_eq!(
            app.active_tab().unwrap().file_path.as_deref(),
            Some(b.as_path())
        );
        assert!(app.saved_toast.is_some());
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn deferred_tab_refuses_save_and_open_loaded_tab_finishes_it() {
    let root = temp_workspace("defer-save", &["a.md", "b.md"]);
    let (a, b) = (root.join("a.md"), root.join("b.md"));
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, _cx| {
        use_workspace(app, &root);
        app.settings.open_tabs = vec![a.clone(), b.clone()];
        app.settings.active_tab = Some(b.clone());
        assert_eq!(app.restore_saved_tabs(false), 2);
        let a_id = app.tabs[0].id.clone();
        assert!(app.save_tab(&a_id).is_err());
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "# a.md\n");

        app.open_loaded_tab("a.md".into(), "# updated\n".into(), Some(a.clone()), None);
        assert!(!app.active_tab().unwrap().deferred_load);
        assert_eq!(app.active_tab().unwrap().content, "# updated\n");
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn a_big_tab_still_loading_takes_no_edits_and_is_never_shown_empty() {
    let root = temp_workspace("defer-edit", &["a.md", "b.md"]);
    let (a, b) = (root.join("a.md"), root.join("b.md"));
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        use_workspace(app, &root);
        app.settings.open_tabs = vec![a.clone(), b.clone()];
        app.settings.active_tab = Some(b.clone());
        assert_eq!(app.restore_saved_tabs(false), 2);
        app.async_read_bytes = 0; // every note counts as big
        let a_id = app.tabs[0].id.clone();
        app.activate_tab(a_id);
        app.ensure_active_tab_loaded(cx);
        assert!(app.tabs[0].deferred_load, "still being read");

        app.dispatch_editor_input(EditorInput::Newline);
        app.dispatch_editor_input(EditorInput::Indent);
        app.dispatch_editor_input(EditorInput::Format("bold"));
        app.handle_insert_table_size(2, 2, cx);
        app.handle_table_edit_action("row_below", cx);
        assert_eq!(app.tabs[0].content, "");
        assert!(!app.tabs[0].is_modified, "nothing to save yet");

        // Even one marked as edited has no text worth keeping: opening its
        // file again reads the file.
        app.tabs[0].is_modified = true;
        app.open_recent(a.clone(), cx);
        assert!(app.tabs[0].deferred_load);
    });
    cx.run_until_parked();
    view.update(cx, |app, _cx| {
        assert!(!app.tabs[0].deferred_load);
        assert_eq!(app.tabs[0].content, "# a.md\n");
        assert!(!app.tabs[0].is_modified);
        app.dispatch_editor_input(EditorInput::Newline);
        assert!(app.tabs[0].is_modified, "loaded notes take edits");
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn a_note_saved_while_its_file_is_read_again_keeps_the_saved_text() {
    // Save after each step of the read in turn, so one of them falls between
    // reading the old text and handing it over.
    let mut raced = 0;
    for save_after in 0..6 {
        let root = temp_workspace(&format!("read-race-{save_after}"), &["a.md"]);
        let a = root.join("a.md");
        let mut cx = TestAppContext::single();
        let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
        view.update(cx, |app, cx| {
            use_workspace(app, &root);
            app.open_recent(a.clone(), cx);
            assert_eq!(app.active_tab().unwrap().content, "# a.md\n");
        });
        cx.run_until_parked();
        view.update(cx, |app, cx| {
            app.async_read_bytes = 0; // every note counts as big
            app.open_recent(a.clone(), cx);
            assert!(app.note_loading.is_some());
        });
        for _ in 0..save_after {
            cx.executor().tick();
        }
        view.update(cx, |app, _cx| {
            raced += usize::from(app.note_loading.is_some());
            let id = app.active_tab_id.clone();
            app.active_tab_mut().unwrap().edit(6..6, " edited");
            app.save_tab(&id).unwrap();
        });
        cx.run_until_parked();
        view.update(cx, |app, _cx| {
            assert!(app.note_loading.is_none());
            let tab = app.active_tab_mut().unwrap();
            assert_eq!(tab.content, "# a.md edited\n", "saved after {save_after}");
            assert!(!tab.is_modified);
            tab.undo();
            assert_eq!(tab.content, "# a.md\n", "the undo history is still there");
        });
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "# a.md edited\n");
        let _ = std::fs::remove_dir_all(&root);
    }
    assert!((2..6).contains(&raced), "{raced} saves while it was read");
}

#[std_test]
fn clamped_zoom_skips_redundant_settings_save() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("hi", cx));
    view.update(cx, |app, cx| {
        app.settings.zoom_level = 200;
        app.settings_save_failed = false;
        app.handle_zoom_in(cx);
        assert_eq!(app.settings.zoom_level, 200);
        assert!(!app.settings_save_failed);

        app.settings.zoom_level = 50;
        app.handle_zoom_out(cx);
        assert_eq!(app.settings.zoom_level, 50);

        app.settings.zoom_level = 100;
        app.handle_reset_zoom(cx);
        assert_eq!(app.settings.zoom_level, 100);
    });
}

#[std_test]
fn trashing_the_only_open_note_leaves_a_tab_to_type_in() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("old", cx));
    view.update(cx, |app, cx| {
        let path = PathBuf::from("/notes/only.md");
        app.active_tab_mut().unwrap().file_path = Some(path.clone());
        let old = app.active_tab_id.clone();

        let closed = app.optimistic_close_tabs(|p| p == path);
        let tab = app.active_tab_mut().expect("an active tab");
        assert_ne!(tab.id, old);
        assert_eq!(tab.content, "");

        // The trash failed: the note is back and the unused tab is gone.
        app.restore_optimistic_close(closed, true, cx);
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.active_tab().unwrap().content, "old");

        // Text typed in the new tab meanwhile is kept.
        let closed = app.optimistic_close_tabs(|p| p == path);
        app.active_tab_mut().unwrap().edit(0..0, "typed");
        app.restore_optimistic_close(closed, true, cx);
        let texts: Vec<_> = app.tabs.iter().map(|t| t.content.as_str()).collect();
        assert_eq!(texts, ["old", "typed"]);
        assert_eq!(app.active_tab().unwrap().content, "old");
    });
}

#[std_test]
fn a_failed_trash_does_not_activate_a_tab_closed_meanwhile() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("a", cx));
    view.update(cx, |app, cx| {
        let path = PathBuf::from("/notes/a.md");
        app.active_tab_mut().unwrap().file_path = Some(path.clone());
        app.handle_new_tab();
        app.handle_new_tab();
        let last = app.active_tab_id.clone();
        let closed = app.optimistic_close_tabs(|p| p == path);
        app.discard_tab(&last);
        app.restore_optimistic_close(closed, true, cx);
        assert_eq!(app.tabs.len(), 2);
        assert!(app.active_tab().is_some());
    });
}

#[std_test]
fn a_new_tab_drops_the_find_hits_of_the_old_note() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("cat cat", cx));
    view.update(cx, |app, _| {
        app.show_find_replace = true;
        app.find_term = "cat".into();
        app.refresh_find();
        assert_eq!(app.find_hits.len(), 2);
        app.handle_new_tab();
        assert!(app.find_hits.is_empty());
    });
}
